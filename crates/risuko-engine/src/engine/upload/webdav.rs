use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use risuko_http::{Client, ClientBuilder, Method, RequestBuilder, StatusCode, Url};

use super::config::{join_remote, parent_folders, validate_remote_base_path, WebdavConfig};
use super::sink::{refused, send_file, Control, Source, UploadError};
use crate::engine::util::ERROR_SNIPPET_BYTES;

const PRECREATE_DIRS_MIN_SIZE: u64 = 16 * 1024 * 1024;

const PATH_SAFE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b'/');

pub(super) struct WebdavSink {
    cfg: WebdavConfig,
    client: Client,
    base_url: Url,
}

impl WebdavSink {
    pub(super) fn new(cfg: WebdavConfig) -> Result<Self, String> {
        let endpoint = cfg.endpoint.trim_end_matches('/');
        if endpoint.is_empty() {
            return Err("WebDAV endpoint is empty".into());
        }
        let base_url = Url::parse(&format!("{endpoint}/"))
            .map_err(|e| format!("Invalid WebDAV endpoint URL: {e}"))?;
        validate_remote_base_path(&cfg.base_path)?;
        let client = ClientBuilder::new()
            .connect_timeout(Duration::from_secs(30))
            .redirect(risuko_http::Policy::none())
            .danger_accept_invalid_certs(cfg.insecure)
            .user_agent("risuko/upload")
            .build()
            .map_err(|e| format!("Failed to build HTTP client: {e}"))?;
        Ok(Self {
            cfg,
            client,
            base_url,
        })
    }

    fn authorization(&self) -> Option<String> {
        if self.cfg.username.is_empty() && self.cfg.password.is_empty() {
            return None;
        }
        let login = format!("{}:{}", self.cfg.username, self.cfg.password);
        Some(format!("Basic {}", STANDARD.encode(login)))
    }

    fn request(&self, method: Method, url: &Url) -> RequestBuilder {
        let request = self.client.request(method, url.as_str());
        match self.authorization() {
            Some(login) => request.header("authorization", login),
            None => request,
        }
    }

    fn resolve(&self, remote: &str) -> Result<Url, UploadError> {
        let path = join_remote(self.cfg.base_path.trim_matches('/'), remote);
        self.base_url
            .join(&utf8_percent_encode(&path, PATH_SAFE).to_string())
            .map_err(|e| UploadError::fatal(format!("Invalid remote path '{path}': {e}")))
    }

    pub(super) async fn upload(
        &self,
        source: &Source,
        remote: &str,
        control: &Control,
    ) -> Result<(), UploadError> {
        control
            .unless_cancelled(self.put(source, remote, control))
            .await
    }

    async fn put(
        &self,
        source: &Source,
        remote: &str,
        control: &Control,
    ) -> Result<(), UploadError> {
        let target = self.resolve(remote)?;
        let mut has_made_folders = false;
        // A 409 can arrive only after the whole body was sent
        if source.len >= PRECREATE_DIRS_MIN_SIZE {
            match self.make_folders(&target).await {
                Ok(()) => has_made_folders = true,
                Err(e) => tracing::debug!("WebDAV folders for {target} not created ahead: {e}"),
            }
        }
        loop {
            let request = self.request(Method::PUT, &target);
            match send_file(request, source, 0, source.len, control).await {
                Ok(response) if response.status().is_success() => return Ok(()),
                Ok(response)
                    if !has_made_folders
                        && matches!(
                            response.status(),
                            StatusCode::CONFLICT | StatusCode::NOT_FOUND
                        ) =>
                {
                    self.make_folders(&target).await?;
                }
                Ok(response) => return Err(refused(&format!("PUT {target}"), response).await),
                // Some servers drop the connection when the folder is missing
                Err(e) if e.retryable && !has_made_folders => {
                    if self.make_folders(&target).await.is_err() {
                        return Err(e);
                    }
                }
                Err(e) => return Err(e),
            }
            has_made_folders = true;
        }
    }

    async fn make_folders(&self, target: &Url) -> Result<(), UploadError> {
        let base = self.base_url.path().trim_end_matches('/');
        let below = target.path().strip_prefix(base).unwrap_or(target.path());
        let mkcol =
            Method::from_bytes(b"MKCOL").map_err(|e| UploadError::fatal(format!("MKCOL: {e}")))?;
        for folder in parent_folders(below) {
            let mut url = self.base_url.clone();
            url.set_path(&format!("{base}{folder}/"));
            let response = self
                .request(mkcol.clone(), &url)
                .timeout(Duration::from_secs(30))
                .send()
                .await
                .map_err(|e| UploadError::transient(format!("MKCOL: {e}")))?;
            let status = response.status();
            if !matches!(
                status,
                StatusCode::CREATED | StatusCode::METHOD_NOT_ALLOWED | StatusCode::OK
            ) {
                let body = response.snippet(ERROR_SNIPPET_BYTES).await;
                return Err(UploadError::http(
                    status.as_u16(),
                    format!("MKCOL {url} failed with status {status}: {body}"),
                ));
            }
        }
        Ok(())
    }

    pub(super) async fn test(&self) -> Result<(), String> {
        let response = self
            .request(Method::OPTIONS, &self.base_url)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| format!("OPTIONS: {e}"))?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("WebDAV server returned {status}"));
        }
        if !response.headers().contains_key("dav") {
            tracing::warn!("WebDAV test: server reachable but missing DAV header");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
