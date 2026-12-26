use std::time::Duration;

use futures_util::{StreamExt, TryStreamExt};
use risuko_http::{Method, StatusCode, Url};
use sha2::{Digest, Sha256};

use super::{refused_by_s3, retry_timeouts, uri_encode, S3Sink, UNSIGNED};
use crate::engine::upload::sink::{send_file, Control, Source, UploadError};
use crate::engine::util::{ERROR_SNIPPET_BYTES, RESPONSE_BODY_LIMIT};

const DEFAULT_PART_SIZE: u64 = 64 * 1024 * 1024;

const MAX_PARTS: u64 = 10_000;

const MULTIPART_CONCURRENCY: usize = 4;

const PART_ATTEMPTS: u32 = 6;

const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);

const ANSWER_CUT_OFF: &str = "S3 CompleteMultipart answer was cut off";

impl S3Sink {
    pub(super) async fn upload_multipart(
        &self,
        source: &Source,
        url: &Url,
        control: &Control,
    ) -> Result<(), UploadError> {
        // Not cut short by a cancel: without the id the started upload could not be removed
        let upload_id = self.initiate(url).await?;
        let result = control
            .unless_cancelled(async {
                let parts = self.upload_parts(source, url, &upload_id, control).await?;
                self.complete(url, &upload_id, &parts, source.len).await
            })
            .await;
        if result.is_err() {
            if let Err(e) = self.abort(url, &upload_id).await {
                tracing::warn!("S3 abort multipart {upload_id}: {e}");
            }
        }
        result
    }

    async fn initiate(&self, url: &Url) -> Result<String, UploadError> {
        let mut url = url.clone();
        url.set_query(Some("uploads="));
        let response = self
            .signed(Method::POST, &url, UNSIGNED)
            .header("content-length", "0")
            .timeout(CONTROL_TIMEOUT)
            .send()
            .await
            .map_err(|e| UploadError::transient(format!("S3 initiate multipart: {e}")))?;
        if !response.status().is_success() {
            return Err(refused_by_s3("S3 initiate multipart", response).await);
        }
        let body = response
            .text_limited(RESPONSE_BODY_LIMIT)
            .await
            .map_err(|e| UploadError::transient(format!("S3 initiate multipart read body: {e}")))?;
        parse_upload_id(&body).ok_or_else(|| {
            UploadError::transient(format!(
                "S3 initiate multipart: missing UploadId in response: {body}"
            ))
        })
    }

    async fn upload_parts(
        &self,
        source: &Source,
        url: &Url,
        upload_id: &str,
        control: &Control,
    ) -> Result<Vec<(u64, String)>, UploadError> {
        let size = choose_part_size(source.len);
        let parts = (0..source.len.div_ceil(size)).map(|index| {
            let offset = index * size;
            let len = size.min(source.len - offset);
            async move {
                let number = index + 1;
                let mut url = url.clone();
                url.set_query(Some(&format!(
                    "partNumber={number}&uploadId={}",
                    uri_encode(upload_id, true)
                )));
                let etag = self.upload_part(source, &url, offset, len, control).await;
                etag.map(|etag| (number, etag)).map_err(|e| UploadError {
                    message: format!("S3 UploadPart {number}: {e}"),
                    ..e
                })
            }
        });
        let mut done: Vec<_> = futures_util::stream::iter(parts)
            .buffer_unordered(MULTIPART_CONCURRENCY)
            .try_collect()
            .await?;
        done.sort_by_key(|(number, _)| *number);
        Ok(done)
    }

