use std::fs::File;
use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use risuko_util::limiter::Throttle;
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use super::plan::Plan;

// Buffered bytes must not wait longer than this to reach the file and the progress counters
const TICK: Duration = Duration::from_millis(100);

// Two per connection, one filling while the other is written
// Measured at full speed: smaller ones cost more writes, larger ones only take memory
pub(super) fn buffer_size(connections: usize) -> usize {
    match connections {
        0..=1 => 1 << 20,
        2..=3 => 512 << 10,
        4..=16 => 256 << 10,
        many => ((4 << 20) / many).max(32 << 10),
    }
}

pub(super) struct Counters {
    pub completed: Arc<AtomicU64>,
    pub piece: Option<(Arc<Plan>, usize)>,
}

impl Counters {
    fn add(&self, bytes: u64) {
        self.completed.fetch_add(bytes, Ordering::Relaxed);
        if let Some((plan, piece)) = &self.piece {
            plan.add_written(*piece, bytes);
        }
    }
}

enum Block {
    Buffer(Vec<u8>),
    Chunk(Bytes),
}

pub(super) struct Sink {
    file: Arc<File>,
    counters: Arc<Counters>,
    offset: u64,
    capacity: usize,
    buffer: Vec<u8>,
    spare: Vec<u8>,
    writing: Option<JoinHandle<std::io::Result<Block>>>,
}

impl Sink {
    pub(super) fn new(
        file: Arc<File>,
        offset: u64,
        capacity: usize,
        left: Option<u64>,
        counters: Counters,
    ) -> Self {
        // Nothing needs a buffer larger than itself
        let left = left.and_then(|left| usize::try_from(left).ok());
        let capacity = left.map_or(capacity, |left| left.clamp(1, capacity));
        Self {
            file,
            counters: Arc::new(counters),
            offset,
            capacity,
            buffer: Vec::new(),
            spare: Vec::new(),
            writing: None,
        }
    }

    pub(super) async fn write(&mut self, mut bytes: Bytes) -> Result<(), String> {
        if self.buffer.is_empty() && bytes.len() >= self.capacity {
            return self.submit(Block::Chunk(bytes)).await;
        }
        while !bytes.is_empty() {
            if self.buffer.capacity() == 0 {
                self.buffer.reserve_exact(self.capacity);
            }
            let room = self.capacity - self.buffer.len();
            let part = bytes.split_to(bytes.len().min(room));
            self.buffer.extend_from_slice(&part);
            if self.buffer.len() >= self.capacity {
                self.flush().await?;
            }
        }
        Ok(())
    }

    pub(super) async fn flush(&mut self) -> Result<(), String> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        self.wait().await?;
        let full = std::mem::replace(&mut self.buffer, std::mem::take(&mut self.spare));
        self.submit(Block::Buffer(full)).await
    }

    async fn submit(&mut self, block: Block) -> Result<(), String> {
        self.wait().await?;
        let (file, counters, offset) = (self.file.clone(), self.counters.clone(), self.offset);
        let length = match &block {
            Block::Buffer(buffer) => buffer.len(),
            Block::Chunk(chunk) => chunk.len(),
        } as u64;
        self.offset += length;
        self.writing = Some(tokio::task::spawn_blocking(move || {
            let data: &[u8] = match &block {
                Block::Buffer(buffer) => buffer,
                Block::Chunk(chunk) => chunk,
            };
            risuko_util::pwrite_all(&file, offset, data)?;
            counters.add(length);
            Ok(block)
        }));
        Ok(())
    }

    async fn wait(&mut self) -> Result<(), String> {
        let Some(writing) = self.writing.take() else {
            return Ok(());
        };
        match writing.await {
            Ok(Ok(Block::Buffer(mut buffer))) => {
                buffer.clear();
                self.spare = buffer;
                Ok(())
            }
            Ok(Ok(Block::Chunk(_))) => Ok(()),
            Ok(Err(e)) => Err(self.give_up(format!("Write failed: {e}"))),
            Err(e) => Err(self.give_up(format!("Write task failed: {e}"))),
        }
    }

    // Writing on would count bytes behind the gap, and a resume would keep it
    fn give_up(&mut self, error: String) -> String {
        self.buffer = Vec::new();
        error
    }

    pub(super) async fn finish(mut self) -> Result<u64, String> {
        self.flush().await?;
        self.wait().await?;
        Ok(self.offset)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Broken {
    Cancelled,
    Idle,
    Stream(String),
    Storage(String),
}

pub(super) struct Flow<'a> {
    pub cancel: &'a CancellationToken,
    pub throttle: &'a Throttle,
    pub idle: Option<Duration>,
}

