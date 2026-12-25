use std::collections::BTreeMap;
use std::time::Duration;

use bytes::Bytes;
use futures_util::future::BoxFuture;
use futures_util::stream::{FuturesUnordered, StreamExt};

use super::transfer::Error;

const MIN_DEPTH: usize = 64;
const MAX_DEPTH: usize = 256;
const WINDOW_BYTES: usize = 16 * 1024 * 1024;

// Asks for `len` bytes at `offset`, an empty answer means the end of the file
pub(super) type Fetch =
    Box<dyn FnMut(u64, usize) -> BoxFuture<'static, Result<Bytes, String>> + Send>;

type Reply = (u64, usize, Result<Bytes, String>);

pub(super) struct ReadAhead {
    fetch: Fetch,
    running: FuturesUnordered<BoxFuture<'static, Reply>>,
    early: BTreeMap<u64, Bytes>,
    current: Bytes,
    requested: u64,
    delivered: u64,
    size: Option<u64>,
    read_len: usize,
    at_end: bool,
    timeout: Option<Duration>,
}

impl ReadAhead {
    pub fn new(
        fetch: Fetch,
        start: u64,
        size: Option<u64>,
        read_len: usize,
        timeout: Option<Duration>,
    ) -> Self {
        Self {
            fetch,
            running: FuturesUnordered::new(),
            early: BTreeMap::new(),
            current: Bytes::new(),
            requested: start,
            delivered: start,
            size,
            read_len,
            at_end: false,
            timeout,
        }
    }

    fn ask(&mut self, offset: u64, len: usize) {
        let reply = (self.fetch)(offset, len);
        self.running
            .push(Box::pin(async move { (offset, len, reply.await) }));
    }

    fn fill(&mut self) {
        let depth = (WINDOW_BYTES / self.read_len.max(1)).clamp(MIN_DEPTH, MAX_DEPTH);
        let span = (depth * self.read_len) as u64;
        while !self.at_end && self.running.len() < depth && self.requested - self.delivered < span {
            let len = self.within_file(self.requested, self.read_len);
            if len == 0 {
                break;
            }
            self.ask(self.requested, len);
            self.requested += len as u64;
        }
    }

    fn within_file(&self, offset: u64, len: usize) -> usize {
        self.size.map_or(len, |size| {
            usize::try_from(size.saturating_sub(offset)).map_or(len, |left| len.min(left))
        })
    }

    pub async fn next(&mut self) -> Result<&[u8], Error> {
        loop {
            self.fill();
            if let Some(data) = self.early.remove(&self.delivered) {
                self.delivered += data.len() as u64;
                self.current = data;
                return Ok(&self.current);
            }
            let reply = self.running.next();
            let reply = match self.timeout {
                Some(limit) => tokio::time::timeout(limit, reply)
                    .await
                    .map_err(|_| Error::Transient("SFTP read error: timed out".into()))?,
                None => reply.await,
            };
            let Some((offset, len, data)) = reply else {
                if !self.early.is_empty() {
                    return Err(Error::Transient(
                        "SFTP incomplete transfer: a part of the file never came".into(),
                    ));
                }
                return Ok(&[]);
            };
            let data = data.map_err(|e| Error::Transient(format!("SFTP read error: {e}")))?;
            if data.is_empty() {
                self.at_end = true;
                continue;
            }
            // the window bounds memory only while no answer is longer than its request
            if data.len() > len {
                return Err(Error::Transient(
                    "SFTP read error: the server sent more than was asked".into(),
                ));
            }
            // a server may answer with less than asked, the rest is asked for again
            let gap = offset + data.len() as u64;
            let missing = self.within_file(gap, len.saturating_sub(data.len()));
            if missing > 0 {
                self.ask(gap, missing);
            }
            self.early.insert(offset, data);
        }
    }
}

#[cfg(test)]
mod tests;
