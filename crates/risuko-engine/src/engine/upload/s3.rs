use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{StreamExt, TryStreamExt};
use hmac::digest::KeyInit;
use hmac::{Hmac, Mac};
use risuko_http::{Client, ClientBuilder, Url};
use sha2::{Digest, Sha256};

use super::sink::{
    ensure_local_readable, run_with_stall, validate_remote_base_path, validate_remote_relative,
    Heartbeat, S3Config, UploadControl, UploadError, UploadFile, UploadSink, UPLOAD_STALL_TIMEOUT,
};
use crate::engine::util::{ERROR_SNIPPET_BYTES, RESPONSE_BODY_LIMIT};

type HmacSha256 = Hmac<Sha256>;

const UNSIGNED: &str = "UNSIGNED-PAYLOAD";

const MULTIPART_THRESHOLD: u64 = 128 * 1024 * 1024;

const PART_ATTEMPTS: u32 = 6;

const DEFAULT_PART_SIZE: u64 = 64 * 1024 * 1024;

const MIN_PART_SIZE: u64 = 5 * 1024 * 1024;

const MAX_PARTS: u64 = 10_000;

const MULTIPART_CONCURRENCY: usize = 4;

const ANSWER_CUT_OFF: &str = "S3 CompleteMultipart answer was cut off";

pub struct S3Sink {
    cfg: S3Config,
    client: Client,
    base_url: Url,
    host_header: String,
}