pub(super) async fn transfer<S, E>(
    body: S,
    mut sink: Sink,
    limit: Option<u64>,
    flow: Flow<'_>,
) -> Result<u64, Broken>
where
    S: Stream<Item = Result<Bytes, E>>,
    E: std::fmt::Display,
{
    let pumped = pump(pin!(body), &mut sink, limit.unwrap_or(u64::MAX), flow).await;
    let written = sink.finish().await;
    match (pumped, written) {
        (Err(Broken::Cancelled), _) => Err(Broken::Cancelled),
        (_, Err(e)) => Err(Broken::Storage(e)),
        (Err(broken), Ok(_)) => Err(broken),
        (Ok(()), Ok(end)) => Ok(end),
    }
}

async fn pump<S, E>(
    mut body: std::pin::Pin<&mut S>,
    sink: &mut Sink,
    mut left: u64,
    flow: Flow<'_>,
) -> Result<(), Broken>
where
    S: Stream<Item = Result<Bytes, E>>,
    E: std::fmt::Display,
{
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut cancelled = pin!(flow.cancel.cancelled());
    let mut heard = Instant::now();
    while left > 0 {
        let item = tokio::select! {
            biased;
            _ = &mut cancelled => return Err(Broken::Cancelled),
            item = body.next() => item,
            _ = tick.tick() => {
                sink.flush().await.map_err(Broken::Storage)?;
                if flow.idle.is_some_and(|limit| heard.elapsed() >= limit) {
                    return Err(Broken::Idle);
                }
                continue;
            }
        };
        let mut bytes = match item {
            None => break,
            Some(Err(e)) => return Err(Broken::Stream(e.to_string())),
            Some(Ok(bytes)) => bytes,
        };
        // A server that sends too much must not reach the bytes of the next piece
        bytes.truncate(usize::try_from(left).unwrap_or(usize::MAX));
        left -= bytes.len() as u64;
        while !bytes.is_empty() {
            let quantum = flow.throttle.quantum();
            if quantum == usize::MAX {
                sink.write(bytes).await.map_err(Broken::Storage)?;
                break;
            }
            let part = bytes.split_to(bytes.len().min(quantum));
            let mut turn = pin!(flow.throttle.acquire(part.len()));
            loop {
                tokio::select! {
                    biased;
                    _ = &mut cancelled => return Err(Broken::Cancelled),
                    _ = &mut turn => break,
                    _ = tick.tick() => sink.flush().await.map_err(Broken::Storage)?,
                }
            }
            sink.write(part).await.map_err(Broken::Storage)?;
        }
        heard = Instant::now();
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Interrupted {
    Cancelled,
    TimedOut,
}

pub(super) async fn within<T>(
    limit: Option<Duration>,
    cancel: &CancellationToken,
    future: impl std::future::Future<Output = T>,
) -> Result<T, Interrupted> {
    let limited = async {
        match limit {
            Some(limit) => tokio::time::timeout(limit, future)
                .await
                .map_err(|_| Interrupted::TimedOut),
            None => Ok(future.await),
        }
    };
    tokio::select! {
        _ = cancel.cancelled() => Err(Interrupted::Cancelled),
        out = limited => out,
    }
}

pub(super) async fn sleep(cancel: &CancellationToken, duration: Duration) -> bool {
    tokio::select! {
        _ = cancel.cancelled() => false,
        _ = tokio::time::sleep(duration) => true,
    }
}

pub(super) fn reconnect_delay(attempt: u32) -> Duration {
    Duration::from_secs((1u64 << attempt.min(5)).min(30))
}

pub(super) async fn sync_file(file: &Arc<File>) -> Result<(), String> {
    let file = Arc::clone(file);
    tokio::task::spawn_blocking(move || risuko_util::sync_all(&file))
        .await
        .map_err(|e| format!("sync task join error: {e}"))?
        .map_err(|e| format!("Sync failed: {e}"))
}

#[cfg(test)]
mod tests;
