use super::*;
use futures_util::future::BoxFuture;

pub(super) struct HttpRunner {
    clients: Arc<http::ClientCache>,
    cookies: Arc<CookieStore>,
    chunks: Vec<Arc<AtomicU64>>,
    mirrors: http::MirrorTracker,
}

impl HttpRunner {
    pub(super) fn new(
        job: &Job,
        clients: Arc<http::ClientCache>,
        cookies: Arc<CookieStore>,
    ) -> Self {
        Self {
            clients,
            cookies,
            chunks: chunk_counters(&job.options),
            mirrors: http::MirrorTracker::default(),
        }
    }

    fn forget_rejected_cookies(&self, task: &DownloadTask) {
        let error = task.error_message.as_deref().unwrap_or_default();
        let url = match parse_cf_host(error) {
            Some(host) => format!("https://{host}/"),
            None => task.uris.first().cloned().unwrap_or_default(),
        };
        let Some(entry) = self.cookies.find_for_url(&url) else {
            return;
        };
        if let Err(error) = self.cookies.remove(&entry.host) {
            tracing::warn!(
                "[task:{}] cookie store remove({}) failed: {error}",
                task.gid,
                entry.host
            );
        }
    }
}

impl Runner for HttpRunner {
    fn label(&self) -> &'static str {
        "http"
    }

    fn run(self: Arc<Self>, job: Job) -> BoxFuture<'static, Ended> {
        Box::pin(async move {
            let path =
                http::run_http_download(&job, &self.chunks, &self.mirrors, &self.clients).await?;
            Ok(path)
        })
    }

    fn show(&self, job: &Job, task: &mut DownloadTask) {
        show_numbers(&job.progress, task);
        show_file(job, task);
        if task.total_length > 0 && task.connections > 1 {
            task.chunk_progress = chunk_progress(&self.chunks, task.total_length);
        } else {
            task.chunk_progress.clear();
        }
        // After an edit the statistics belong to the mirrors the task had before
        if task.uris == job.uris {
            task.mirror_progress = match task.uris.len() {
                0 | 1 => Vec::new(),
                _ => self.mirrors.snapshot(),
            };
        }
    }

    fn complete(&self, task: &mut DownloadTask, path: &Path) {
        complete_under_new_name(task, path);
    }

    fn fail(&self, task: &mut DownloadTask, code: ErrorCode) {
        if code == ErrorCode::CLOUDFLARE_CHALLENGE {
            self.forget_rejected_cookies(task);
        }
    }
}

pub(super) struct FtpRunner;

impl Runner for FtpRunner {
    fn label(&self) -> &'static str {
        "ftp"
    }

    fn run(self: Arc<Self>, job: Job) -> BoxFuture<'static, Ended> {
        Box::pin(async move { Ok(crate::engine::ftp::run_ftp_download(&job).await?) })
    }
}

pub(super) fn chunk_counters(options: &EngineOptions) -> Vec<Arc<AtomicU64>> {
    let split = options.global.get("split").and_then(json_u64).unwrap_or(1);
    (0..split.max(1)).map(|_| Arc::default()).collect()
}

fn chunk_progress(chunks: &[Arc<AtomicU64>], total: u64) -> Vec<ChunkProgress> {
    if chunks.is_empty() {
        return Vec::new();
    }
    let split_count = chunks.len() as u64;
    let chunk_size = total / split_count;
    chunks
        .iter()
        .enumerate()
        .map(|(i, cc)| {
            let baseline = if i as u64 == split_count - 1 {
                total - chunk_size * (split_count - 1)
            } else {
                chunk_size
            };
            let completed = cc.load(Ordering::Relaxed);
            ChunkProgress {
                completed,
                total: completed.max(baseline),
            }
        })
        .collect()
}

pub(super) fn apply_stored_cookies(
    store: &CookieStore,
    uris: &[String],
    merged: &mut Map<String, Value>,
) {
    if merged
        .get("risuko-rpc-untrusted")
        .and_then(json_bool)
        .unwrap_or(false)
    {
        return;
    }
    let Some(primary) = uris.first() else {
        return;
    };
    let has_cookie = merged
        .get("cookie")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.is_empty())
        || merged
            .get("header")
            .map(header_contains_cookie)
            .unwrap_or(false);

    let mut matched_hosts: Vec<String> = Vec::new();
    let mut primary_entry: Option<crate::engine::cookie_store::CookieEntry> = None;
    let mut per_uri = Map::new();
    let mut any_uri_cookie = false;

    for (idx, uri) in uris.iter().enumerate() {
        let entry = store.find_for_url(uri).filter(|e| !e.cookies.is_empty());
        if let Some(entry) = entry {
            if !matched_hosts.iter().any(|h| h == &entry.host) {
                matched_hosts.push(entry.host.clone());
            }
            if !has_cookie {
                let is_https = uri
                    .split_once("://")
                    .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https"));
                let header =
                    crate::engine::cookie_store::cookies_to_header_for(&entry.cookies, is_https);
                if !header.is_empty() {
                    any_uri_cookie = true;
                }
                per_uri.insert(uri.clone(), Value::String(header));
            }
            if idx == 0 {
                primary_entry = Some(entry);
            }
        } else if !has_cookie {
            per_uri.insert(uri.clone(), Value::String(String::new()));
        }
    }

    if let Some(entry) = primary_entry.as_ref() {
        tracing::debug!(
            "apply_stored_cookies: matched stored entry (browser={}, {} cookie(s))",
            entry.browser_id,
            entry.cookies.len(),
        );
        if !has_cookie {
            let is_https = primary
                .split_once("://")
                .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https"));
            let cookie_header =
                crate::engine::cookie_store::cookies_to_header_for(&entry.cookies, is_https);
            if !cookie_header.is_empty() {
                tracing::debug!(
                    "apply_stored_cookies: injecting cookie header ({} bytes)",
                    cookie_header.len(),
                );
                if is_https {
                    let plain =
                        crate::engine::cookie_store::cookies_to_header_for(&entry.cookies, false);
                    if plain != cookie_header {
                        merged.insert(http::COOKIE_HTTP_OPTION.to_string(), Value::String(plain));
                    }
                }
                merged.insert("cookie".to_string(), Value::String(cookie_header));
                merged.insert(
                    http::COOKIE_HOST_OPTION.to_string(),
                    Value::String(entry.host.clone()),
                );
            }
        } else {
            tracing::debug!(
                "apply_stored_cookies: cookie already set on task, leaving stored entry untouched"
            );
        }

        let has_ua = merged
            .get("user-agent")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.is_empty());
        if !has_ua && !entry.user_agent.is_empty() {
            merged.insert(
                "user-agent".to_string(),
                Value::String(entry.user_agent.clone()),
            );
        }
    } else if !any_uri_cookie {
        tracing::debug!("apply_stored_cookies: no entry for uri={primary}");
        return;
    }

    if !has_cookie && uris.len() > 1 && any_uri_cookie {
        merged.insert(
            http::COOKIE_MIRRORS_OPTION.to_string(),
            Value::Object(per_uri),
        );
    }

    for host in matched_hosts {
        store.touch(&host);
    }
}

#[cfg(test)]
mod tests;
