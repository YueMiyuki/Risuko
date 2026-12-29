use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use risuko_http::header::{HeaderMap, ACCEPT_ENCODING, IF_RANGE, RANGE};
use risuko_http::{Client, Response};

use super::error::HttpError;
use super::meter::{self, alongside};
use super::names;
use super::reply::{self, ContentRange};
use super::settings::Settings;
use super::transfer::{
    buffer_size, reconnect_delay, sleep, sync_file, transfer, within, Broken, Counters, Flow,
    Interrupted, Sink,
};
use crate::engine::job::Job;
use crate::engine::part_file::finalize;
use crate::engine::resume_meta::{self, ResumeMeta};
use crate::engine::util::redact_url;
use resume::{describe, next_step, record_to_keep, Next};

mod resume;

// A part this short without a record is cheaper to fetch again than to trust
const SMALL_PART_LEN: u64 = 64 * 1024;

pub(super) struct Single<'a> {
    pub job: &'a Job,
    pub settings: &'a Settings,
    pub client: &'a Client,
    pub uri: &'a str,
    pub headers: &'a HeaderMap,
    pub part: &'a Path,
    pub name: &'a str,
    // The server may give the file a better name than the link did
    pub is_url_named: bool,
    pub force_range: bool,
}

struct Body {
    response: Response,
    offset: u64,
    range: Option<ContentRange>,
    current: ResumeMeta,
}

pub(super) struct Finished {
    pub path: PathBuf,
    pub last_modified: Option<String>,
}

fn discard(part: &Path) -> HttpError {
    if let Err(e) = fs::remove_file(part) {
        return HttpError::Storage(format!("Failed to delete stale .part: {e}"));
    }
    resume_meta::delete(part);
    HttpError::Stale("")
}

fn open_part(part: &Path, is_started_over: bool) -> std::io::Result<fs::File> {
    let file = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(part)?;
    if is_started_over {
        file.set_len(0)?;
    }
    Ok(file)
}

async fn blocking(work: impl FnOnce() + Send + 'static) {
    let _ = tokio::task::spawn_blocking(work).await;
}

