use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use risuko_http::header::HeaderMap;
use risuko_http::Client;

use super::client::{build_client, load_cookie_jar, ClientCache};
use super::error::HttpError;
use super::finish::apply_remote_file_time;
use super::headers::{build_headers, has_cookie, headers_for_uri};
use super::monitor::Monitor;
use super::multi::Pieces;
use super::probe::{probe_patiently, Patience, Probe, Remote};
use super::settings::Settings;
use super::single::Single;
use super::{names, sidecar, MAX_PIECE_SIZE};
use crate::engine::job::Job;
use crate::engine::part_claim::{claim_or_rename, PartClaim};
use crate::engine::part_file::{part_path, without_part_suffix};
use crate::engine::resume_meta;
use crate::engine::util::redact_url;

pub(super) struct Download<'a> {
    pub job: &'a Job,
    pub settings: &'a Settings,
    pub monitor: &'a Monitor,
    pub clients: &'a ClientCache,
}

pub(super) struct Turn<'a> {
    pub uri: &'a str,
    // The name asked for, empty to take it from the link
    pub out: &'a str,
    pub has_fallback: bool,
    pub is_last: bool,
}

struct Target {
    name: String,
    part: PathBuf,
    is_url_named: bool,
    _claim: PartClaim,
}

struct Link {
    client: Client,
    range_client: Client,
    base_headers: HeaderMap,
    headers: HeaderMap,
}

pub(super) struct Failed {
    pub error: HttpError,
    // Worth another try once the other mirrors had theirs
    pub gave_up_early: bool,
}

impl<E: Into<HttpError>> From<E> for Failed {
    fn from(error: E) -> Self {
        Self {
            error: error.into(),
            gave_up_early: false,
        }
    }
}

fn is_http(uri: &str) -> bool {
    let scheme = uri.split_once("://").map_or("", |(scheme, _)| scheme);
    scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
}

