use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use risuko_util::sync::Mutex;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;

use super::sftp_packet::*;

#[cfg(test)]
pub use super::sftp_packet::Status;
pub use super::sftp_packet::{
    encode_write_packet, FileAttributes, OpenFlags, SftpError, StatusCode,
};

pub const LIMITS_EXT: &str = "limits@openssh.com";

const MAX_INCOMING_PACKET: usize = 16 * 1024 * 1024;
const WRITER_QUEUE_CAPACITY: usize = 64;

#[derive(Clone, Copy, Debug, Default)]
pub struct Limits {
    pub packet_len: Option<u64>,
    pub read_len: Option<u64>,
    pub write_len: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct LimitsExtension {
    pub max_packet_len: u64,
    pub max_read_len: u64,
    pub max_write_len: u64,
}

impl From<LimitsExtension> for Limits {
    fn from(ext: LimitsExtension) -> Self {
        Self {
            packet_len: (ext.max_packet_len > 0).then_some(ext.max_packet_len),
            read_len: (ext.max_read_len > 0).then_some(ext.max_read_len),
            write_len: (ext.max_write_len > 0).then_some(ext.max_write_len),
        }
    }
}

pub struct Version {
    pub extensions: HashMap<String, String>,
}

pub struct AttrsReply {
    pub attrs: FileAttributes,
}

pub struct HandleReply {
    pub handle: Vec<u8>,
}

pub struct DataReply {
    pub data: Bytes,
}

type PacketResult = Result<(u8, Bytes), SftpError>;

#[derive(Default)]
struct Pending {
    init: Option<oneshot::Sender<PacketResult>>,
    requests: HashMap<u32, oneshot::Sender<PacketResult>>,
    closed: Option<String>,
}

impl Pending {
    fn check_open(&self) -> Result<(), SftpError> {
        match &self.closed {
            Some(reason) => Err(SftpError::Io(reason.clone())),
            None => Ok(()),
        }
    }
}

struct Forget<'a> {
    pending: &'a Mutex<Pending>,
    id: u32,
}

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.pending.lock().requests.remove(&self.id);
    }
}

pub struct RawSftpSession {
    writer_tx: mpsc::Sender<Vec<u8>>,
    pending: Arc<Mutex<Pending>>,
    next_id: AtomicU32,
    timeout_secs: AtomicU64,
    limits: Mutex<Limits>,
    reader_task: AbortHandle,
    writer_task: AbortHandle,
}

impl Drop for RawSftpSession {
    fn drop(&mut self) {
        self.reader_task.abort();
        self.writer_task.abort();
    }
}

