use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_util::stream::{FuturesUnordered, StreamExt};
use risuko_http::Response;
use risuko_util::limiter::Throttle;
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::sync::OnceCell;

use super::decrypt::SegmentDecryptor;
use super::parser::{ByteRange, Key, Segment};
use super::request::{Requests, Trouble};
use crate::engine::job::Progress;
use crate::engine::util::{atomic_saturating_sub, redact_url};

const MAX_ATTEMPTS: u32 = 5;
const MAX_ENCRYPTED_BYTES: u64 = 512 << 20;
const IDLE_TIMEOUT: Duration = Duration::from_secs(45);
const WRITE_BUFFER_BYTES: usize = 256 * 1024;

pub(super) struct Download<'a> {
    pub requests: &'a Requests<'a>,
    pub dir: &'a Path,
    pub segments: &'a [Segment],
    pub media_sequence: u64,
    pub throttle: &'a Throttle,
    pub progress: &'a Progress,
    pub received: &'a AtomicU64,
    pub concurrency: usize,
}

type Keys<'a> = HashMap<&'a str, OnceCell<[u8; 16]>>;

impl Download<'_> {
    // A segment file only gets its name once it is whole, so one that exists is done
    pub async fn run(&self) -> Result<Vec<PathBuf>, String> {
        let paths: Vec<PathBuf> = (0..self.segments.len())
            .map(|index| self.dir.join(format!("seg_{index:06}.ts")))
            .collect();
        let mut finished = Tally::default();
        let mut pending = Vec::new();
        for (index, path) in paths.iter().enumerate() {
            match std::fs::metadata(path) {
                Ok(file) => finished.add(file.len()),
                Err(_) => pending.push(index),
            }
        }
        let progress = self.progress;
        progress.completed.store(finished.bytes, Ordering::Relaxed);
        finished.estimate(paths.len(), progress);

        let keys: Keys = self
            .segments
            .iter()
            .filter_map(|segment| segment.key.as_ref())
            .map(|key| (key.url.as_str(), OnceCell::new()))
            .collect();
        let mut pending = pending.into_iter();
        let mut running = FuturesUnordered::new();
        loop {
            while running.len() < self.concurrency.max(1) {
                let Some(index) = pending.next() else { break };
                running.push(self.segment(index, &paths[index], &keys));
            }
            progress
                .connections
                .store(running.len() as u32, Ordering::Relaxed);
            let Some(bytes) = running.next().await else {
                break;
            };
            finished.add(bytes?);
            finished.estimate(paths.len(), progress);
        }
        drop(running);
        Ok(paths)
    }

    async fn segment(&self, index: usize, path: &Path, keys: &Keys<'_>) -> Result<u64, String> {
        let segment = &self.segments[index];
        let sequence = u128::from(self.media_sequence) + index as u128;
        let mut attempt = 0;
        loop {
            attempt += 1;
            let trouble = match self.attempt(segment, sequence, path, keys).await {
                Ok(bytes) => return Ok(bytes),
                Err(trouble) => trouble,
            };
            let (message, is_offline) = match trouble {
                Trouble::Fatal(message) => {
                    let url = redact_url(&segment.url);
                    return Err(format!("Segment {url} failed: {message}"));
                }
                Trouble::Offline(message) => (message, true),
                Trouble::Retry(message) => (message, false),
            };
            if attempt >= MAX_ATTEMPTS {
                let url = redact_url(&segment.url);
                return Err(format!(
                    "Segment {url} failed after {MAX_ATTEMPTS} retries: {message}"
                ));
            }
            tokio::time::sleep(retry_delay(attempt, is_offline)).await;
        }
    }

    // The key comes first: the body is decrypted as it arrives and must not wait on a second request
    async fn decryptor(
        &self,
        key: &Key,
        sequence: u128,
        keys: &Keys<'_>,
    ) -> Result<SegmentDecryptor, Trouble> {
        let cell = keys
            .get(key.url.as_str())
            .ok_or_else(|| Trouble::Fatal("Decryption key is not listed".to_string()))?;
        let value = cell.get_or_try_init(|| self.requests.key(&key.url)).await?;
        let iv = key.iv.unwrap_or_else(|| sequence.to_be_bytes());
        Ok(SegmentDecryptor::new(*value, iv))
    }

    async fn request(&self, url: &str, range: Option<ByteRange>) -> Result<Response, Trouble> {
        let mut request = self.requests.get(url);
        if let Some(range) = range {
            let last = range.offset.saturating_add(range.length).saturating_sub(1);
            request = request.header("Range", format!("bytes={}-{last}", range.offset));
        }
        let response = tokio::time::timeout(IDLE_TIMEOUT, request.send())
            .await
            .map_err(|_| Trouble::Offline("Segment request timed out".into()))?
            .map_err(|e| Trouble::request("Segment request failed", &e))?;
        let status = response.status();
        if !status.is_success() {
            return Err(Trouble::Retry(format!("Segment HTTP {status}")));
        }
        if status != risuko_http::StatusCode::PARTIAL_CONTENT
            && range.is_some_and(|range| range.offset != 0)
        {
            return Err(Trouble::Fatal(format!(
                "Segment server ignored Range ({status})"
            )));
        }
        Ok(response)
    }

    async fn attempt(
        &self,
        segment: &Segment,
        sequence: u128,
        path: &Path,
        keys: &Keys<'_>,
    ) -> Result<u64, Trouble> {
        let mut decryptor = match &segment.key {
            Some(key) => Some(self.decryptor(key, sequence, keys).await?),
            None => None,
        };
        let range = segment.byte_range.filter(|range| range.length > 0);
        let response = self.request(&segment.url, range).await?;
        let mut remaining = range.map(|range| range.length);
        let too_large = || {
            Trouble::Fatal(format!(
                "Encrypted segment exceeds {} MiB",
                MAX_ENCRYPTED_BYTES >> 20
            ))
        };
        let expected = expected_len(remaining, response.content_length());
        if decryptor.is_some() && expected > MAX_ENCRYPTED_BYTES {
            return Err(too_large());
        }

        let failed = |e: std::io::Error| Trouble::Retry(format!("Failed to write segment: {e}"));
        let part = PartFile::new(path);
        let file = tokio::fs::File::create(&part.path).await.map_err(failed)?;
        let mut writer = BufWriter::with_capacity(WRITE_BUFFER_BYTES, file);
        let mut counted = Counted::new(&self.progress.completed);
        let mut written = 0u64;
        let mut body = response.bytes_stream();
        while remaining != Some(0) {
            let next = tokio::time::timeout(IDLE_TIMEOUT, body.next())
                .await
                .map_err(|_| Trouble::Offline("Segment body stalled".into()))?;
            let Some(chunk) = next else { break };
            let chunk =
                chunk.map_err(|e| Trouble::Offline(format!("Failed to read segment body: {e}")))?;
            let mut chunk = &chunk[..];
            if let Some(left) = remaining.as_mut() {
                chunk = &chunk[..chunk
                    .len()
                    .min(usize::try_from(*left).unwrap_or(usize::MAX))];
                *left -= chunk.len() as u64;
            }
            self.throttle.acquire_sliced(chunk.len()).await;
            counted.add(chunk.len() as u64);
            self.received
                .fetch_add(chunk.len() as u64, Ordering::Relaxed);
            let plain = match decryptor.as_mut() {
                Some(decryptor) => {
                    if counted.bytes > MAX_ENCRYPTED_BYTES {
                        return Err(too_large());
                    }
                    decryptor.push(chunk).map_err(Trouble::Retry)?
                }
                None => chunk,
            };
            writer.write_all(plain).await.map_err(failed)?;
            written += plain.len() as u64;
        }
        if remaining.is_some_and(|left| left > 0) {
            return Err(Trouble::Retry(
                "Segment ended before its byte range was complete".into(),
            ));
        }
        if let Some(decryptor) = decryptor.as_mut() {
            let tail = decryptor.finish().map_err(Trouble::Retry)?;
            writer.write_all(tail).await.map_err(failed)?;
            written += tail.len() as u64;
        }
        writer.flush().await.map_err(failed)?;
        drop(writer);
        std::fs::rename(&part.path, path).map_err(failed)?;
        counted.keep(written);
        Ok(written)
    }
}