impl Download<'_> {
    pub(super) async fn run(
        &self,
        turn: &Turn<'_>,
        begun: &mut Option<String>,
    ) -> Result<PathBuf, Failed> {
        match self.attempt(turn, begun).await {
            Err(Failed {
                error: HttpError::Stale(_),
                ..
            }) => {
                tracing::info!("Starting again after removing a stale partial file");
                let progress = &self.job.progress;
                progress.completed.store(0, Ordering::Relaxed);
                progress.total.store(0, Ordering::Relaxed);
                self.attempt(turn, begun).await
            }
            result => result,
        }
    }

    async fn attempt(
        &self,
        turn: &Turn<'_>,
        begun: &mut Option<String>,
    ) -> Result<PathBuf, Failed> {
        let (job, settings, uri) = (self.job, self.settings, turn.uri);
        tracing::info!(
            "Starting download: uri={}, dir={}, out={}",
            redact_url(uri),
            job.dir,
            turn.out
        );
        let dir = Path::new(&job.dir);
        fs::create_dir_all(dir).map_err(|e| format!("Failed to create dir: {e}"))?;
        let link = self.link(uri)?;

        let inferred = names::link_name(dir, uri);
        let name = if turn.out.is_empty() {
            inferred.clone()
        } else {
            names::sanitize_filename(turn.out)
        };
        let is_url_named = turn.out.is_empty()
            || without_part_suffix(&name) == inferred
            || names::is_placeholder(&name);
        let part = part_path(dir, &name);

        let is_challenged = has_cookie(&link.client, &link.headers, uri, "cf_clearance");
        let is_probed = is_http(uri) && (settings.split > 1 || is_url_named) && !is_challenged;
        let has_progress = names::has_bytes(&part) && sidecar::path(&part).exists();
        let (mut probe, mut probe_error) = (None, None);
        if is_probed {
            match self.probe(turn, &link, has_progress).await {
                Ok(answer) => probe = Some(answer),
                Err(HttpError::Cancelled) => return Err(HttpError::Cancelled.into()),
                Err(error) => {
                    tracing::warn!("Range probe failed: {error}");
                    probe_error = Some(error);
                }
            }
        }

        let target = self.claim(name, is_url_named, probe.as_ref()).await?;
        // An earlier mirror that saved nothing may have used another name
        if let Some(taken) = job.taken_name.lock().as_mut() {
            taken.clone_from(&target.name);
        }
        *begun = Some(target.name.clone());

        let part = &target.part;
        let has_progress = names::has_bytes(part) && sidecar::path(part).exists();
        if let Some(error) = probe_error {
            judge_probe_failure(error, part, has_progress, turn.has_fallback)?;
        }

        // With nothing asked, the record of the pieces says what the file is
        let recorded = (is_http(uri) && !is_probed && has_progress)
            .then(|| sidecar::saved_file(part))
            .flatten()
            .map(|(length, validators)| Remote {
                length,
                validators,
                final_url: None,
            });
        let remote = probe
            .as_ref()
            .and_then(|probe| probe.remote.as_ref())
            .or(recorded.as_ref());
        let mut finished = None;
        if is_http(uri) && (settings.split > 1 || recorded.is_some()) {
            match remote {
                Some(remote) if is_worth_splitting(remote, has_progress, settings.min_split) => {
                    finished = self
                        .in_pieces(uri, &target, &link, remote, has_progress)
                        .await?;
                }
                Some(_) => tracing::info!("File too small for several connections"),
                None => tracing::info!("Server does not support ranges, using one connection"),
            }
        }
        let (path, last_modified) = match finished {
            Some(finished) => finished,
            None => {
                self.over_one_connection(turn, &target, &link, probe)
                    .await?
            }
        };
        if let Some(last_modified) = last_modified.filter(|_| settings.uses_remote_time) {
            apply_remote_file_time(&path, &last_modified);
        }
        Ok(path)
    }

    fn link(&self, uri: &str) -> Result<Link, String> {
        let options = self.job.options();
        let cookie_jar = load_cookie_jar(options);
        let client = build_client(options, false, false, cookie_jar.clone())?;
        // Several connections each need their own, which HTTP/2 would fold into one
        let range_client = match cookie_jar {
            _ if self.settings.split <= 1 => client.clone(),
            Some(jar) => build_client(options, false, true, Some(jar))?,
            None => self.clients.range_client(options)?,
        };
        let base_headers = build_headers(options);
        let primary = self.job.uris.first().map_or(uri, String::as_str);
        let headers = headers_for_uri(&base_headers, uri, primary, options);
        Ok(Link {
            client,
            range_client,
            base_headers,
            headers,
        })
    }

    async fn over_one_connection(
        &self,
        turn: &Turn<'_>,
        target: &Target,
        link: &Link,
        probe: Option<Probe>,
    ) -> Result<(PathBuf, Option<String>), Failed> {
        let (job, part) = (self.job, &target.part);
        // One connection resumes by length, which says nothing about a part with holes
        if sidecar::path(part).exists() && names::has_bytes(part) {
            tracing::info!("Removing the pre-allocated part for a single connection");
            let _ = fs::remove_file(part);
            sidecar::delete(part);
            resume_meta::delete(part);
        }
        job.progress.connections.store(1, Ordering::Relaxed);
        self.monitor.clear();
        // Some signed links answer a plain request with 412 once a range worked
        let force_range = is_http(turn.uri)
            && self.settings.split > 1
            && probe.as_ref().is_some_and(|probe| probe.remote.is_some());
        let single = Single {
            job,
            settings: self.settings,
            client: if force_range {
                &link.range_client
            } else {
                &link.client
            },
            uri: turn.uri,
            headers: &link.headers,
            part,
            name: &target.name,
            is_url_named: target.is_url_named,
            force_range,
        };
        let mut gave_up_early = false;
        let body = probe.and_then(|probe| probe.body);
        let fallback = turn.has_fallback.then_some(&mut gave_up_early);
        match single.download(body, fallback, turn.is_last).await {
            Ok(finished) => Ok((finished.path, finished.last_modified)),
            Err(error) => {
                self.forget_lost_progress(part);
                Err(Failed {
                    error,
                    gave_up_early,
                })
            }
        }
    }

    // None when the pieces cannot be recorded and one connection has to do
    async fn in_pieces(
        &self,
        uri: &str,
        target: &Target,
        link: &Link,
        remote: &Remote,
        has_progress: bool,
    ) -> Result<Option<(PathBuf, Option<String>)>, Failed> {
        let settings = self.settings;
        let connections = if has_progress {
            settings.split
        } else {
            (remote.length / settings.min_split).min(settings.split as u64) as usize
        };
        let pieces = Pieces {
            job: self.job,
            settings,
            monitor: self.monitor,
            client: link.range_client.clone(),
            base_headers: &link.base_headers,
            uri,
            part: &target.part,
            name: &target.name,
        };
        match pieces.download(remote, connections).await {
            Ok(path) => Ok(Some((path, remote.validators.last_modified.clone()))),
            Err(error @ HttpError::NoRecord(_)) => {
                tracing::warn!("Falling back to a single connection: {error}");
                Ok(None)
            }
            Err(error) => {
                self.forget_lost_progress(&target.part);
                Err(error.into())
            }
        }
    }

    fn forget_lost_progress(&self, part: &Path) {
        if !part.exists() {
            self.job.progress.completed.store(0, Ordering::Relaxed);
        }
    }

    async fn claim(
        &self,
        mut name: String,
        is_url_named: bool,
        probe: Option<&Probe>,
    ) -> Result<Target, String> {
        let job = self.job;
        let dir = Path::new(&job.dir);
        let mut part = part_path(dir, &name);
        if let Some(probe) = probe.filter(|_| is_url_named) {
            let suggested = probe.filename.as_deref();
            let better = names::better_name(dir, &name, suggested, probe.media_type.as_deref());
            if let Some((better, path)) = better {
                tracing::info!("Taking the name {better:?} from the server");
                *job.taken_name.lock() = Some(better.clone());
                (name, part) = (better, path);
            }
        }
        let (claim, renamed) = claim_or_rename(
            dir,
            &name,
            &part,
            &job.reserved_parts,
            self.settings.can_auto_rename,
            &job.cancel,
        )
        .await?;
        if let Some(renamed) = renamed {
            *job.taken_name.lock() = Some(renamed.filename.clone());
            (name, part) = (renamed.filename, renamed.part_path);
        }
        Ok(Target {
            name,
            part,
            is_url_named,
            _claim: claim,
        })
    }

    async fn probe(
        &self,
        turn: &Turn<'_>,
        link: &Link,
        has_progress: bool,
    ) -> Result<Probe, HttpError> {
        let patience = Patience {
            cancel: &self.job.cancel,
            idle: self.settings.idle,
            resume_retries: has_progress.then_some(self.settings.max_retries),
            can_use_several: self.settings.split > 1,
            has_fallback: turn.has_fallback,
            is_last_mirror: turn.is_last,
        };
        probe_patiently(&link.range_client, turn.uri, &link.headers, patience).await
    }
}