impl RawSftpSession {
    pub fn new<S>(stream: S) -> Self
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        Self::with_queue_capacity(stream, WRITER_QUEUE_CAPACITY)
    }

    fn with_queue_capacity<S>(stream: S, capacity: usize) -> Self
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (reader, writer) = tokio::io::split(stream);
        let pending = Arc::new(Mutex::new(Pending::default()));
        let (writer_tx, writer_rx) = mpsc::channel(capacity);
        let reader_pending = pending.clone();
        let reader_task = tokio::spawn(async move {
            let reason = read_packets(reader, &reader_pending).await;
            fail_all(&reader_pending, reason);
        });
        let writer_pending = pending.clone();
        let writer_task = tokio::spawn(async move {
            if let Err(e) = write_packets(writer, writer_rx).await {
                fail_all(&writer_pending, format!("write frame: {e}"));
            }
        });
        Self {
            writer_tx,
            pending,
            next_id: AtomicU32::new(1),
            timeout_secs: AtomicU64::new(30),
            limits: Mutex::new(Limits::default()),
            reader_task: reader_task.abort_handle(),
            writer_task: writer_task.abort_handle(),
        }
    }

    // 0 waits for ever
    pub fn set_timeout(&self, secs: u64) {
        self.timeout_secs.store(secs, Ordering::Relaxed);
    }

    pub fn set_limits(&self, limits: Limits) {
        *self.limits.lock() = limits;
    }

    async fn within<T>(secs: u64, step: impl Future<Output = T>) -> Result<T, SftpError> {
        match secs {
            0 => Ok(step.await),
            secs => tokio::time::timeout(Duration::from_secs(secs), step)
                .await
                .map_err(|_| SftpError::Timeout),
        }
    }

    async fn write_frame(&self, packet: Vec<u8>) -> Result<(), SftpError> {
        let secs = self.timeout_secs.load(Ordering::Relaxed);
        let sent = Self::within(secs, self.writer_tx.send(packet)).await?;
        sent.map_err(|_| {
            let reason = self.pending.lock().closed.clone();
            SftpError::Io(reason.unwrap_or_else(|| "session closed".to_string()))
        })
    }

    async fn reply(rx: oneshot::Receiver<PacketResult>, secs: u64) -> PacketResult {
        Self::within(secs, rx)
            .await?
            .map_err(|_| SftpError::UnexpectedBehavior("session closed".into()))?
    }

    async fn request(&self, id: u32, packet: Vec<u8>) -> PacketResult {
        if let Some(max) = self.limits.lock().packet_len {
            if packet.len() as u64 > max {
                return Err(SftpError::Limited(format!(
                    "packet length {} exceeds server limit {max}",
                    packet.len()
                )));
            }
        }
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock();
            pending.check_open()?;
            pending.requests.insert(id, tx);
        }
        let _forget = Forget {
            pending: &self.pending,
            id,
        };
        // queued reads and writes wait for those ahead, so their callers limit the gap between replies
        let secs = match packet.get(4) {
            Some(&(SSH_FXP_READ | SSH_FXP_WRITE)) => 0,
            _ => self.timeout_secs.load(Ordering::Relaxed),
        };
        self.write_frame(packet).await?;
        Self::reply(rx, secs).await
    }

    async fn call(&self, kind: u8, fill: impl FnOnce(&mut PacketBuilder)) -> PacketResult {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut packet = PacketBuilder::new(kind, id);
        fill(&mut packet);
        self.request(id, packet.finish()).await
    }

    async fn status_call(
        &self,
        kind: u8,
        fill: impl FnOnce(&mut PacketBuilder),
    ) -> Result<(), SftpError> {
        let (kind, body) = self.call(kind, fill).await?;
        expect_ok_status(kind, &body)
    }

    fn expect(wanted: u8, (kind, body): (u8, Bytes)) -> Result<Bytes, SftpError> {
        match kind {
            kind if kind == wanted => Ok(body.slice(4..)),
            SSH_FXP_STATUS => Err(parse_status(&body)),
            _ => Err(SftpError::UnexpectedPacket),
        }
    }

    pub async fn init(&self) -> Result<Version, SftpError> {
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock();
            pending.check_open()?;
            pending.init = Some(tx);
        }
        let mut frame = Vec::with_capacity(9);
        frame.extend_from_slice(&5u32.to_be_bytes());
        frame.push(SSH_FXP_INIT);
        frame.extend_from_slice(&3u32.to_be_bytes());
        self.write_frame(frame).await?;
        let (_, body) = Self::reply(rx, self.timeout_secs.load(Ordering::Relaxed)).await?;
        let mut cur = Cursor::new(&body);
        let _version = cur.read_u32()?;
        let mut extensions = HashMap::new();
        while !cur.is_empty() {
            let name = cur.read_string()?;
            extensions.insert(name, cur.read_string()?);
        }
        Ok(Version { extensions })
    }

    pub async fn limits(&self) -> Result<LimitsExtension, SftpError> {
        let reply = self
            .call(SSH_FXP_EXTENDED, |packet| packet.put_str(LIMITS_EXT))
            .await?;
        let body = Self::expect(SSH_FXP_EXTENDED_REPLY, reply)?;
        let mut cur = Cursor::new(&body);
        Ok(LimitsExtension {
            max_packet_len: cur.read_u64()?,
            max_read_len: cur.read_u64()?,
            max_write_len: cur.read_u64()?,
        })
    }

    pub async fn stat(&self, path: &str) -> Result<AttrsReply, SftpError> {
        let reply = self
            .call(SSH_FXP_STAT, |packet| packet.put_str(path))
            .await?;
        let body = Self::expect(SSH_FXP_ATTRS, reply)?;
        Ok(AttrsReply {
            attrs: parse_attrs(&mut Cursor::new(&body))?,
        })
    }

    pub async fn open(&self, path: &str, flags: OpenFlags) -> Result<HandleReply, SftpError> {
        let reply = self
            .call(SSH_FXP_OPEN, |packet| {
                packet.put_str(path);
                packet.put_u32(flags.bits());
                packet.put_u32(0);
            })
            .await?;
        let body = Self::expect(SSH_FXP_HANDLE, reply)?;
        Ok(HandleReply {
            handle: Cursor::new(&body).read_bytes()?.to_vec(),
        })
    }

    pub async fn close(&self, handle: &[u8]) -> Result<(), SftpError> {
        self.status_call(SSH_FXP_CLOSE, |packet| packet.put_bytes(handle))
            .await
    }

    pub async fn read(&self, handle: &[u8], offset: u64, len: u32) -> Result<DataReply, SftpError> {
        if let Some(max) = self.limits.lock().read_len {
            if u64::from(len) > max {
                return Err(SftpError::Limited(format!(
                    "read length {len} exceeds server limit {max}"
                )));
            }
        }
        let reply = self
            .call(SSH_FXP_READ, |packet| {
                packet.put_bytes(handle);
                packet.put_u64(offset);
                packet.put_u32(len);
            })
            .await?;
        let body = Self::expect(SSH_FXP_DATA, reply)?;
        let count = Cursor::new(&body).read_bytes()?.len();
        Ok(DataReply {
            data: body.slice(4..4 + count),
        })
    }

    pub async fn write(&self, handle: &[u8], offset: u64, data: &[u8]) -> Result<(), SftpError> {
        if let Some(max) = self.limits.lock().write_len {
            if data.len() as u64 > max {
                return Err(SftpError::Limited(format!(
                    "write length {} exceeds server limit {max}",
                    data.len()
                )));
            }
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let packet = encode_write_packet(id, handle, offset, data);
        let (kind, body) = self.request(id, packet).await?;
        expect_ok_status(kind, &body)
    }

    pub async fn mkdir(&self, path: &str) -> Result<(), SftpError> {
        self.status_call(SSH_FXP_MKDIR, |packet| {
            packet.put_str(path);
            packet.put_u32(0);
        })
        .await
    }

    pub async fn remove(&self, path: &str) -> Result<(), SftpError> {
        self.status_call(SSH_FXP_REMOVE, |packet| packet.put_str(path))
            .await
    }

    pub async fn rename(&self, old: &str, new: &str) -> Result<(), SftpError> {
        self.status_call(SSH_FXP_RENAME, |packet| {
            packet.put_str(old);
            packet.put_str(new);
        })
        .await
    }
}

