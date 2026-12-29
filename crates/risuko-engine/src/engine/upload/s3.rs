mod multipart;
mod sign;

use std::time::Duration;

use risuko_http::{Client, ClientBuilder, Method, RequestBuilder, Response, StatusCode, Url};

use super::config::{join_remote, validate_remote_base_path, S3Config};
use super::sink::{refused, send_file, Control, Source, UploadError};
use crate::engine::util::ERROR_SNIPPET_BYTES;
use sign::{amz_date, authorization, host_of, uri_encode, UNSIGNED};

const MULTIPART_THRESHOLD: u64 = 128 * 1024 * 1024;

const TEST_TIMEOUT: Duration = Duration::from_secs(15);

pub(super) struct S3Sink {
    cfg: S3Config,
    client: Client,
    base_url: Url,
}

impl S3Sink {
    pub(super) fn new(cfg: S3Config) -> Result<Self, String> {
        let endpoint = cfg.endpoint.trim_end_matches('/');
        if endpoint.is_empty() {
            return Err("S3 endpoint is empty".into());
        }
        if cfg.bucket.trim().is_empty() {
            return Err("S3 bucket is empty".into());
        }
        if cfg.access_key_id.trim().is_empty() {
            return Err("S3 access key is empty".into());
        }
        if cfg.secret_access_key.trim().is_empty() {
            return Err("S3 secret access key is empty".into());
        }
        let base_url = Url::parse(endpoint).map_err(|e| format!("Invalid S3 endpoint URL: {e}"))?;
        if base_url.host_str().is_none() {
            return Err("S3 endpoint missing host".into());
        }
        validate_remote_base_path(&cfg.prefix)?;
        let client = ClientBuilder::new()
            .connect_timeout(Duration::from_secs(30))
            .redirect(risuko_http::Policy::none())
            .user_agent("risuko/upload")
            .build()
            .map_err(|e| format!("Failed to build HTTP client: {e}"))?;
        Ok(Self {
            cfg,
            client,
            base_url,
        })
    }

    // The bucket is the first folder or part of the host name
    fn url(&self, key: &str) -> Result<Url, String> {
        let bucket = uri_encode(&self.cfg.bucket, false);
        let key = uri_encode(key, false);
        let base = self.base_url.path().trim_end_matches('/');
        let mut url = self.base_url.clone();
        if self.cfg.force_path_style {
            let tail = if key.is_empty() { "" } else { "/" };
            url.set_path(&format!("{base}/{bucket}{tail}{key}"));
        } else {
            let host = self.base_url.host_str().unwrap_or_default();
            url.set_host(Some(&format!("{bucket}.{host}")))
                .map_err(|e| format!("Invalid object URL: {e}"))?;
            url.set_path(&format!("{base}/{key}"));
        }
        Ok(url)
    }

    fn object_url(&self, remote: &str) -> Result<Url, UploadError> {
        let key = join_remote(self.cfg.prefix.trim_matches('/'), remote);
        self.url(&key).map_err(UploadError::fatal)
    }

    fn signed(&self, method: Method, url: &Url, payload_hash: &str) -> RequestBuilder {
        let date = amz_date(risuko_util::now_secs());
        let authorization = authorization(&self.cfg, &method, url, payload_hash, &date);
        self.client
            .request(method, url.as_str())
            .header("host", host_of(url))
            .header("x-amz-content-sha256", payload_hash)
            .header("x-amz-date", date)
            .header("authorization", authorization)
    }

    pub(super) async fn upload(
        &self,
        source: &Source,
        remote: &str,
        control: &Control,
    ) -> Result<(), UploadError> {
        let url = self.object_url(remote)?;
        if source.len > MULTIPART_THRESHOLD {
            return self.upload_multipart(source, &url, control).await;
        }
        control
            .unless_cancelled(async {
                let request = self.signed(Method::PUT, &url, UNSIGNED);
                let response = send_file(request, source, 0, source.len, control).await?;
                if response.status().is_success() {
                    return Ok(());
                }
                Err(refused_by_s3(&format!("S3 PUT {url}"), response).await)
            })
            .await
    }

    pub(super) async fn test(&self) -> Result<(), String> {
        let url = self.url("")?;
        let response = self
            .signed(Method::HEAD, &url, UNSIGNED)
            .timeout(TEST_TIMEOUT)
            .send()
            .await
            .map_err(|e| format!("HEAD bucket: {e}"))?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        if status != StatusCode::FORBIDDEN {
            let body = response.snippet(ERROR_SNIPPET_BYTES).await;
            return Err(format!("S3 HEAD bucket returned {status}: {body}"));
        }
        // A key that may only write is refused here too, so the reason decides
        let body = self
            .signed(Method::GET, &url, UNSIGNED)
            .timeout(TEST_TIMEOUT)
            .send()
            .await
            .map_err(|e| format!("GET bucket: {e}"))?
            .snippet(ERROR_SNIPPET_BYTES)
            .await;
        if is_credential_failure(&body) {
            return Err(format!("S3 credentials rejected: {body}"));
        }
        Ok(())
    }
}

async fn refused_by_s3(what: &str, response: Response) -> UploadError {
    let status = response.status();
    retry_timeouts(status, refused(what, response).await)
}

// S3 answers 400 to a body that reached it too slowly
fn retry_timeouts(status: StatusCode, mut error: UploadError) -> UploadError {
    error.retryable |=
        status == StatusCode::BAD_REQUEST && error.message.contains("<Code>RequestTimeout</Code>");
    error
}

fn is_credential_failure(body: &str) -> bool {
    [
        "SignatureDoesNotMatch",
        "InvalidAccessKeyId",
        "InvalidToken",
        "ExpiredToken",
        "AuthorizationHeaderMalformed",
        "RequestTimeTooSkewed",
    ]
    .iter()
    .any(|code| body.contains(&format!("<Code>{code}</Code>")))
}

#[cfg(test)]
mod tests;