impl S3Sink {
    pub fn new(cfg: S3Config) -> Result<Self, String> {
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
        let host_header = match base_url.port() {
            Some(p) => format!(
                "{}:{}",
                base_url
                    .host_str()
                    .ok_or_else(|| "S3 endpoint missing host".to_string())?,
                p
            ),
            None => base_url
                .host_str()
                .ok_or_else(|| "S3 endpoint missing host".to_string())?
                .to_string(),
        };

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
            host_header,
        })
    }

    fn object_key(&self, remote_relative: &str) -> String {
        let pre = self.cfg.prefix.trim_matches('/');
        let rel = remote_relative.trim_start_matches('/');
        if pre.is_empty() {
            rel.to_string()
        } else {
            format!("{pre}/{rel}")
        }
    }

    fn object_url(&self, key: &str) -> Result<Url, String> {
        let encoded = uri_encode(key, false);
        if self.cfg.force_path_style {
            let mut u = self.base_url.clone();
            let path = format!(
                "{}/{}/{}",
                u.path().trim_end_matches('/'),
                uri_encode(&self.cfg.bucket, false),
                encoded
            );
            u.set_path(&path);
            Ok(u)
        } else {
            let host = self
                .base_url
                .host_str()
                .ok_or_else(|| "S3 endpoint missing host".to_string())?;
            let scheme = self.base_url.scheme();
            let port_part = match self.base_url.port() {
                Some(p) => format!(":{p}"),
                None => String::new(),
            };
            let base_path = self.base_url.path().trim_end_matches('/');
            let s = format!(
                "{scheme}://{}.{host}{port_part}{base_path}/{encoded}",
                uri_encode(&self.cfg.bucket, false)
            );
            Url::parse(&s).map_err(|e| format!("Invalid object URL: {e}"))
        }
    }

    fn canonical_host(&self) -> String {
        if self.cfg.force_path_style {
            self.host_header.clone()
        } else {
            format!("{}.{}", self.cfg.bucket, self.host_header)
        }
    }

    fn sign_put(&self, url: &Url, amz_date: &str, datestamp: &str) -> String {
        self.sign_request("PUT", url, "", UNSIGNED, amz_date, datestamp)
    }

    fn sign_request(
        &self,
        method: &str,
        url: &Url,
        canonical_query: &str,
        payload_hash: &str,
        amz_date: &str,
        datestamp: &str,
    ) -> String {
        let region = if self.cfg.region.trim().is_empty() {
            "us-east-1"
        } else {
            self.cfg.region.trim()
        };
        let service = "s3";
        let host = self.canonical_host();

        let canonical_uri = canonical_uri(url.path());
        let canonical_headers =
            format!("host:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n");
        let signed_headers = "host;x-amz-content-sha256;x-amz-date";
        let canonical_request = format!(
            "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
        );

        let hashed_request = hex::encode(Sha256::digest(canonical_request.as_bytes()));
        let scope = format!("{datestamp}/{region}/{service}/aws4_request");
        let string_to_sign = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{hashed_request}");

        let signing_key =
            derive_signing_key(&self.cfg.secret_access_key, datestamp, region, service);
        let signature = hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes()));

        format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope},SignedHeaders={signed_headers},Signature={signature}",
            self.cfg.access_key_id
        )
    }

    async fn upload_multipart(
        &self,
        file: &UploadFile,
        ctl: &UploadControl,
    ) -> Result<String, UploadError> {
        let key = self.object_key(&file.remote_relative);
        let url = self.object_url(&key).map_err(UploadError::fatal)?;
        let part_size = choose_part_size(file.size);

        let upload_id = self.initiate_multipart(&url, ctl).await?;

        let result = self
            .upload_parts_and_complete(file, ctl, &url, &upload_id, part_size)
            .await;

        if result.is_err() {
            if let Err(e) = self.abort_multipart(&url, &upload_id).await {
                tracing::warn!("S3 abort multipart {upload_id}: {e}");
            }
        }

        result
    }

    async fn upload_parts_and_complete(
        &self,
        file: &UploadFile,
        ctl: &UploadControl,
        url: &Url,
        upload_id: &str,
        part_size: u64,
    ) -> Result<String, UploadError> {
        let total = file.size;

        let mut descriptors: Vec<(u32, u64, u64)> = Vec::new();
        let mut offset: u64 = 0;
        let mut part_number: u32 = 1;
        while offset < total {
            let len = part_size.min(total - offset);
            descriptors.push((part_number, offset, len));
            offset += len;
            if part_number as u64 >= MAX_PARTS && offset < total {
                return Err(UploadError::fatal(format!(
                    "S3 multipart: part count exceeded {MAX_PARTS} (file too large for chosen part size)"
                )));
            }
            part_number += 1;
        }

        let uploaded = Arc::new(AtomicU64::new(0));

        let mut parts: Vec<(u32, String)> =
            futures_util::stream::iter(descriptors.into_iter().map(|(pn, off, len)| {
                let uploaded = uploaded.clone();
                async move {
                    if ctl.cancel.is_cancelled() {
                        return Err(UploadError::fatal("cancelled"));
                    }
                    let etag = self
                        .upload_part(file, ctl, url, upload_id, pn, off, len, &uploaded, total)
                        .await?;
                    Ok::<(u32, String), UploadError>((pn, etag))
                }
            }))
            .buffer_unordered(MULTIPART_CONCURRENCY)
            .try_collect()
            .await?;

        parts.sort_by_key(|(pn, _)| *pn);

        self.complete_multipart(ctl, url, upload_id, &parts, total)
            .await?;
        ctl.report(total, total);
        Ok(url.to_string())
    }

    async fn initiate_multipart(
        &self,
        url: &Url,
        ctl: &UploadControl,
    ) -> Result<String, UploadError> {
        let mut init_url = url.clone();
        init_url.set_query(Some("uploads="));
        let now = chrono_now_utc();
        let auth = self.sign_request("POST", &init_url, "uploads=", UNSIGNED, &now.0, &now.1);
        let req = self
            .client
            .post(init_url.as_str())
            .header("host", self.canonical_host())
            .header("x-amz-content-sha256", UNSIGNED)
            .header("x-amz-date", now.0)
            .header("authorization", auth)
            .header("content-length", "0")
            .timeout(Duration::from_secs(30));

        let resp = tokio::select! {
            _ = ctl.cancel.cancelled() => return Err(UploadError::fatal("cancelled")),
            r = req.send() => r.map_err(|e| UploadError::transient(format!("S3 initiate multipart: {e}")))?,
        };
        let status = resp.status();
        if !status.is_success() {
            let body = resp.snippet(ERROR_SNIPPET_BYTES).await;
            return Err(UploadError {
                message: format!("S3 initiate multipart returned {status}: {body}"),
                retryable: is_retryable_response(status.as_u16(), &body),
            });
        }
        let body = resp
            .text_limited(RESPONSE_BODY_LIMIT)
            .await
            .map_err(|e| UploadError::transient(format!("S3 initiate multipart read body: {e}")))?;
        parse_upload_id(&body).ok_or_else(|| {
            UploadError::transient(format!(
                "S3 initiate multipart: missing UploadId in response: {body}"
            ))
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn upload_part(
        &self,
        file: &UploadFile,
        ctl: &UploadControl,
        url: &Url,
        upload_id: &str,
        part_number: u32,
        offset: u64,
        len: u64,
        uploaded: &Arc<AtomicU64>,
        total: u64,
    ) -> Result<String, UploadError> {
        let mut attempt = 1;
        loop {
            let part_last = Arc::new(AtomicU64::new(0));
            let res = self
                .upload_part_once(
                    file,
                    ctl,
                    url,
                    upload_id,
                    part_number,
                    offset,
                    len,
                    uploaded,
                    total,
                    &part_last,
                )
                .await;
            let (err, retryable) = match res {
                Ok(etag) => return Ok(etag),
                Err(e) => e,
            };
            let sent = part_last.load(Ordering::Relaxed);
            crate::engine::util::atomic_saturating_sub(uploaded, sent);
            let backoff = retry_delay(attempt).filter(|_| retryable && !ctl.cancel.is_cancelled());
            let Some(backoff) = backoff else {
                return Err(UploadError {
                    message: err,
                    retryable,
                });
            };
            tracing::warn!("S3 UploadPart {part_number} attempt {attempt} failed: {err}");
            tokio::select! {
                _ = ctl.cancel.cancelled() => return Err(UploadError::fatal("cancelled")),
                _ = tokio::time::sleep(backoff) => {}
            }
            attempt += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn upload_part_once(
        &self,
        file: &UploadFile,
        ctl: &UploadControl,
        url: &Url,
        upload_id: &str,
        part_number: u32,
        offset: u64,
        len: u64,
        uploaded: &Arc<AtomicU64>,
        total: u64,
        part_last: &Arc<AtomicU64>,
    ) -> Result<String, (String, bool)> {
        let query = format!(
            "partNumber={part_number}&uploadId={}",
            uri_encode(upload_id, true)
        );
        let mut part_url = url.clone();
        part_url.set_query(Some(&query));

        let now = chrono_now_utc();
        let auth = self.sign_request("PUT", &part_url, &query, UNSIGNED, &now.0, &now.1);

        let progress = ctl.clone();
        let uploaded = uploaded.clone();
        let part_last = part_last.clone();
        let hb = Heartbeat::new();
        let hb_cb = hb.clone();
        let body = risuko_http::file_stream_body_range_with_progress(
            file.local_path.clone(),
            offset,
            len,
            move |sent| {
                hb_cb.touch();
                let prev = part_last.swap(sent, Ordering::Relaxed);
                let delta = sent.saturating_sub(prev);
                let cum = uploaded.fetch_add(delta, Ordering::Relaxed) + delta;
                progress.report(cum.min(total), total);
            },
            Some(ctl.cancel.clone()),
        );

        let req = self
            .client
            .put(part_url.as_str())
            .stream_body(body)
            .header("host", self.canonical_host())
            .header("x-amz-content-sha256", UNSIGNED)
            .header("x-amz-date", now.0)
            .header("authorization", auth)
            .header("content-length", len.to_string());

        let send_fut = async {
            req.send()
                .await
                .map_err(|e| format!("S3 UploadPart {part_number}: {e}"))
        };
        let resp = tokio::select! {
            _ = ctl.cancel.cancelled() => return Err(("cancelled".into(), false)),
            r = run_with_stall(send_fut, &hb, UPLOAD_STALL_TIMEOUT) => r.map_err(|e| (e, true))?,
        };
        let status = resp.status();
        let etag = resp
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        if !status.is_success() {
            let body = resp.snippet(ERROR_SNIPPET_BYTES).await;
            return Err((
                format!("S3 UploadPart {part_number} returned {status}: {body}"),
                is_retryable_response(status.as_u16(), &body),
            ));
        }
        etag.ok_or_else(|| {
            (
                format!("S3 UploadPart {part_number}: missing ETag header"),
                false,
            )
        })
    }

    async fn verify_completed_object(
        &self,
        ctl: &UploadControl,
        url: &Url,
        expected_size: u64,
    ) -> Result<bool, UploadError> {
        if ctl.cancel.is_cancelled() {
            return Err(UploadError::fatal("cancelled"));
        }
        let now = chrono_now_utc();
        let auth = self.sign_request("HEAD", url, "", UNSIGNED, &now.0, &now.1);
        let req = self
            .client
            .request(risuko_http::Method::HEAD, url.as_str())
            .header("host", self.canonical_host())
            .header("x-amz-content-sha256", UNSIGNED)
            .header("x-amz-date", now.0)
            .header("authorization", auth)
            .timeout(Duration::from_secs(30));

        let resp = tokio::select! {
            _ = ctl.cancel.cancelled() => return Err(UploadError::fatal("cancelled")),
            r = req.send() => match r {
                Ok(resp) => resp,
                Err(_) => return Ok(false),
            },
        };
        if resp.status() != risuko_http::StatusCode::OK {
            return Ok(false);
        }
        let content_length = resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        Ok(content_length == Some(expected_size))
    }

    async fn complete_multipart(
        &self,
        ctl: &UploadControl,
        url: &Url,
        upload_id: &str,
        parts: &[(u32, String)],
        expected_size: u64,
    ) -> Result<(), UploadError> {
        let mut attempt = 1;
        let mut earlier: Option<UploadError> = None;
        let mut accepted = false;
        loop {
            if ctl.cancel.is_cancelled() {
                return Err(UploadError::fatal("cancelled"));
            }
            let error = tokio::select! {
                _ = ctl.cancel.cancelled() => return Err(UploadError::fatal("cancelled")),
                res = self.complete_multipart_once(url, upload_id, parts) => match res {
                    Ok(()) => return Ok(()),
                    Err(error) => error,
                },
            };
            // the upload is gone when an earlier request got through and only its answer was lost
            if error.message.contains("<Code>NoSuchUpload</Code>") {
                if accepted
                    && self
                        .verify_completed_object(ctl, url, expected_size)
                        .await?
                {
                    return Ok(());
                }
                return Err(earlier.unwrap_or(error));
            }
            accepted |= error.message.starts_with(ANSWER_CUT_OFF);
            let Some(backoff) =
                retry_delay(attempt).filter(|_| error.retryable && !ctl.cancel.is_cancelled())
            else {
                return Err(error);
            };
            tracing::warn!("S3 CompleteMultipart attempt {attempt} failed: {error}");
            tokio::select! {
                _ = ctl.cancel.cancelled() => return Err(UploadError::fatal("cancelled")),
                _ = tokio::time::sleep(backoff) => {}
            }
            earlier = Some(error);
            attempt += 1;
        }
    }

    async fn complete_multipart_once(
        &self,
        url: &Url,
        upload_id: &str,
        parts: &[(u32, String)],
    ) -> Result<(), UploadError> {
        let body = build_complete_xml(parts);
        let body_bytes = body.into_bytes();
        let payload_hash = hex::encode(Sha256::digest(&body_bytes));

        let query = format!("uploadId={}", uri_encode(upload_id, true));
        let mut complete_url = url.clone();
        complete_url.set_query(Some(&query));
        let now = chrono_now_utc();
        let auth = self.sign_request("POST", &complete_url, &query, &payload_hash, &now.0, &now.1);

        let req = self
            .client
            .post(complete_url.as_str())
            .body(body_bytes)
            .header("host", self.canonical_host())
            .header("x-amz-content-sha256", payload_hash)
            .header("x-amz-date", now.0)
            .header("authorization", auth)
            .header("content-type", "application/xml")
            .timeout(Duration::from_secs(300));

        let resp = req
            .send()
            .await
            .map_err(|e| UploadError::transient(format!("S3 CompleteMultipart: {e}")))?;
        let status = resp.status();
        let resp_body = match resp.text_limited(RESPONSE_BODY_LIMIT).await {
            Ok(body) => body,
            // S3 can still report a failure after a 200, so half an answer is not a success
            Err(e) if status.is_success() => {
                return Err(UploadError::transient(format!("{ANSWER_CUT_OFF}: {e}")))
            }
            Err(_) => String::new(),
        };
        if !status.is_success() {
            return Err(UploadError {
                message: format!("S3 CompleteMultipart returned {status}: {resp_body}"),
                retryable: is_retryable_response(status.as_u16(), &resp_body),
            });
        }
        if resp_body.contains("<Error>") {
            return Err(UploadError::transient(format!(
                "S3 CompleteMultipart error body: {resp_body}"
            )));
        }
        if !resp_body.contains("</CompleteMultipartUploadResult>")
            && !resp_body.contains("<CompleteMultipartUploadResult/>")
        {
            return Err(UploadError::transient(format!(
                "{ANSWER_CUT_OFF}: incomplete body"
            )));
        }
        Ok(())
    }

    async fn abort_multipart(&self, url: &Url, upload_id: &str) -> Result<(), String> {
        let query = format!("uploadId={}", uri_encode(upload_id, true));
        let mut abort_url = url.clone();
        abort_url.set_query(Some(&query));
        let now = chrono_now_utc();
        let auth = self.sign_request("DELETE", &abort_url, &query, UNSIGNED, &now.0, &now.1);
        let req = self
            .client
            .delete(abort_url.as_str())
            .header("host", self.canonical_host())
            .header("x-amz-content-sha256", UNSIGNED)
            .header("x-amz-date", now.0)
            .header("authorization", auth)
            .timeout(Duration::from_secs(30));
        let resp = req
            .send()
            .await
            .map_err(|e| format!("S3 AbortMultipart: {e}"))?;
        let status = resp.status();
        if !status.is_success() && status.as_u16() != 404 {
            let body = resp.snippet(ERROR_SNIPPET_BYTES).await;
            return Err(format!("S3 AbortMultipart returned {status}: {body}"));
        }
        Ok(())
    }
}

impl UploadSink for S3Sink {
    fn upload<'a>(
        &'a self,
        file: &'a UploadFile,
        ctl: &'a UploadControl,
    ) -> super::sink::UploadFuture<'a> {
        Box::pin(async move {
            if ctl.cancel.is_cancelled() {
                return Err(UploadError::fatal("cancelled"));
            }
            let safe_rel =
                validate_remote_relative(&file.remote_relative).map_err(UploadError::fatal)?;
            ensure_local_readable(&file.local_path).await?;

            if file.size > MULTIPART_THRESHOLD {
                let mut safe_file = file.clone();
                safe_file.remote_relative = safe_rel;
                return self.upload_multipart(&safe_file, ctl).await;
            }

            let key = self.object_key(&safe_rel);
            let url = self.object_url(&key).map_err(UploadError::fatal)?;

            let now = chrono_now_utc();
            let amz_date = now.0;
            let datestamp = now.1;

            let auth = self.sign_put(&url, &amz_date, &datestamp);
            let total = file.size;
            let progress = ctl.clone();
            let hb = Heartbeat::new();
            let hb_cb = hb.clone();
            let body = risuko_http::file_stream_body_with_progress(
                file.local_path.clone(),
                move |sent| {
                    hb_cb.touch();
                    progress.report(sent.min(total), total)
                },
                Some(ctl.cancel.clone()),
            );

            let req = self
                .client
                .put(url.as_str())
                .stream_body(body)
                .header("host", self.canonical_host())
                .header("x-amz-content-sha256", UNSIGNED)
                .header("x-amz-date", amz_date)
                .header("authorization", auth)
                .header("content-length", file.size.to_string());

            let send_fut = async { req.send().await.map_err(|e| format!("PUT failed: {e}")) };
            let resp = tokio::select! {
                _ = ctl.cancel.cancelled() => return Err(UploadError::fatal("cancelled")),
                r = run_with_stall(send_fut, &hb, UPLOAD_STALL_TIMEOUT) => r.map_err(UploadError::transient)?,
            };

            let status = resp.status();
            if !status.is_success() {
                let location = resp
                    .headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .map(|l| format!(" (Location: {l})"))
                    .unwrap_or_default();
                let body = resp.snippet(ERROR_SNIPPET_BYTES).await;
                return Err(UploadError {
                    message: format!("S3 PUT {url} returned {status}{location}: {body}"),
                    retryable: !status.is_redirection()
                        && is_retryable_response(status.as_u16(), &body),
                });
            }

            ctl.report(file.size, file.size);
            Ok(url.to_string())
        })
    }

    fn test<'a>(&'a self) -> super::sink::TestFuture<'a> {
        Box::pin(async move {
            let url = if self.cfg.force_path_style {
                let mut u = self.base_url.clone();
                let path = format!(
                    "{}/{}",
                    u.path().trim_end_matches('/'),
                    uri_encode(&self.cfg.bucket, false)
                );
                u.set_path(&path);
                u
            } else {
                self.object_url("")?
            };

            let now = chrono_now_utc();
            let host = self.canonical_host();
            let auth = self.sign_request("HEAD", &url, "", UNSIGNED, &now.0, &now.1);

            let resp = self
                .client
                .request(risuko_http::Method::HEAD, url.as_str())
                .header("host", host)
                .header("x-amz-content-sha256", UNSIGNED)
                .header("x-amz-date", now.0)
                .header("authorization", auth)
                .timeout(Duration::from_secs(15))
                .send()
                .await
                .map_err(|e| format!("HEAD bucket: {e}"))?;

            let status = resp.status();
            if status.is_success() {
                return Ok(());
            }
            if status.as_u16() == 403 {
                let now = chrono_now_utc();
                let auth = self.sign_request("GET", &url, "", UNSIGNED, &now.0, &now.1);
                let resp = self
                    .client
                    .request(risuko_http::Method::GET, url.as_str())
                    .header("host", self.canonical_host())
                    .header("x-amz-content-sha256", UNSIGNED)
                    .header("x-amz-date", now.0)
                    .header("authorization", auth)
                    .timeout(Duration::from_secs(15))
                    .send()
                    .await
                    .map_err(|e| format!("GET bucket: {e}"))?;
                let body = resp.snippet(ERROR_SNIPPET_BYTES).await;
                if s3_error_is_credential_failure(&body) {
                    return Err(format!("S3 credentials rejected: {body}"));
                }
                return Ok(());
            }
            let body = resp.snippet(ERROR_SNIPPET_BYTES).await;
            Err(format!("S3 HEAD bucket returned {status}: {body}"))
        })
    }
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn derive_signing_key(secret: &str, datestamp: &str, region: &str, service: &str) -> Vec<u8> {
    let k_date = hmac_sha256(format!("AWS4{secret}").as_bytes(), datestamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    hmac_sha256(&k_service, b"aws4_request")
}

fn uri_encode(s: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b'/' if !encode_slash => out.push('/'),
            _ => {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

fn canonical_uri(path: &str) -> String {
    if path.is_empty() {
        "/".to_string()
    } else {
        let decoded = percent_encoding::percent_decode_str(path)
            .decode_utf8_lossy()
            .into_owned();
        uri_encode(&decoded, false)
    }
}

fn chrono_now_utc() -> (String, String) {
    let secs = risuko_util::now_secs();
    let (y, mo, d, h, mi, s) = epoch_to_ymdhms(secs);
    let amz = format!("{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}Z");
    let day = format!("{y:04}{mo:02}{d:02}");
    (amz, day)
}

fn epoch_to_ymdhms(secs: u64) -> (i64, u8, u8, u8, u8, u8) {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let h = (rem / 3600) as u8;
    let mi = ((rem % 3600) / 60) as u8;
    let s = (rem % 60) as u8;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let mo = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
    let y = if mo <= 2 { y + 1 } else { y };
    (y, mo, d, h, mi, s)
}

fn retry_delay(attempt: u32) -> Option<Duration> {
    (attempt < PART_ATTEMPTS).then(|| Duration::from_secs((1u64 << (attempt - 1)).min(16)))
}

fn is_retryable_status(code: u16) -> bool {
    code >= 500 || code == 408 || code == 429
}

fn is_retryable_response(code: u16, body: &str) -> bool {
    is_retryable_status(code) || (code == 400 && body.contains("<Code>RequestTimeout</Code>"))
}

fn s3_error_is_credential_failure(body: &str) -> bool {
    [
        "<Code>SignatureDoesNotMatch</Code>",
        "<Code>InvalidAccessKeyId</Code>",
        "<Code>InvalidToken</Code>",
        "<Code>ExpiredToken</Code>",
        "<Code>AuthorizationHeaderMalformed</Code>",
        "<Code>RequestTimeTooSkewed</Code>",
    ]
    .iter()
    .any(|code| body.contains(code))
}

fn choose_part_size(file_size: u64) -> u64 {
    let mut size = DEFAULT_PART_SIZE;
    while file_size.div_ceil(size) > MAX_PARTS {
        size = size.saturating_mul(2);
    }
    size.max(MIN_PART_SIZE)
}

fn parse_upload_id(xml: &str) -> Option<String> {
    let start = xml.find("<UploadId>")? + "<UploadId>".len();
    let end = xml[start..].find("</UploadId>")?;
    Some(xml[start..start + end].to_string())
}

fn build_complete_xml(parts: &[(u32, String)]) -> String {
    let mut s = String::with_capacity(64 + parts.len() * 96);
    s.push_str("<CompleteMultipartUpload>");
    for (n, etag) in parts {
        s.push_str("<Part><PartNumber>");
        s.push_str(&n.to_string());
        s.push_str("</PartNumber><ETag>");
        s.push_str(etag);
        s.push_str("</ETag></Part>");
    }
    s.push_str("</CompleteMultipartUpload>");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(endpoint: &str, bucket: &str, prefix: &str, path_style: bool) -> S3Config {
        S3Config {
            endpoint: endpoint.into(),
            region: "us-east-1".into(),
            bucket: bucket.into(),
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
            prefix: prefix.into(),
            force_path_style: path_style,
        }
    }

    #[test]
    fn rejects_empty_endpoint() {
        let mut c = cfg("", "bkt", "", true);
        c.endpoint = String::new();
        assert!(S3Sink::new(c).is_err());
    }

    #[test]
    fn rejects_empty_bucket() {
        let c = cfg("https://s3.amazonaws.com", "", "", false);
        assert!(S3Sink::new(c).is_err());
    }

    #[test]
    fn rejects_empty_access_key() {
        let mut c = cfg("https://s3.amazonaws.com", "bkt", "", false);
        c.access_key_id = String::new();
        assert!(S3Sink::new(c).is_err());
    }

    #[test]
    fn rejects_malformed_endpoint() {
        let c = cfg("not a url", "bkt", "", false);
        assert!(S3Sink::new(c).is_err());
    }

    #[test]
    fn object_key_no_prefix() {
        let s = S3Sink::new(cfg("https://s3.amazonaws.com", "b", "", false)).unwrap();
        assert_eq!(s.object_key("file.bin"), "file.bin");
        assert_eq!(s.object_key("/file.bin"), "file.bin");
        assert_eq!(s.object_key("dir/file.bin"), "dir/file.bin");
    }

    #[test]
    fn object_key_with_prefix() {
        let s = S3Sink::new(cfg("https://s3.amazonaws.com", "b", "uploads", false)).unwrap();
        assert_eq!(s.object_key("file.bin"), "uploads/file.bin");
        assert_eq!(s.object_key("dir/file.bin"), "uploads/dir/file.bin");
    }

    #[test]
    fn object_key_strips_prefix_slashes() {
        let s = S3Sink::new(cfg("https://s3.amazonaws.com", "b", "/uploads/", false)).unwrap();
        assert_eq!(s.object_key("file.bin"), "uploads/file.bin");
    }

    #[test]
    fn object_url_path_style() {
        let s = S3Sink::new(cfg("https://s3.amazonaws.com", "mybucket", "", true)).unwrap();
        let u = s.object_url("foo/bar.bin").unwrap();
        assert_eq!(u.as_str(), "https://s3.amazonaws.com/mybucket/foo/bar.bin");
    }

    #[test]
    fn object_url_vhost_style() {
        let s = S3Sink::new(cfg("https://s3.amazonaws.com", "mybucket", "", false)).unwrap();
        let u = s.object_url("foo/bar.bin").unwrap();
        assert_eq!(u.as_str(), "https://mybucket.s3.amazonaws.com/foo/bar.bin");
    }

    #[test]
    fn object_url_path_style_minio_with_port() {
        let s = S3Sink::new(cfg("http://minio.local:9000", "data", "", true)).unwrap();
        let u = s.object_url("a.bin").unwrap();
        assert_eq!(u.as_str(), "http://minio.local:9000/data/a.bin");
    }

    #[test]
    fn object_url_vhost_with_port() {
        let s = S3Sink::new(cfg("http://s3.local:9000", "bkt", "", false)).unwrap();
        let u = s.object_url("a.bin").unwrap();
        assert_eq!(u.as_str(), "http://bkt.s3.local:9000/a.bin");
    }

    #[test]
    fn object_url_encodes_special_chars() {
        let s = S3Sink::new(cfg("https://s3.amazonaws.com", "b", "", true)).unwrap();
        let u = s.object_url("hello world.bin").unwrap();
        assert!(u.as_str().ends_with("/b/hello%20world.bin"), "got {u}");
    }

    #[test]
    fn canonical_host_path_style_strips_bucket() {
        let s = S3Sink::new(cfg("https://s3.amazonaws.com", "mybucket", "", true)).unwrap();
        assert_eq!(s.canonical_host(), "s3.amazonaws.com");
    }

    #[test]
    fn canonical_host_vhost_prefixes_bucket() {
        let s = S3Sink::new(cfg("https://s3.amazonaws.com", "mybucket", "", false)).unwrap();
        assert_eq!(s.canonical_host(), "mybucket.s3.amazonaws.com");
    }

    #[test]
    fn canonical_host_includes_port() {
        let s = S3Sink::new(cfg("http://minio.local:9000", "bkt", "", true)).unwrap();
        assert_eq!(s.canonical_host(), "minio.local:9000");
    }

    #[test]
    fn epoch_basic() {
        let t = epoch_to_ymdhms(1_704_164_645);
        assert_eq!(t, (2024, 1, 2, 3, 4, 5));
    }

    #[test]
    fn epoch_unix_zero() {
        assert_eq!(epoch_to_ymdhms(0), (1970, 1, 1, 0, 0, 0));
    }

    #[test]
    fn epoch_leap_year_feb_29() {
        assert_eq!(epoch_to_ymdhms(1_709_164_800), (2024, 2, 29, 0, 0, 0));
    }

    #[test]
    fn epoch_y2k_boundary() {
        assert_eq!(epoch_to_ymdhms(951_868_800), (2000, 3, 1, 0, 0, 0));
    }

    #[test]
    fn uri_encode_basic() {
        assert_eq!(uri_encode("hello world", false), "hello%20world");
        assert_eq!(uri_encode("a/b c", false), "a/b%20c");
        assert_eq!(uri_encode("a/b c", true), "a%2Fb%20c");
    }

    #[test]
    fn uri_encode_preserves_unreserved() {
        assert_eq!(uri_encode("Az09-._~", false), "Az09-._~");
    }

    #[test]
    fn uri_encode_uppercases_hex() {
        assert_eq!(uri_encode("\n", false), "%0A");
        assert_eq!(uri_encode("\x7f", false), "%7F");
    }

    #[test]
    fn canonical_uri_empty_becomes_root() {
        assert_eq!(canonical_uri(""), "/");
    }

    #[test]
    fn canonical_uri_re_encodes() {
        assert_eq!(canonical_uri("/a/b%20c"), "/a/b%20c");
        assert_eq!(canonical_uri("/a/b c"), "/a/b%20c");
    }

    #[test]
    fn signing_key_matches_aws_example() {
        let key = derive_signing_key(
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            "20120215",
            "us-east-1",
            "iam",
        );
        let expected = "f4780e2d9f65fa895f9c67b32ce1baf0b0d8a43505a000a1a9e090d414db404d";
        assert_eq!(hex::encode(&key), expected);
    }

    #[test]
    fn hmac_sha256_known_vector() {
        let mac = hmac_sha256(&[0x0b; 20], b"Hi There");
        assert_eq!(
            hex::encode(&mac),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }

    #[test]
    fn sign_put_is_deterministic_for_fixed_inputs() {
        let s = S3Sink::new(cfg("https://s3.amazonaws.com", "bkt", "", true)).unwrap();
        let url = s.object_url("file.bin").unwrap();
        let a = s.sign_put(&url, "20240101T000000Z", "20240101");
        let b = s.sign_put(&url, "20240101T000000Z", "20240101");
        assert_eq!(a, b, "signing must be deterministic");
        assert!(a.starts_with("AWS4-HMAC-SHA256 "));
        assert!(a.contains("Credential=AKIAIOSFODNN7EXAMPLE/20240101/us-east-1/s3/aws4_request"));
        assert!(a.contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date"));
        assert!(a.contains("Signature="));
    }

    #[test]
    fn sign_put_different_dates_produce_different_signatures() {
        let s = S3Sink::new(cfg("https://s3.amazonaws.com", "bkt", "", true)).unwrap();
        let url = s.object_url("file.bin").unwrap();
        let a = s.sign_put(&url, "20240101T000000Z", "20240101");
        let b = s.sign_put(&url, "20240102T000000Z", "20240102");
        assert_ne!(a, b);
    }

    #[test]
    fn sign_put_falls_back_to_us_east_1_when_region_blank() {
        let mut c = cfg("https://s3.amazonaws.com", "bkt", "", true);
        c.region = "   ".into();
        let s = S3Sink::new(c).unwrap();
        let url = s.object_url("file.bin").unwrap();
        let auth = s.sign_put(&url, "20240101T000000Z", "20240101");
        assert!(auth.contains("/us-east-1/s3/"));
    }

    #[test]
    fn choose_part_size_default_for_small_files() {
        assert_eq!(choose_part_size(100 * 1024 * 1024), DEFAULT_PART_SIZE);
        assert_eq!(choose_part_size(10 * 1024 * 1024 * 1024), DEFAULT_PART_SIZE);
    }

    #[test]
    fn choose_part_size_scales_for_huge_files() {
        let two_tb = 2 * 1024 * 1024 * 1024 * 1024_u64;
        let size = choose_part_size(two_tb);
        assert!(size > DEFAULT_PART_SIZE);
        assert!(two_tb.div_ceil(size) <= MAX_PARTS);
    }

    #[test]
    fn choose_part_size_respects_min() {
        assert_eq!(choose_part_size(0), MIN_PART_SIZE.max(DEFAULT_PART_SIZE));
    }

    #[test]
    fn retryable_statuses() {
        assert!(is_retryable_status(500));
        assert!(is_retryable_status(503));
        assert!(is_retryable_status(429));
        assert!(is_retryable_status(408));
        assert!(!is_retryable_status(403));
        assert!(!is_retryable_status(400));
    }

    #[test]
    fn a_request_timeout_answer_is_retried() {
        assert!(is_retryable_response(
            400,
            "<Error><Code>RequestTimeout</Code><Message>Your socket connection to the server was not read from or written to within the timeout period.</Message></Error>"
        ));
        assert!(!is_retryable_response(
            400,
            "<Error><Code>InvalidArgument</Code></Error>"
        ));
        assert!(!is_retryable_response(400, ""));
        assert!(!is_retryable_response(403, "<Code>RequestTimeout</Code>"));
        assert!(is_retryable_response(503, ""));
    }

    const _: () = assert!(
        MULTIPART_THRESHOLD < SINGLE_PUT_HARD_LIMIT && MULTIPART_THRESHOLD >= MIN_PART_SIZE
    );

    const SINGLE_PUT_HARD_LIMIT: u64 = 5 * 1024 * 1024 * 1024;

    #[test]
    fn parse_upload_id_extracts_value() {
        let xml = r#"<?xml version="1.0"?><InitiateMultipartUploadResult><Bucket>b</Bucket><Key>k</Key><UploadId>abc-123_XYZ==</UploadId></InitiateMultipartUploadResult>"#;
        assert_eq!(parse_upload_id(xml).as_deref(), Some("abc-123_XYZ=="));
    }

    #[test]
    fn parse_upload_id_returns_none_when_missing() {
        assert_eq!(parse_upload_id("<Error>nope</Error>"), None);
    }

    #[test]
    fn build_complete_xml_orders_parts() {
        let parts = vec![(1, "\"etag1\"".to_string()), (2, "\"etag2\"".to_string())];
        let xml = build_complete_xml(&parts);
        assert_eq!(
            xml,
            "<CompleteMultipartUpload>\
             <Part><PartNumber>1</PartNumber><ETag>\"etag1\"</ETag></Part>\
             <Part><PartNumber>2</PartNumber><ETag>\"etag2\"</ETag></Part>\
             </CompleteMultipartUpload>"
        );
    }

    #[test]
    fn credential_error_codes_are_told_apart_from_access_denied() {
        for code in [
            "SignatureDoesNotMatch",
            "InvalidAccessKeyId",
            "InvalidToken",
            "ExpiredToken",
            "AuthorizationHeaderMalformed",
            "RequestTimeTooSkewed",
        ] {
            let body = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>{code}</Code><Message>m</Message></Error>"
            );
            assert!(s3_error_is_credential_failure(&body), "{code}");
        }
        assert!(!s3_error_is_credential_failure(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>AccessDenied</Code><Message>Access Denied</Message></Error>"
        ));
        assert!(!s3_error_is_credential_failure(""));
        assert!(!s3_error_is_credential_failure("service unavailable"));
    }

    #[test]
    fn rejects_parent_traversal_in_prefix() {
        for bad in ["..", "../escape", "uploads/../secret", "a/b/.."] {
            assert!(
                S3Sink::new(cfg("https://s3.amazonaws.com", "b", bad, true)).is_err(),
                "{bad}"
            );
        }
    }

    #[tokio::test]
    async fn upload_normalizes_relative_key_and_refuses_redirects() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("payload.bin");
        std::fs::write(&file_path, b"hello").unwrap();

        async fn read_put_request(
            sock: &mut tokio::net::TcpStream,
            expected_body: usize,
        ) -> String {
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = sock.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                if let Some(hdr_end) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                    if req.len() >= hdr_end + 4 + expected_body {
                        break;
                    }
                }
            }
            String::from_utf8_lossy(&req).into_owned()
        }

        let ok_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ok_port = ok_listener.local_addr().unwrap().port();
        let captured_req = Arc::new(risuko_util::sync::Mutex::new(String::new()));
        let captured_clone = Arc::clone(&captured_req);
        let ok_server = tokio::spawn(async move {
            let (mut sock, _) = ok_listener.accept().await.unwrap();
            *captured_clone.lock() = read_put_request(&mut sock, 5).await;
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            let _ = sock.shutdown().await;
        });

        let sink = S3Sink::new(cfg(
            &format!("http://127.0.0.1:{ok_port}"),
            "bkt",
            "/pre/",
            true,
        ))
        .unwrap();
        let (tx, _rx) = tokio::sync::watch::channel(super::super::sink::UploadProgress {
            uploaded: 0,
            total: 0,
        });
        let ctl = UploadControl {
            cancel: tokio_util::sync::CancellationToken::new(),
            progress: tx,
        };
        let upload_file = UploadFile {
            local_path: file_path.clone(),
            remote_relative: "/dir// sub/file.bin ".into(),
            size: 5,
        };
        let uploaded_url = sink.upload(&upload_file, &ctl).await.unwrap();
        ok_server.await.unwrap();
        assert_eq!(
            uploaded_url,
            format!("http://127.0.0.1:{ok_port}/bkt/pre/dir/%20sub/file.bin%20")
        );
        let req_line = captured_req
            .lock()
            .lines()
            .next()
            .unwrap_or_default()
            .to_string();
        assert!(
            req_line.starts_with("PUT /bkt/pre/dir/%20sub/file.bin%20 HTTP/1.1"),
            "{req_line}"
        );

        let redirect_target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = redirect_target.local_addr().unwrap().port();
        let redir_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redir_port = redir_listener.local_addr().unwrap().port();
        let redir_server = tokio::spawn(async move {
            let (mut sock, _) = redir_listener.accept().await.unwrap();
            let _ = read_put_request(&mut sock, 5).await;
            let resp = format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{target_port}/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            let _ = sock.shutdown().await;
        });

        let redir_sink = S3Sink::new(cfg(
            &format!("http://127.0.0.1:{redir_port}"),
            "bkt",
            "",
            true,
        ))
        .unwrap();
        let err = redir_sink
            .upload(
                &UploadFile {
                    local_path: file_path,
                    remote_relative: "file.bin".into(),
                    size: 5,
                },
                &ctl,
            )
            .await
            .unwrap_err();
        redir_server.await.unwrap();
        assert!(!err.retryable, "{err:?}");
        assert!(err.message.contains("307"), "{err}");
        assert!(err.message.contains("Location:"), "{err}");
        assert!(
            tokio::time::timeout(Duration::from_millis(100), redirect_target.accept())
                .await
                .is_err(),
            "redirect target must not be contacted"
        );
    }

    #[test]
    fn a_part_is_tried_six_times_with_a_capped_back_off() {
        let waits: Vec<u64> = (1..)
            .map_while(retry_delay)
            .map(|wait| wait.as_secs())
            .collect();
        assert_eq!(waits, [1, 2, 4, 8, 16]);
    }

    async fn upload_with_complete_and_head(
        answers: &'static [(&'static str, &'static str)],
        head_reply: Option<&'static str>,
    ) -> (Result<String, UploadError>, Vec<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(risuko_util::sync::Mutex::new(Vec::new()));
        let seen = requests.clone();
        let server = tokio::spawn(async move {
            let mut answers = answers.iter();
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(socket.read_u8().await.unwrap());
                }
                let head = String::from_utf8(head).unwrap();
                let body = head
                    .to_ascii_lowercase()
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:").map(str::to_string))
                    .map_or(0, |value| value.trim().parse().unwrap());
                tokio::io::copy(&mut (&mut socket).take(body), &mut tokio::io::sink())
                    .await
                    .unwrap();
                let line = head.lines().next().unwrap();
                let method = line.split(' ').next().unwrap().to_string();
                seen.lock().push(method.clone());
                if method == "HEAD" {
                    let reply = head_reply.unwrap_or(
                        "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n",
                    );
                    socket.write_all(reply.as_bytes()).await.unwrap();
                    continue;
                }
                let (status, body) = if line.contains("uploads=") {
                    ("200 OK", "<UploadId>id</UploadId>")
                } else if method == "PUT" {
                    ("200 OK", "")
                } else if method == "POST" {
                    *answers.next().unwrap()
                } else {
                    ("204 No Content", "")
                };
                let reply = if status.contains("Connection: close") {
                    format!("HTTP/1.1 {status}\r\n\r\n{body}")
                } else {
                    format!(
                        "HTTP/1.1 {status}\r\nETag: \"e\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let local_path = dir.path().join("payload.bin");
        std::fs::write(&local_path, b"hello").unwrap();
        let sink = S3Sink::new(cfg(&format!("http://127.0.0.1:{port}"), "bkt", "", true)).unwrap();
        let (tx, _rx) = tokio::sync::watch::channel(super::super::sink::UploadProgress {
            uploaded: 0,
            total: 0,
        });
        let ctl = UploadControl {
            cancel: tokio_util::sync::CancellationToken::new(),
            progress: tx,
        };
        let file = UploadFile {
            local_path,
            remote_relative: "file.bin".into(),
            size: 5,
        };
        let result = sink.upload_multipart(&file, &ctl).await;
        server.abort();
        let requests = requests.lock().clone();
        (result, requests)
    }

    async fn upload_with_complete_answers(
        answers: &'static [(&'static str, &'static str)],
    ) -> (Result<String, UploadError>, Vec<String>) {
        upload_with_complete_and_head(answers, None).await
    }

    #[tokio::test]
    async fn a_failed_complete_is_retried_without_sending_the_parts_again() {
        let (result, requests) = upload_with_complete_answers(&[
            ("503 Service Unavailable", ""),
            ("200 OK", "<CompleteMultipartUploadResult/>"),
        ])
        .await;
        result.unwrap();
        assert_eq!(requests, ["POST", "PUT", "POST", "POST"]);
    }

    #[tokio::test]
    async fn an_answer_that_is_cut_off_does_not_count_as_a_finished_upload() {
        let (result, requests) = upload_with_complete_answers(&[
            ("200 OK\r\nTransfer-Encoding: chunked", "20\r\n<Err"),
            ("200 OK", "<CompleteMultipartUploadResult/>"),
        ])
        .await;
        result.unwrap();
        assert_eq!(requests, ["POST", "PUT", "POST", "POST"]);

        let (result, requests) = upload_with_complete_answers(&[
            ("200 OK\r\nTransfer-Encoding: chunked", "20\r\n<Com"),
            ("404 Not Found", "<Error><Code>NoSuchUpload</Code></Error>"),
        ])
        .await;
        result.unwrap();
        assert_eq!(requests, ["POST", "PUT", "POST", "POST", "HEAD"]);
    }

    #[tokio::test]
    async fn no_such_upload_after_cutoff_fails_unless_head_confirms_size() {
        for head_reply in [
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\n",
        ] {
            let (result, requests) = upload_with_complete_and_head(
                &[
                    ("200 OK\r\nTransfer-Encoding: chunked", "20\r\n<Com"),
                    ("404 Not Found", "<Error><Code>NoSuchUpload</Code></Error>"),
                ],
                Some(head_reply),
            )
            .await;
            let err = result.unwrap_err();
            assert!(err.retryable, "{err}");
            assert_eq!(requests, ["POST", "PUT", "POST", "POST", "HEAD", "DELETE"]);
        }
    }

    #[tokio::test]
    async fn truncated_close_delimited_complete_body_is_treated_as_cut_off() {
        let (result, requests) = upload_with_complete_answers(&[
            ("200 OK\r\nConnection: close", "<CompleteMultipart"),
            ("200 OK", "<CompleteMultipartUploadResult/>"),
        ])
        .await;
        result.unwrap();
        assert_eq!(requests, ["POST", "PUT", "POST", "POST"]);
    }

    #[tokio::test]
    async fn cancelling_during_complete_multipart_returns_cancelled_immediately() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let complete_entered = Arc::new(tokio::sync::Notify::new());
        let entered = complete_entered.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let entered = entered.clone();
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    while !head.ends_with(b"\r\n\r\n") {
                        let Ok(b) = socket.read_u8().await else {
                            return;
                        };
                        head.push(b);
                    }
                    let head = String::from_utf8(head).unwrap();
                    let body = head
                        .to_ascii_lowercase()
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:").map(str::to_string))
                        .map_or(0, |value| value.trim().parse().unwrap());
                    let _ = tokio::io::copy(&mut (&mut socket).take(body), &mut tokio::io::sink())
                        .await;
                    let line = head.lines().next().unwrap();
                    let method = line.split(' ').next().unwrap();
                    if method == "POST" && !line.contains("uploads=") {
                        entered.notify_one();
                        std::future::pending::<()>().await;
                    }
                    let reply = if line.contains("uploads=") {
                        "HTTP/1.1 200 OK\r\nContent-Length: 23\r\nConnection: close\r\n\r\n<UploadId>id</UploadId>"
                    } else if method == "DELETE" {
                        "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    } else {
                        "HTTP/1.1 200 OK\r\nETag: \"e\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    };
                    let _ = socket.write_all(reply.as_bytes()).await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let local_path = dir.path().join("payload.bin");
        std::fs::write(&local_path, b"hello").unwrap();
        let sink = S3Sink::new(cfg(&format!("http://127.0.0.1:{port}"), "bkt", "", true)).unwrap();
        let (tx, _rx) = tokio::sync::watch::channel(super::super::sink::UploadProgress {
            uploaded: 0,
            total: 0,
        });
        let cancel = tokio_util::sync::CancellationToken::new();
        let ctl = UploadControl {
            cancel: cancel.clone(),
            progress: tx,
        };
        let file = UploadFile {
            local_path,
            remote_relative: "file.bin".into(),
            size: 5,
        };

        let trigger = tokio::spawn(async move {
            complete_entered.notified().await;
            cancel.cancel();
        });
        let err = tokio::time::timeout(Duration::from_secs(5), sink.upload_multipart(&file, &ctl))
            .await
            .expect("complete_multipart must cancel promptly")
            .unwrap_err();
        trigger.await.unwrap();
        server.abort();
        assert!(!err.retryable, "{err}");
        assert_eq!(err.message, "cancelled");
    }

    #[tokio::test]
    async fn an_upload_gone_after_a_lost_answer_reports_the_first_failure() {
        let (result, requests) = upload_with_complete_answers(&[
            ("500 Internal Server Error", ""),
            ("404 Not Found", "<Error><Code>NoSuchUpload</Code></Error>"),
        ])
        .await;
        let error = result.unwrap_err();
        assert!(error.retryable, "{error}");
        assert!(error.message.contains("500"), "{error}");
        assert_eq!(requests, ["POST", "PUT", "POST", "POST", "DELETE"]);
    }
}