fn judge_probe_failure(
    error: HttpError,
    part: &Path,
    has_progress: bool,
    has_fallback: bool,
) -> Result<(), Failed> {
    if has_progress {
        return Err(match error {
            error @ HttpError::Cloudflare { .. } => error,
            error => HttpError::Failed(format!(
                "Range probe failed, partial progress kept: {error}"
            )),
        }
        .into());
    }
    if error.is_transport() && has_fallback && !names::has_bytes(part) {
        return Err(Failed {
            error,
            gave_up_early: true,
        });
    }
    Ok(())
}

fn is_worth_splitting(remote: &Remote, has_progress: bool, min_split: u64) -> bool {
    (1..=MAX_PIECE_SIZE << 20).contains(&remote.length)
        && (has_progress || remote.length / min_split >= 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_file_of_a_sensible_size_is_split() {
        let remote = |length| Remote {
            length,
            validators: Default::default(),
            final_url: None,
        };
        let is_split = |length, has_progress| {
            is_worth_splitting(&remote(length), has_progress, MAX_PIECE_SIZE)
        };
        assert!(is_split(2 * MAX_PIECE_SIZE, false));
        assert!(!is_split(MAX_PIECE_SIZE, false));
        assert!(is_split(MAX_PIECE_SIZE, true));
        assert!(is_split(MAX_PIECE_SIZE << 20, true));
        assert!(!is_split((MAX_PIECE_SIZE << 20) + 1, true));
        assert!(!is_split(u64::MAX, false));
        assert!(!is_split(0, true));
    }
}
