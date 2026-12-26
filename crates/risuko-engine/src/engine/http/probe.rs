use std::time::{Duration, Instant};

use risuko_http::header::{
    HeaderMap, ACCEPT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE, RANGE, TRANSFER_ENCODING,
};
use risuko_http::{Client, Response};
use tokio_util::sync::CancellationToken;

use super::error::HttpError;
use super::sidecar::Validators;
use super::transfer::{reconnect_delay, sleep, within, Interrupted};
use super::{balance, names, reply};

const QUICK_FAILURE: Duration = Duration::from_secs(5);

pub(super) struct Remote {
    pub length: u64,
    pub validators: Validators,
    pub final_url: Option<String>,
}

#[derive(Default)]
pub(super) struct Probe {
    pub remote: Option<Remote>,
    pub filename: Option<String>,
    pub media_type: Option<String>,
    // The whole file, when the server answered the one byte request with all of it
    pub body: Option<Response>,
}

pub(super) struct Patience<'a> {
    pub cancel: &'a CancellationToken,
    pub idle: Option<Duration>,
    // Retries for a download that has progress to lose
    pub resume_retries: Option<u32>,
    pub can_use_several: bool,
    pub has_fallback: bool,
    pub is_last_mirror: bool,
}

fn is_worth_one_more(error: &HttpError, took: Duration, has_fallback: bool) -> bool {
    match error {
        HttpError::ProbeStatus(status) => matches!(status, 429 | 500 | 502 | 503 | 504),
        HttpError::Network(_) => !has_fallback && took < QUICK_FAILURE,
        _ => false,
    }
}

pub(super) async fn probe_patiently(
    client: &Client,
    uri: &str,
    headers: &HeaderMap,
    patience: Patience<'_>,
) -> Result<Probe, HttpError> {
    let mut attempt = 0;
    loop {
        let sent = Instant::now();
        let probing = probe(client, uri, headers, patience.cancel);
        let error = match within(patience.idle, patience.cancel, probing).await {
            Ok(Ok(probe)) => return Ok(probe),
            Ok(Err(error)) => error,
            Err(Interrupted::Cancelled) => return Err(HttpError::Cancelled),
            Err(Interrupted::TimedOut) => HttpError::ProbeTimeout,
        };
        let retries = patience.resume_retries.unwrap_or_else(|| {
            let is_worth_it = patience.can_use_several
                && is_worth_one_more(&error, sent.elapsed(), patience.has_fallback);
            u32::from(is_worth_it)
        });
        let is_blocked = matches!(error, HttpError::Cloudflare { .. });
        if is_blocked || attempt >= retries || patience.cancel.is_cancelled() {
            return Err(error);
        }
        attempt += 1;
        tracing::warn!("Range probe attempt {attempt}/{retries} failed: {error}");
        let is_long = patience.resume_retries.is_some() && patience.is_last_mirror;
        let delay = if is_long && error.is_transport() {
            reconnect_delay(attempt)
        } else {
            Duration::from_secs(u64::from(attempt))
        };
        if !sleep(patience.cancel, delay).await {
            return Err(HttpError::Cancelled);
        }
    }
}

async fn probe(
    client: &Client,
    uri: &str,
    headers: &HeaderMap,
    cancel: &CancellationToken,
) -> Result<Probe, HttpError> {
    let response = client
        .get(uri)
        .headers(headers.clone())
        .header(RANGE, "bytes=0-0")
        .header(ACCEPT_ENCODING, "identity")
        .send()
        .await
        .map_err(|e| HttpError::Network(format!("Range probe request failed: {e}")))?;
    let response = reply::refuse_cloudflare(response, uri, cancel).await?;

    let status = response.status().as_u16();
    if status >= 400 {
        reply::drain(response, cancel).await;
        return Err(HttpError::ProbeStatus(status));
    }
    let answer = response.headers();
    let mut probe = Probe {
        filename: names::filename_from_content_disposition(answer),
        media_type: reply::media_type(answer),
        ..Probe::default()
    };
    if reply::coding(answer).is_some() {
        return Ok(probe);
    }
    // A one byte or Content-Range 200 may be the probed range rather than the file
    let is_whole_file = status == 200
        && response.content_length() != Some(1)
        && !answer.contains_key(CONTENT_RANGE);
    let is_chunked = reply::text(answer, TRANSFER_ENCODING).is_some_and(|codings| {
        codings
            .split(',')
            .any(|coding| coding.trim().eq_ignore_ascii_case("chunked"))
    });
    if status != 206 || is_chunked {
        probe.body = is_whole_file.then_some(response);
        return Ok(probe);
    }
    let Some(total) = reply::content_range(answer).and_then(|range| range.total) else {
        return Ok(probe);
    };
    probe.remote = Some(Remote {
        length: total,
        validators: Validators {
            etag: reply::etag(answer),
            last_modified: reply::last_modified(answer),
            origin: url_origin(uri),
        },
        final_url: Some(response.url().to_string()),
    });
    tracing::debug!(
        "Range probe: {total} bytes, content-length={:?}",
        answer.get(CONTENT_LENGTH)
    );
    if response
        .content_length()
        .is_some_and(|length| length <= 1024)
    {
        let _ = response.bytes_limited(1024).await;
    }
    Ok(probe)
}

// The form is kept in the sidecar files
pub(super) fn url_origin(uri: &str) -> Option<String> {
    let url = url::Url::parse(uri).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    Some(match url.port_or_known_default() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    })
}

// None when the server could not be asked
pub(super) async fn accepts_new_ranges(
    client: &Client,
    uri: &str,
    headers: &HeaderMap,
    offset: u64,
    etag: Option<&str>,
    last_modified: Option<&str>,
) -> Option<bool> {
    let asked = async {
        let request = client
            .get(uri)
            .headers(headers.clone())
            .header(ACCEPT_ENCODING, "identity")
            .header(RANGE, format!("bytes={offset}-{offset}"));
        let response = reply::with_validators(request, etag, last_modified)
            .send()
            .await
            .ok()?;
        let is_accepted =
            response.status().as_u16() == 206 && !reply::etag_differs(response.headers(), etag);
        if response
            .content_length()
            .is_some_and(|length| length <= 1024)
        {
            let _ = response.bytes_limited(1024).await;
        }
        Some(is_accepted)
    };
    tokio::time::timeout(balance::STALL, asked).await.ok()?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_quick_or_temporary_probe_failures_are_tried_again() {
        let quick = Duration::from_millis(1);
        let unreachable = HttpError::Network("Range probe request failed: refused".into());
        assert!(is_worth_one_more(&HttpError::ProbeStatus(503), quick, true));
        assert!(!is_worth_one_more(
            &HttpError::ProbeStatus(404),
            quick,
            false
        ));
        assert!(is_worth_one_more(&unreachable, quick, false));
        assert!(!is_worth_one_more(&unreachable, quick, true));
        assert!(!is_worth_one_more(&unreachable, QUICK_FAILURE, false));
        assert!(!is_worth_one_more(&HttpError::ProbeTimeout, quick, false));
    }
}