struct Counted<'a> {
    total: &'a AtomicU64,
    bytes: u64,
}

impl<'a> Counted<'a> {
    fn new(total: &'a AtomicU64) -> Self {
        Self { total, bytes: 0 }
    }

    fn add(&mut self, bytes: u64) {
        self.bytes += bytes;
        self.total.fetch_add(bytes, Ordering::Relaxed);
    }

    fn keep(mut self, on_disk: u64) {
        atomic_saturating_sub(self.total, std::mem::take(&mut self.bytes));
        self.total.fetch_add(on_disk, Ordering::Relaxed);
    }
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        atomic_saturating_sub(self.total, self.bytes);
    }
}

struct PartFile {
    path: PathBuf,
}

impl PartFile {
    fn new(target: &Path) -> Self {
        let mut path = target.as_os_str().to_owned();
        path.push(".tmp");
        Self { path: path.into() }
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        // nothing is left under this name once the segment was renamed
        let _ = std::fs::remove_file(&self.path);
    }
}

#[derive(Default)]
struct Tally {
    segments: u64,
    bytes: u64,
}

impl Tally {
    fn add(&mut self, bytes: u64) {
        self.segments += 1;
        self.bytes += bytes;
    }

    // the size of an HLS stream is only known from the segments so far
    fn estimate(&self, of: usize, progress: &Progress) {
        if self.segments == 0 {
            return;
        }
        let whole = u128::from(self.bytes) * of as u128 / u128::from(self.segments);
        let whole = u64::try_from(whole).unwrap_or(u64::MAX);
        let completed = progress.completed.load(Ordering::Relaxed);
        progress
            .total
            .store(whole.max(completed), Ordering::Relaxed);
    }
}

fn expected_len(range: Option<u64>, content_length: Option<u64>) -> u64 {
    match (range, content_length) {
        (Some(range), Some(length)) => range.min(length),
        (Some(range), None) => range,
        (None, length) => length.unwrap_or(0),
    }
}

fn retry_delay(attempt: u32, is_offline: bool) -> Duration {
    if is_offline {
        Duration::from_secs(1 << attempt)
    } else {
        Duration::from_millis(500 << (attempt - 1))
    }
}

#[cfg(test)]
mod tests;
