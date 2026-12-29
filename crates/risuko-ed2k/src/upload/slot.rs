use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use risuko_util::limiter::Throttle;
use risuko_util::sync::Mutex;
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;
use tokio::time::{Duration, Instant};

use super::queue::SessionId;
use super::Shared;
use crate::protocol::{build_sending_part, Ed2kPacket};
use crate::share::SharedFile;

const GRANT_TIMEOUT: Duration = Duration::from_secs(40);
const MAX_PENDING_BLOCKS: usize = 12;
const SERVED_MEMORY: usize = 32;
const PACKET_SIZE: u64 = 10_240;

pub(super) type SlotId = u64;

static NEXT_SLOT: AtomicU64 = AtomicU64::new(1);

// what the sending task asks of its session
pub(super) enum SessionCmd {
    Grant([u8; 16]),
    Rotate(SlotId),
    Revoke(SlotId),
    Failed(SlotId),
}

struct Blocks {
    pending: VecDeque<(u64, u64)>,
    current: Option<(u64, u64)>,
    served: VecDeque<(u64, u64)>,
    last_progress: Instant,
}

impl Blocks {
    fn knows(&self, range: (u64, u64)) -> bool {
        self.current == Some(range) || self.pending.contains(&range) || self.served.contains(&range)
    }
}

struct BlockQueue {
    state: Mutex<Blocks>,
    ready: Notify,
    busy: AtomicBool,
}

// one granted upload slot and the task sending its blocks
pub(super) struct Slot {
    pub id: SlotId,
    pub file: Arc<SharedFile>,
    blocks: Arc<BlockQueue>,
    task: JoinHandle<()>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.task.abort();
        // a kept handle would hide a deleted or replaced file and hold its disk space
        self.file.release_handle();
        self.file.stats().peer_left();
    }
}

impl Slot {
    pub fn start(
        shared: Arc<Shared>,
        session: SessionId,
        user: [u8; 16],
        file: Arc<SharedFile>,
        out: mpsc::Sender<Ed2kPacket>,
        commands: mpsc::Sender<SessionCmd>,
    ) -> Self {
        let id = NEXT_SLOT.fetch_add(1, Ordering::Relaxed);
        let blocks = Arc::new(BlockQueue {
            state: Mutex::new(Blocks {
                pending: VecDeque::new(),
                current: None,
                served: VecDeque::new(),
                last_progress: Instant::now(),
            }),
            ready: Notify::new(),
            busy: AtomicBool::new(false),
        });
        file.stats().peer_joined();
        let sender = Sender {
            shared,
            id,
            session,
            user,
            file: file.clone(),
            blocks: blocks.clone(),
            out,
        };
        let task = tokio::spawn(async move {
            let command = sender.serve().await;
            sender.blocks.busy.store(false, Ordering::Relaxed);
            if let Some(command) = command {
                let _ = commands.send(command).await;
            }
        });
        Self {
            id,
            file,
            blocks,
            task,
        }
    }

    pub fn request(&self, ranges: [(u64, u64); 3]) {
        let mut blocks = self.blocks.state.lock();
        let mut added = false;
        for (start, end) in ranges {
            if end <= start
                || blocks.pending.len() >= MAX_PENDING_BLOCKS
                || blocks.knows((start, end))
                || !self.file.range_available(start, end)
            {
                continue;
            }
            blocks.pending.push_back((start, end));
            blocks.last_progress = Instant::now();
            added = true;
        }
        drop(blocks);
        if added {
            self.blocks.ready.notify_one();
        }
    }

    pub fn is_sending(&self) -> bool {
        self.blocks.busy.load(Ordering::Relaxed)
    }

    // nothing was asked for since the grant or the last block
    pub fn is_stalled(&self, now: Instant) -> bool {
        let state = self.blocks.state.lock();
        state.current.is_none()
            && state.pending.is_empty()
            && now.saturating_duration_since(state.last_progress) >= GRANT_TIMEOUT
    }
}

struct Sender {
    shared: Arc<Shared>,
    id: SlotId,
    session: SessionId,
    user: [u8; 16],
    file: Arc<SharedFile>,
    blocks: Arc<BlockQueue>,
    out: mpsc::Sender<Ed2kPacket>,
}

impl Sender {
    fn holds_slot(&self) -> bool {
        self.shared
            .queue
            .lock()
            .holds_slot(&self.user, self.session)
    }

    // None once the connection is gone
    async fn serve(&self) -> Option<SessionCmd> {
        let throttle = Throttle::new(
            self.shared.upload_limit.clone(),
            self.file.limiter().clone(),
        );
        let hash = self.file.hash();
        loop {
            let next = {
                let mut state = self.blocks.state.lock();
                state.current = state.pending.pop_front();
                state.current
            };
            let Some((start, end)) = next else {
                self.blocks.busy.store(false, Ordering::Relaxed);
                self.blocks.ready.notified().await;
                continue;
            };
            if self.file.is_withdrawn() || !self.holds_slot() {
                return Some(SessionCmd::Revoke(self.id));
            }
            self.blocks.busy.store(true, Ordering::Relaxed);
            let reader = self.file.clone();
            match tokio::task::spawn_blocking(move || reader.read_range(start, end)).await {
                Ok(Ok(data)) => {
                    for (from, to) in packet_spans(start, end) {
                        let chunk = &data[(from - start) as usize..(to - start) as usize];
                        throttle.acquire(chunk.len()).await;
                        self.out
                            .send(build_sending_part(&hash, from, chunk))
                            .await
                            .ok()?;
                        self.file.stats().add(chunk.len() as u64);
                    }
                }
                Ok(Err(e)) => {
                    tracing::warn!("[ed2k] Cannot read {} for upload: {e}", self.file.name());
                    return Some(SessionCmd::Failed(self.id));
                }
                Err(_) => return Some(SessionCmd::Failed(self.id)),
            }
            {
                let mut state = self.blocks.state.lock();
                state.current = None;
                state.last_progress = Instant::now();
                state.served.push_back((start, end));
                if state.served.len() > SERVED_MEMORY {
                    state.served.pop_front();
                }
            }
            let mut queue = self.shared.queue.lock();
            if !queue.holds_slot(&self.user, self.session) {
                return Some(SessionCmd::Revoke(self.id));
            }
            if queue.record_sent(&self.user, end - start, Instant::now()) {
                return Some(SessionCmd::Rotate(self.id));
            }
        }
    }
}

// eMule's split: packets of 10 KiB, a short rest joins the last one
pub(super) fn packet_spans(start: u64, end: u64) -> Vec<(u64, u64)> {
    let mut spans = Vec::new();
    let mut togo = end.saturating_sub(start);
    let mut size = if togo <= PACKET_SIZE + 2600 {
        togo
    } else {
        PACKET_SIZE
    };
    while togo > 0 {
        if togo < size * 2 {
            size = togo;
        }
        togo -= size;
        let stop = end - togo;
        spans.push((stop - size, stop));
    }
    spans
}