impl Single<'_> {
    pub(super) async fn download(
        &self,
        mut probed: Option<Response>,
        mut give_up_early: Option<&mut bool>,
        is_last_mirror: bool,
    ) -> Result<Finished, HttpError> {
        let cancel = &self.job.cancel;
        let mut attempt = 0;
        let mut high_water = fs::metadata(self.part).map_or(0, |part| part.len());
        let mut skip_if_range = false;
        loop {
            let was_skipping = skip_if_range;
            let error = match self.attempt(probed.take(), &mut skip_if_range).await {
                Ok(finished) => return Ok(finished),
                Err(error) => error,
            };
            let is_refused_again = was_skipping && error == HttpError::Status(412);
            let is_sole_source = self.job.uris.len() <= 1;
            if cancel.is_cancelled() || is_refused_again || !error.is_temporary(is_sole_source) {
                return Err(error);
            }
            let resumed = self.job.progress.completed.load(Ordering::Relaxed);
            let has_progressed = resumed > high_water;
            if has_progressed {
                high_water = resumed;
                attempt = 0;
            }
            if attempt >= self.settings.max_retries {
                return Err(error);
            }
            if let Some(gave_up) = give_up_early.as_deref_mut().filter(|_| resumed == 0) {
                *gave_up = true;
                return Err(error);
            }
            attempt += 1;
            tracing::warn!(
                "Single-connection attempt {attempt}/{} failed ({error}); resuming from {resumed}",
                self.settings.max_retries
            );
            self.job.progress.speed.store(0, Ordering::Relaxed);
            // A server that never answered is more likely down for good than briefly away
            let was_lost = resumed > 0 && matches!(error, HttpError::Network(_));
            let delay = if !has_progressed && is_last_mirror && was_lost {
                reconnect_delay(attempt)
            } else {
                Duration::from_secs(u64::from(attempt))
            };
            if !sleep(cancel, delay).await {
                return Err(HttpError::Cancelled);
            }
        }
    }

    async fn attempt(
        &self,
        probed: Option<Response>,
        skip_if_range: &mut bool,
    ) -> Result<Finished, HttpError> {
        let part = self.part;
        let progress = &self.job.progress;
        let on_disk = fs::metadata(part).map_or(0, |part| part.len());
        let saved = (on_disk > 0).then(|| resume_meta::load(part)).flatten();
        // Only a crash leaves a short part without a record, and it has no validator to resume with
        let existing = if saved.is_none() && on_disk <= SMALL_PART_LEN {
            0
        } else {
            on_disk
        };
        progress.completed.store(existing, Ordering::Relaxed);

        let validator = saved
            .as_ref()
            .and_then(|meta| reply::strong(meta.etag.as_deref()).or(meta.last_modified.as_deref()))
            .filter(|_| existing > 0 && !*skip_if_range);
        let response = match probed.filter(|_| existing == 0) {
            Some(response) => response,
            None => self.request(existing, validator).await?,
        };
        let response = reply::refuse_cloudflare(response, self.uri, &self.job.cancel).await?;

        let status = response.status().as_u16();
        let range = (status == 206)
            .then(|| reply::content_range(response.headers()))
            .flatten();
        let current = describe(&response, range.as_ref());
        let has_changed = saved.as_ref().is_some_and(|s| s.conflicts_with(&current));
        // Without If-Range only a matching size says that the file is still the same
        let is_size_confirmed = !*skip_if_range
            || matches!(
                (saved.as_ref().and_then(|meta| meta.size), current.size),
                (Some(saved), Some(now)) if saved == now
            );
        let next = next_step(
            status,
            existing,
            range.as_ref(),
            current.size,
            !has_changed && is_size_confirmed,
        );
        let offset = match next {
            Next::Write(offset) => offset,
            Next::Finish => {
                reply::drain(response, &self.job.cancel).await;
                progress.total.store(existing, Ordering::Relaxed);
                return Ok(Finished {
                    path: self.complete(self.name).await?,
                    last_modified: current.last_modified,
                });
            }
            Next::Discard => {
                reply::drain(response, &self.job.cancel).await;
                return Err(discard(part));
            }
            Next::Refuse(error) => {
                tracing::warn!("Server refused {}: {error}", redact_url(self.uri));
                reply::drain(response, &self.job.cancel).await;
                if status == 412 && validator.is_some() {
                    *skip_if_range = true;
                }
                return Err(error);
            }
        };
        if offset == 0 && existing > 0 {
            tracing::warn!("Server ignored the resume request, starting from the beginning");
            progress.completed.store(0, Ordering::Relaxed);
        }

        let body = Body {
            response,
            offset,
            range,
            current,
        };
        self.store(body, saved, on_disk).await
    }

    async fn store(
        &self,
        body: Body,
        saved: Option<ResumeMeta>,
        on_disk: u64,
    ) -> Result<Finished, HttpError> {
        let Body {
            response,
            offset,
            range,
            current,
        } = body;
        let (part, progress) = (self.part, &self.job.progress);
        let name = self.answered_name(response.headers());
        let length = range
            .as_ref()
            .and_then(|range| range.total)
            .or_else(|| {
                let left = response.content_length().filter(|&left| left > 0)?;
                Some(offset + left)
            })
            .unwrap_or(0);
        progress.total.store(length, Ordering::Relaxed);

        let file = open_part(part, offset == 0 && on_disk > 0)
            .map_err(|e| HttpError::Storage(format!("Failed to open file: {e}")))?;
        // A short body is normally whole before a record could matter, so it is saved on failure
        let is_record_deferred = offset == 0
            && response
                .content_length()
                .is_some_and(|length| (1..=SMALL_PART_LEN).contains(&length));
        if is_record_deferred {
            resume_meta::delete(part);
        } else if offset == 0 {
            let (path, record) = (part.to_path_buf(), current.clone());
            blocking(move || resume_meta::save(&path, &record)).await;
        }

        let received = self.receive(response, Arc::new(file), offset, length).await;
        let finished = match received {
            Ok(()) => self.complete(&name).await,
            Err(error) => Err(error),
        };
        match finished {
            Ok(path) => Ok(Finished {
                path,
                last_modified: current.last_modified,
            }),
            Err(error) => {
                let record = record_to_keep(offset, is_record_deferred, current, saved);
                if let Some(record) = record.filter(|_| part.exists()) {
                    let path = part.to_path_buf();
                    blocking(move || resume_meta::write(&path, &record)).await;
                }
                Err(error)
            }
        }
    }

    async fn request(&self, existing: u64, validator: Option<&str>) -> Result<Response, HttpError> {
        let mut request = self
            .client
            .get(self.uri)
            .headers(self.headers.clone())
            .header(ACCEPT_ENCODING, "identity");
        if existing > 0 {
            request = request.header(RANGE, format!("bytes={existing}-"));
            if let Some(validator) = validator {
                request = request.header(IF_RANGE, validator);
            }
        } else if self.force_range {
            request = request.header(RANGE, "bytes=0-");
        }
        let network = |what: String| HttpError::Network(format!("Download failed: {what}"));
        let cancel = &self.job.cancel;
        match within(self.settings.idle, cancel, request.send()).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(_)) if cancel.is_cancelled() => Err(HttpError::Cancelled),
            Ok(Err(e)) => Err(network(e.to_string())),
            Err(Interrupted::Cancelled) => Err(HttpError::Cancelled),
            Err(Interrupted::TimedOut) => Err(network("read timeout".to_string())),
        }
    }

    async fn receive(
        &self,
        response: Response,
        file: Arc<fs::File>,
        offset: u64,
        length: u64,
    ) -> Result<(), HttpError> {
        let (job, stall) = (self.job, self.settings.stall);
        let cancel = job.cancel.child_token();
        let is_stalled = AtomicBool::new(false);
        let sink = Sink::new(
            file.clone(),
            offset,
            buffer_size(1),
            length.checked_sub(offset).filter(|left| *left > 0),
            Counters {
                completed: job.progress.completed.clone(),
                piece: None,
            },
        );
        let flow = Flow {
            cancel: &cancel,
            throttle: &job.throttle,
            idle: self.settings.idle,
        };
        let received = alongside(
            transfer(response.bytes_stream(), sink, None, flow),
            meter::watch(&job.progress, stall, &is_stalled, &cancel),
        )
        .await;
        job.progress.speed.store(0, Ordering::Relaxed);
        if is_stalled.load(Ordering::Relaxed) {
            return Err(meter::stall_message(stall).into());
        }
        let network = |what: String| HttpError::Network(format!("Download failed: {what}"));
        let end = received.map_err(|broken| match broken {
            Broken::Cancelled => HttpError::Cancelled,
            Broken::Idle => network("read timeout".to_string()),
            Broken::Stream(e) => network(e),
            Broken::Storage(e) => HttpError::Storage(e),
        })?;
        // A range answer may stop short of the file and still end cleanly
        if length > 0 && end != length {
            // Without numbers: one of them could read as an HTTP status in the error code
            return Err(network("the answer stopped short of the file".to_string()));
        }
        sync_file(&file).await.map_err(HttpError::Storage)
    }

    async fn complete(&self, name: &str) -> Result<PathBuf, HttpError> {
        let cancel = &self.job.cancel;
        self.settings.integrity.verify(self.part, cancel).await?;
        if cancel.is_cancelled() {
            return Err(HttpError::Cancelled);
        }
        let dir = Path::new(&self.job.dir);
        let path = finalize(self.part, name, dir, self.settings.can_auto_rename)?;
        resume_meta::delete(self.part);
        Ok(path)
    }

    fn answered_name(&self, answer: &HeaderMap) -> String {
        self.is_url_named
            .then(|| {
                names::filename_from_content_disposition(answer).or_else(|| {
                    names::with_extension_for(self.name, reply::media_type(answer).as_deref())
                })
            })
            .flatten()
            .unwrap_or_else(|| self.name.to_string())
    }
}