async fn read_packets(mut reader: impl AsyncRead + Unpin, pending: &Mutex<Pending>) -> String {
    loop {
        let length = match reader.read_u32().await {
            Ok(length) => length as usize,
            Err(e) => return format!("read length: {e}"),
        };
        if length == 0 || length > MAX_INCOMING_PACKET {
            return format!("invalid SFTP packet length {length}");
        }
        let kind = match reader.read_u8().await {
            Ok(kind) => kind,
            Err(e) => return format!("read body: {e}"),
        };
        let mut body = BytesMut::zeroed(length - 1);
        if let Err(e) = reader.read_exact(&mut body).await {
            return format!("read body: {e}");
        }
        let body = body.freeze();
        let waiting = if kind == SSH_FXP_VERSION {
            pending.lock().init.take()
        } else {
            let Some(id) = body.first_chunk::<4>() else {
                return "truncated SFTP packet header".to_string();
            };
            pending.lock().requests.remove(&u32::from_be_bytes(*id))
        };
        if let Some(waiting) = waiting {
            let _ = waiting.send(Ok((kind, body)));
        }
    }
}

async fn write_packets(
    mut writer: impl AsyncWrite + Unpin,
    mut queue: mpsc::Receiver<Vec<u8>>,
) -> std::io::Result<()> {
    while let Some(frame) = queue.recv().await {
        writer.write_all(&frame).await?;
        while let Ok(frame) = queue.try_recv() {
            writer.write_all(&frame).await?;
        }
        writer.flush().await?;
    }
    Ok(())
}

fn fail_all(pending: &Mutex<Pending>, reason: String) {
    let mut pending = pending.lock();
    pending.closed = Some(reason.clone());
    let init = pending.init.take();
    let requests = pending.requests.drain().map(|(_, waiting)| waiting);
    for waiting in init.into_iter().chain(requests) {
        let _ = waiting.send(Err(SftpError::Io(reason.clone())));
    }
}

#[cfg(test)]
mod tests;