    async fn upload_part(
        &self,
        source: &Source,
        url: &Url,
        offset: u64,
        len: u64,
        control: &Control,
    ) -> Result<String, UploadError> {
        let mut attempt = 1;
        loop {
            let request = self.signed(Method::PUT, url, UNSIGNED);
            let result = match send_file(request, source, offset, len, control).await {
                Ok(response) if response.status().is_success() => response
                    .headers()
                    .get("etag")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string)
                    .ok_or_else(|| UploadError::fatal("missing ETag header")),
                Ok(response) => Err(refused_by_s3("the server", response).await),
                Err(e) => Err(e),
            };
            let error = match result {
                Ok(etag) => return Ok(etag),
                Err(error) => error,
            };
            let Some(backoff) = retry_delay(attempt).filter(|_| error.retryable) else {
                return Err(error);
            };
            tracing::warn!("S3 UploadPart at {offset} attempt {attempt} failed: {error}");
            tokio::time::sleep(backoff).await;
            attempt += 1;
        }
    }

    async fn complete(
        &self,
        url: &Url,
        upload_id: &str,
        parts: &[(u64, String)],
        expected_size: u64,
    ) -> Result<(), UploadError> {
        let mut attempt = 1;
        let mut earlier: Option<UploadError> = None;
        let mut was_accepted = false;
        loop {
            let error = match self.complete_once(url, upload_id, parts).await {
                Ok(()) => return Ok(()),
                Err(error) => error,
            };
            // The upload is gone when an earlier request got through and only its answer was lost
            if error.message.contains("<Code>NoSuchUpload</Code>") {
                if was_accepted && self.has_object(url, expected_size).await {
                    return Ok(());
                }
                return Err(earlier.unwrap_or(error));
            }
            was_accepted |= error.message.starts_with(ANSWER_CUT_OFF);
            let Some(backoff) = retry_delay(attempt).filter(|_| error.retryable) else {
                return Err(error);
            };
            tracing::warn!("S3 CompleteMultipart attempt {attempt} failed: {error}");
            tokio::time::sleep(backoff).await;
            earlier = Some(error);
            attempt += 1;
        }
    }

    async fn complete_once(
        &self,
        url: &Url,
        upload_id: &str,
        parts: &[(u64, String)],
    ) -> Result<(), UploadError> {
        let body = build_complete_xml(parts).into_bytes();
        let payload_hash = hex::encode(Sha256::digest(&body));
        let response = self
            .signed(Method::POST, &with_upload_id(url, upload_id), &payload_hash)
            .body(body)
            .header("content-type", "application/xml")
            .timeout(Duration::from_secs(300))
            .send()
            .await
            .map_err(|e| UploadError::transient(format!("S3 CompleteMultipart: {e}")))?;
        let status = response.status();
        let answer = match response.text_limited(RESPONSE_BODY_LIMIT).await {
            Ok(answer) => answer,
            // S3 can still report a failure after a 200, so half an answer is not a success
            Err(e) if status.is_success() => {
                return Err(UploadError::transient(format!("{ANSWER_CUT_OFF}: {e}")))
            }
            Err(_) => String::new(),
        };
        if !status.is_success() {
            let message = format!("S3 CompleteMultipart returned {status}: {answer}");
            let error = UploadError::http(status.as_u16(), message);
            return Err(retry_timeouts(status, error));
        }
        if answer.contains("<Error>") {
            return Err(UploadError::transient(format!(
                "S3 CompleteMultipart error body: {answer}"
            )));
        }
        if !answer.contains("</CompleteMultipartUploadResult>")
            && !answer.contains("<CompleteMultipartUploadResult/>")
        {
            return Err(UploadError::transient(format!(
                "{ANSWER_CUT_OFF}: incomplete body"
            )));
        }
        Ok(())
    }

    async fn has_object(&self, url: &Url, expected_size: u64) -> bool {
        let request = self
            .signed(Method::HEAD, url, UNSIGNED)
            .timeout(CONTROL_TIMEOUT);
        let Ok(response) = request.send().await else {
            return false;
        };
        let length = response
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        response.status() == StatusCode::OK && length == Some(expected_size)
    }

    async fn abort(&self, url: &Url, upload_id: &str) -> Result<(), String> {
        let response = self
            .signed(Method::DELETE, &with_upload_id(url, upload_id), UNSIGNED)
            .timeout(CONTROL_TIMEOUT)
            .send()
            .await
            .map_err(|e| format!("S3 AbortMultipart: {e}"))?;
        let status = response.status();
        if !status.is_success() && status != StatusCode::NOT_FOUND {
            let body = response.snippet(ERROR_SNIPPET_BYTES).await;
            return Err(format!("S3 AbortMultipart returned {status}: {body}"));
        }
        Ok(())
    }
}

fn with_upload_id(url: &Url, upload_id: &str) -> Url {
    let mut url = url.clone();
    url.set_query(Some(&format!("uploadId={}", uri_encode(upload_id, true))));
    url
}

fn retry_delay(attempt: u32) -> Option<Duration> {
    (attempt < PART_ATTEMPTS).then(|| Duration::from_secs((1u64 << (attempt - 1)).min(16)))
}

fn choose_part_size(file_size: u64) -> u64 {
    let mut size = DEFAULT_PART_SIZE;
    while file_size.div_ceil(size) > MAX_PARTS {
        size = size.saturating_mul(2);
    }
    size
}

fn parse_upload_id(xml: &str) -> Option<String> {
    let (_, rest) = xml.split_once("<UploadId>")?;
    let (id, _) = rest.split_once("</UploadId>")?;
    Some(id.to_string())
}

fn build_complete_xml(parts: &[(u64, String)]) -> String {
    let parts: String = parts
        .iter()
        .map(|(number, etag)| {
            format!("<Part><PartNumber>{number}</PartNumber><ETag>{etag}</ETag></Part>")
        })
        .collect();
    format!("<CompleteMultipartUpload>{parts}</CompleteMultipartUpload>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_grow_so_that_their_number_stays_in_bounds() {
        assert_eq!(choose_part_size(10 << 30), DEFAULT_PART_SIZE);
        let two_tb = 2 << 40;
        assert!(two_tb_parts(two_tb) <= MAX_PARTS);
        assert!(choose_part_size(two_tb) > DEFAULT_PART_SIZE);
    }

    fn two_tb_parts(len: u64) -> u64 {
        len.div_ceil(choose_part_size(len))
    }

    #[test]
    fn a_part_is_tried_six_times_with_a_capped_back_off() {
        let waits: Vec<u64> = (1..)
            .map_while(retry_delay)
            .map(|wait| wait.as_secs())
            .collect();
        assert_eq!(waits, [1, 2, 4, 8, 16]);
    }
}
