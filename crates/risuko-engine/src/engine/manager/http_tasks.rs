use super::*;
use crate::engine::cookie_store::{cookies_to_header_for, CookieEntry};
use futures_util::future::BoxFuture;

pub(super) struct HttpRunner {
    clients: Arc<http::ClientCache>,
    cookies: Arc<CookieStore>,
    segments: usize,
    monitor: http::Monitor,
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
            segments: job
                .options()
                .get("split")
                .and_then(json_u64)
                .map_or(1, |split| split as usize),
            monitor: http::Monitor::default(),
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
        Box::pin(
            async move { Ok(http::run_http_download(&job, &self.monitor, &self.clients).await?) },
        )
    }

    fn show(&self, job: &Job, task: &mut DownloadTask) {
        show_numbers(&job.progress, task);
        show_file(job, task);
        task.chunk_progress = self.monitor.segments(self.segments);
        // After an edit the statistics belong to the mirrors the task had before
        if task.uris == job.uris {
            task.mirror_progress = match task.uris.len() {
                0 | 1 => Vec::new(),
                _ => self.monitor.mirrors(),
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

fn text<'a>(options: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    options
        .get(name)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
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
    let has_own_cookie = text(merged, "cookie").is_some()
        || merged.get("header").is_some_and(header_contains_cookie);
    let found: Vec<_> = uris
        .iter()
        .map(|uri| {
            (
                uri,
                store.find_for_url(uri).filter(|e| !e.cookies.is_empty()),
            )
        })
        .collect();
    let header = |uri: &str, entry: &CookieEntry| {
        let is_https = uri
            .split_once("://")
            .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https"));
        cookies_to_header_for(&entry.cookies, is_https)
    };

    if let Some((uri, Some(entry))) = found.first() {
        tracing::debug!(
            "Using {} stored cookie(s) from {}",
            entry.cookies.len(),
            entry.browser_id
        );
        let cookie = header(uri, entry);
        if !has_own_cookie && !cookie.is_empty() {
            let plain = cookies_to_header_for(&entry.cookies, false);
            // Plain HTTP links of an HTTPS task must not get the secure cookies
            if plain != cookie {
                merged.insert(http::COOKIE_HTTP_OPTION.into(), plain.into());
            }
            merged.insert("cookie".into(), cookie.into());
            merged.insert(http::COOKIE_HOST_OPTION.into(), entry.host.clone().into());
        }
        if text(merged, "user-agent").is_none() && !entry.user_agent.is_empty() {
            merged.insert("user-agent".into(), entry.user_agent.clone().into());
        }
    }

    if !has_own_cookie && uris.len() > 1 {
        let per_uri: Map<String, Value> = found
            .iter()
            .map(|(uri, entry)| {
                let cookie = entry.as_ref().map(|entry| header(uri, entry));
                ((*uri).clone(), cookie.unwrap_or_default().into())
            })
            .collect();
        if per_uri.values().any(|cookie| cookie != "") {
            merged.insert(http::COOKIE_MIRRORS_OPTION.into(), per_uri.into());
        }
    }

    for entry in found.iter().filter_map(|(_, entry)| entry.as_ref()) {
        store.touch(&entry.host);
    }
}

#[cfg(test)]
mod tests;
