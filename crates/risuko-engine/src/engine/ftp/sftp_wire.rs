use std::collections::HashMap;
use std::fmt;
use std::ops::BitOr;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use risuko_util::sync::Mutex;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;

pub const LIMITS_EXT: &str = "limits@openssh.com";

const SSH_FXP_INIT: u8 = 1;
const SSH_FXP_VERSION: u8 = 2;
const SSH_FXP_OPEN: u8 = 3;
const SSH_FXP_CLOSE: u8 = 4;
const SSH_FXP_READ: u8 = 5;
const SSH_FXP_WRITE: u8 = 6;
const SSH_FXP_REMOVE: u8 = 13;
const SSH_FXP_MKDIR: u8 = 14;
const SSH_FXP_STAT: u8 = 17;
const SSH_FXP_RENAME: u8 = 18;
const SSH_FXP_STATUS: u8 = 101;
const SSH_FXP_HANDLE: u8 = 102;
const SSH_FXP_DATA: u8 = 103;
const SSH_FXP_ATTRS: u8 = 105;
const SSH_FXP_EXTENDED: u8 = 200;
const SSH_FXP_EXTENDED_REPLY: u8 = 201;

const MAX_INCOMING_PACKET: usize = 16 * 1024 * 1024;
const ATTR_SIZE: u32 = 0x0000_0001;
const ATTR_UIDGID: u32 = 0x0000_0002;
const ATTR_PERMISSIONS: u32 = 0x0000_0004;
const ATTR_ACMODTIME: u32 = 0x0000_0008;
const ATTR_EXTENDED: u32 = 0x8000_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenFlags(u32);

impl OpenFlags {
    pub const READ: Self = Self(0x0000_0001);
    pub const WRITE: Self = Self(0x0000_0002);
    pub const CREATE: Self = Self(0x0000_0008);
    pub const TRUNCATE: Self = Self(0x0000_0010);
}

impl BitOr for OpenFlags {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusCode {
    Ok,
    Eof,
    NoSuchFile,
    PermissionDenied,
    Failure,
    BadMessage,
    NoConnection,
    ConnectionLost,
    OpUnsupported,
    Other(u32),
}

impl StatusCode {
    fn from_u32(code: u32) -> Self {
        match code {
            0 => Self::Ok,
            1 => Self::Eof,
            2 => Self::NoSuchFile,
            3 => Self::PermissionDenied,
            4 => Self::Failure,
            5 => Self::BadMessage,
            6 => Self::NoConnection,
            7 => Self::ConnectionLost,
            8 => Self::OpUnsupported,
            other => Self::Other(other),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Status {
    pub status_code: StatusCode,
    pub error_message: String,
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.error_message.is_empty() {
            write!(f, "{:?}", self.status_code)
        } else {
            write!(f, "{:?}: {}", self.status_code, self.error_message)
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SftpError {
    #[error("SFTP status: {0}")]
    Status(Status),
    #[error("SFTP IO: {0}")]
    Io(String),
    #[error("SFTP request timed out")]
    Timeout,
    #[error("SFTP unexpected packet")]
    UnexpectedPacket,
    #[error("SFTP unexpected behavior: {0}")]
    UnexpectedBehavior(String),
    #[error("SFTP limit exceeded: {0}")]
    Limited(String),
}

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

#[derive(Clone, Debug, Default)]
pub struct FileAttributes {
    pub size: Option<u64>,
    pub mtime: Option<u32>,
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
    pub data: Vec<u8>,
}

type PacketResult = Result<(u8, Vec<u8>), SftpError>;
type PendingMap = HashMap<u32, oneshot::Sender<PacketResult>>;

struct PendingState {
    init: Option<oneshot::Sender<PacketResult>>,
    requests: PendingMap,
    closed: Option<String>,
}

struct PendingGuard<'a> {
    state: &'a Mutex<PendingState>,
    id: u32,
    armed: bool,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.state.lock().requests.remove(&self.id);
        }
    }
}

const WRITER_QUEUE_CAPACITY: usize = 64;

pub struct RawSftpSession {
    writer_tx: mpsc::Sender<Vec<u8>>,
    pending: Arc<Mutex<PendingState>>,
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

    fn with_queue_capacity<S>(stream: S, queue_capacity: usize) -> Self
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let pending = Arc::new(Mutex::new(PendingState {
            init: None,
            requests: HashMap::new(),
            closed: None,
        }));
        let reader_pending = Arc::clone(&pending);
        let task = tokio::spawn(async move {
            loop {
                let mut len_buf = [0u8; 4];
                if let Err(e) = reader.read_exact(&mut len_buf).await {
                    fail_all(&reader_pending, format!("read length: {e}"));
                    return;
                }
                let packet_len = u32::from_be_bytes(len_buf) as usize;
                if packet_len == 0 || packet_len > MAX_INCOMING_PACKET {
                    fail_all(
                        &reader_pending,
                        format!("invalid SFTP packet length {packet_len}"),
                    );
                    return;
                }
                let mut payload = vec![0u8; packet_len];
                if let Err(e) = reader.read_exact(&mut payload).await {
                    fail_all(&reader_pending, format!("read body: {e}"));
                    return;
                }
                let kind = payload[0];
                let body = payload.split_off(1);
                if kind == SSH_FXP_VERSION {
                    if let Some(tx) = reader_pending.lock().init.take() {
                        let _ = tx.send(Ok((kind, body)));
                    }
                    continue;
                }
                if body.len() < 4 {
                    fail_all(&reader_pending, "truncated SFTP packet header".to_string());
                    return;
                }
                let id = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
                let tx = reader_pending.lock().requests.remove(&id);
                if let Some(tx) = tx {
                    let _ = tx.send(Ok((kind, body)));
                }
            }
        });
        let (writer_tx, mut writer_rx) = mpsc::channel::<Vec<u8>>(queue_capacity.max(1));
        let writer_pending = Arc::clone(&pending);
        let writer_handle = tokio::spawn(async move {
            while let Some(frame) = writer_rx.recv().await {
                if let Err(e) = writer.write_all(&frame).await {
                    fail_all(&writer_pending, format!("write frame: {e}"));
                    return;
                }
                while let Ok(next_frame) = writer_rx.try_recv() {
                    if let Err(e) = writer.write_all(&next_frame).await {
                        fail_all(&writer_pending, format!("write frame: {e}"));
                        return;
                    }
                }
                if let Err(e) = writer.flush().await {
                    fail_all(&writer_pending, format!("flush frame: {e}"));
                    return;
                }
            }
        });
        Self {
            writer_tx,
            pending,
            next_id: AtomicU32::new(1),
            timeout_secs: AtomicU64::new(30),
            limits: Mutex::new(Limits::default()),
            reader_task: task.abort_handle(),
            writer_task: writer_handle.abort_handle(),
        }
    }

    pub fn set_timeout(&self, secs: u64) {
        self.timeout_secs.store(secs, Ordering::Relaxed);
    }

    pub fn set_limits(&self, limits: Limits) {
        *self.limits.lock() = limits;
    }

    async fn write_frame(&self, packet: Vec<u8>) -> Result<(), SftpError> {
        let secs = self.timeout_secs.load(Ordering::Relaxed);
        let sent = if secs > 0 {
            tokio::time::timeout(Duration::from_secs(secs), self.writer_tx.send(packet))
                .await
                .map_err(|_| SftpError::Timeout)?
        } else {
            self.writer_tx.send(packet).await
        };
        sent.map_err(|_| {
            let reason = self
                .pending
                .lock()
                .closed
                .clone()
                .unwrap_or_else(|| "session closed".to_string());
            SftpError::Io(reason)
        })
    }

    async fn await_reply(
        &self,
        rx: oneshot::Receiver<PacketResult>,
        secs: u64,
    ) -> Result<(u8, Vec<u8>), SftpError> {
        let received = if secs > 0 {
            tokio::time::timeout(Duration::from_secs(secs), rx)
                .await
                .map_err(|_| SftpError::Timeout)?
        } else {
            rx.await
        };
        received.map_err(|_| SftpError::UnexpectedBehavior("session closed".into()))?
    }

    async fn request(&self, id: u32, packet: Vec<u8>) -> Result<(u8, Vec<u8>), SftpError> {
        if let Some(max) = self.limits.lock().packet_len {
            if packet.len() as u64 > max {
                return Err(SftpError::Limited(format!(
                    "packet length {} exceeds server limit {}",
                    packet.len(),
                    max
                )));
            }
        }
        let (tx, rx) = oneshot::channel();
        {
            let mut st = self.pending.lock();
            if let Some(err) = &st.closed {
                return Err(SftpError::Io(err.clone()));
            }
            st.requests.insert(id, tx);
        }
        let mut guard = PendingGuard {
            state: &self.pending,
            id,
            armed: true,
        };
        // queued reads and writes wait for those ahead, so their callers limit the gap between replies
        let secs = match packet.get(4) {
            Some(&(SSH_FXP_READ | SSH_FXP_WRITE)) => 0,
            _ => self.timeout_secs.load(Ordering::Relaxed),
        };
        self.write_frame(packet).await?;
        let reply = self.await_reply(rx, secs).await?;
        guard.armed = false;
        Ok(reply)
    }

    pub async fn init(&self) -> Result<Version, SftpError> {
        let (tx, rx) = oneshot::channel();
        {
            let mut st = self.pending.lock();
            if let Some(err) = &st.closed {
                return Err(SftpError::Io(err.clone()));
            }
            st.init = Some(tx);
        }
        let mut frame = Vec::with_capacity(9);
        frame.extend_from_slice(&5u32.to_be_bytes());
        frame.push(SSH_FXP_INIT);
        frame.extend_from_slice(&3u32.to_be_bytes());
        self.write_frame(frame).await?;
        let secs = self.timeout_secs.load(Ordering::Relaxed);
        let (kind, body) = self.await_reply(rx, secs).await?;
        if kind != SSH_FXP_VERSION {
            return Err(SftpError::UnexpectedPacket);
        }
        let mut cur = Cursor::new(&body);
        let _version = cur.read_u32()?;
        let mut extensions = HashMap::new();
        while !cur.is_empty() {
            let k = cur.read_string()?;
            let v = cur.read_string()?;
            extensions.insert(k, v);
        }
        Ok(Version { extensions })
    }

    pub async fn limits(&self) -> Result<LimitsExtension, SftpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut buf = PacketBuilder::new(SSH_FXP_EXTENDED, id);
        buf.put_str(LIMITS_EXT);
        let (kind, body) = self.request(id, buf.finish()).await?;
        match kind {
            SSH_FXP_EXTENDED_REPLY => {
                let mut cur = Cursor::new(&body);
                let _id = cur.read_u32()?;
                let max_packet_len = cur.read_u64()?;
                let max_read_len = cur.read_u64()?;
                let max_write_len = cur.read_u64()?;
                let _max_open_handles = cur.read_u64()?;
                Ok(LimitsExtension {
                    max_packet_len,
                    max_read_len,
                    max_write_len,
                })
            }
            SSH_FXP_STATUS => Err(parse_status(&body)),
            _ => Err(SftpError::UnexpectedPacket),
        }
    }

    pub async fn stat(&self, path: &str) -> Result<AttrsReply, SftpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut buf = PacketBuilder::new(SSH_FXP_STAT, id);
        buf.put_str(path);
        let (kind, body) = self.request(id, buf.finish()).await?;
        match kind {
            SSH_FXP_ATTRS => {
                let mut cur = Cursor::new(&body);
                let _id = cur.read_u32()?;
                Ok(AttrsReply {
                    attrs: parse_attrs(&mut cur)?,
                })
            }
            SSH_FXP_STATUS => Err(parse_status(&body)),
            _ => Err(SftpError::UnexpectedPacket),
        }
    }

    pub async fn open(&self, path: &str, flags: OpenFlags) -> Result<HandleReply, SftpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut buf = PacketBuilder::new(SSH_FXP_OPEN, id);
        buf.put_str(path);
        buf.put_u32(flags.0);
        buf.put_u32(0);
        let (kind, body) = self.request(id, buf.finish()).await?;
        match kind {
            SSH_FXP_HANDLE => {
                let mut cur = Cursor::new(&body);
                let _id = cur.read_u32()?;
                Ok(HandleReply {
                    handle: cur.read_bytes()?.to_vec(),
                })
            }
            SSH_FXP_STATUS => Err(parse_status(&body)),
            _ => Err(SftpError::UnexpectedPacket),
        }
    }

    pub async fn close(&self, handle: &[u8]) -> Result<(), SftpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut buf = PacketBuilder::new(SSH_FXP_CLOSE, id);
        buf.put_bytes(handle);
        let (kind, body) = self.request(id, buf.finish()).await?;
        expect_ok_status(kind, &body)
    }

    pub async fn read(&self, handle: &[u8], offset: u64, len: u32) -> Result<DataReply, SftpError> {
        if let Some(max) = self.limits.lock().read_len {
            if u64::from(len) > max {
                return Err(SftpError::Limited(format!(
                    "read length {len} exceeds server limit {max}"
                )));
            }
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut buf = PacketBuilder::new(SSH_FXP_READ, id);
        buf.put_bytes(handle);
        buf.put_u64(offset);
        buf.put_u32(len);
        let (kind, body) = self.request(id, buf.finish()).await?;
        match kind {
            SSH_FXP_DATA => {
                let mut cur = Cursor::new(&body);
                let _id = cur.read_u32()?;
                Ok(DataReply {
                    data: cur.read_bytes()?.to_vec(),
                })
            }
            SSH_FXP_STATUS => Err(parse_status(&body)),
            _ => Err(SftpError::UnexpectedPacket),
        }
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
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut buf = PacketBuilder::new(SSH_FXP_MKDIR, id);
        buf.put_str(path);
        buf.put_u32(0);
        let (kind, body) = self.request(id, buf.finish()).await?;
        expect_ok_status(kind, &body)
    }

    pub async fn remove(&self, path: &str) -> Result<(), SftpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut buf = PacketBuilder::new(SSH_FXP_REMOVE, id);
        buf.put_str(path);
        let (kind, body) = self.request(id, buf.finish()).await?;
        expect_ok_status(kind, &body)
    }

    pub async fn rename(&self, old: &str, new: &str) -> Result<(), SftpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut buf = PacketBuilder::new(SSH_FXP_RENAME, id);
        buf.put_str(old);
        buf.put_str(new);
        let (kind, body) = self.request(id, buf.finish()).await?;
        expect_ok_status(kind, &body)
    }
}

pub fn encode_write_packet(id: u32, handle: &[u8], offset: u64, data: &[u8]) -> Vec<u8> {
    let body_len = 1 + 4 + 4 + handle.len() + 8 + 4 + data.len();
    let mut out = Vec::with_capacity(4 + body_len);
    out.extend_from_slice(&(body_len as u32).to_be_bytes());
    out.push(SSH_FXP_WRITE);
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&(handle.len() as u32).to_be_bytes());
    out.extend_from_slice(handle);
    out.extend_from_slice(&offset.to_be_bytes());
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    out
}

fn fail_all(pending: &Mutex<PendingState>, msg: String) {
    let mut st = pending.lock();
    st.closed = Some(msg.clone());
    if let Some(tx) = st.init.take() {
        let _ = tx.send(Err(SftpError::Io(msg.clone())));
    }
    for (_, tx) in st.requests.drain() {
        let _ = tx.send(Err(SftpError::Io(msg.clone())));
    }
}

fn expect_ok_status(kind: u8, body: &[u8]) -> Result<(), SftpError> {
    if kind != SSH_FXP_STATUS {
        return Err(SftpError::UnexpectedPacket);
    }
    match parse_status(body) {
        SftpError::Status(s) if s.status_code == StatusCode::Ok => Ok(()),
        err => Err(err),
    }
}

fn parse_status(body: &[u8]) -> SftpError {
    let mut cur = Cursor::new(body);
    let Ok(_id) = cur.read_u32() else {
        return SftpError::UnexpectedPacket;
    };
    let Ok(code) = cur.read_u32() else {
        return SftpError::UnexpectedPacket;
    };
    let error_message = cur.read_string().unwrap_or_default();
    let _language_tag = cur.read_string().unwrap_or_default();
    SftpError::Status(Status {
        status_code: StatusCode::from_u32(code),
        error_message,
    })
}

fn parse_attrs(cur: &mut Cursor<'_>) -> Result<FileAttributes, SftpError> {
    let flags = cur.read_u32()?;
    let size = if flags & ATTR_SIZE != 0 {
        Some(cur.read_u64()?)
    } else {
        None
    };
    if flags & ATTR_UIDGID != 0 {
        let _ = cur.read_u32()?;
        let _ = cur.read_u32()?;
    }
    if flags & ATTR_PERMISSIONS != 0 {
        let _ = cur.read_u32()?;
    }
    let mtime = if flags & ATTR_ACMODTIME != 0 {
        let _atime = cur.read_u32()?;
        Some(cur.read_u32()?)
    } else {
        None
    };
    if flags & ATTR_EXTENDED != 0 {
        let count = cur.read_u32()?;
        for _ in 0..count {
            let _ = cur.read_bytes()?;
            let _ = cur.read_bytes()?;
        }
    }
    Ok(FileAttributes { size, mtime })
}

struct PacketBuilder {
    buf: Vec<u8>,
}

impl PacketBuilder {
    fn new(kind: u8, id: u32) -> Self {
        let mut buf = Vec::with_capacity(64);
        buf.extend_from_slice(&[0u8; 4]);
        buf.push(kind);
        buf.extend_from_slice(&id.to_be_bytes());
        Self { buf }
    }

    fn put_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    fn put_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    fn put_bytes(&mut self, b: &[u8]) {
        self.put_u32(b.len() as u32);
        self.buf.extend_from_slice(b);
    }

    fn put_str(&mut self, s: &str) {
        self.put_bytes(s.as_bytes());
    }

    fn finish(mut self) -> Vec<u8> {
        let len = (self.buf.len() - 4) as u32;
        self.buf[..4].copy_from_slice(&len.to_be_bytes());
        self.buf
    }
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn is_empty(&self) -> bool {
        self.pos >= self.data.len()
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], SftpError> {
        let end = self.pos.checked_add(n).ok_or(SftpError::UnexpectedPacket)?;
        if end > self.data.len() {
            return Err(SftpError::UnexpectedPacket);
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u32(&mut self) -> Result<u32, SftpError> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, SftpError> {
        let b = self.take(8)?;
        Ok(u64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_bytes(&mut self) -> Result<&'a [u8], SftpError> {
        let len = self.read_u32()? as usize;
        self.take(len)
    }

    fn read_string(&mut self) -> Result<String, SftpError> {
        let bytes = self.read_bytes()?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status_ok_frame(id: u32) -> Vec<u8> {
        let mut buf = PacketBuilder::new(SSH_FXP_STATUS, id);
        buf.put_u32(0);
        buf.put_str("");
        buf.put_str("");
        buf.finish()
    }

    async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> (u8, u32, Vec<u8>) {
        let mut len_buf = [0u8; 4];
        reader.read_exact(&mut len_buf).await.unwrap();
        let len = u32::from_be_bytes(len_buf) as usize;
        let mut body = vec![0u8; len];
        reader.read_exact(&mut body).await.unwrap();
        let kind = body[0];
        let id = u32::from_be_bytes([body[1], body[2], body[3], body[4]]);
        (kind, id, body)
    }

    #[tokio::test(start_paused = true)]
    async fn write_frame_times_out_when_writer_queue_stalls() {
        let (client, _server) = tokio::io::duplex(4);
        let session = RawSftpSession::with_queue_capacity(client, 1);
        session.set_timeout(2);

        let big = vec![0x42u8; 32];
        session.write_frame(big.clone()).await.unwrap();
        tokio::task::yield_now().await;
        session.write_frame(big.clone()).await.unwrap();

        let err = session.write_frame(big).await.unwrap_err();
        assert!(matches!(err, SftpError::Timeout), "{err:?}");
    }

    #[tokio::test]
    async fn cancelling_request_never_splits_frames_on_the_wire() {
        let (client, mut server) = tokio::io::duplex(8);
        let session = Arc::new(RawSftpSession::with_queue_capacity(client, 1));
        session.set_timeout(5);

        let s1 = Arc::clone(&session);
        let first = tokio::spawn(async move { s1.close(b"handle-one-padding").await });
        tokio::task::yield_now().await;

        let cancelled = tokio::time::timeout(
            Duration::from_millis(10),
            session.close(b"handle-two-padding"),
        )
        .await;
        assert!(cancelled.is_err());

        let s3 = Arc::clone(&session);
        let third = tokio::spawn(async move { s3.close(b"handle-three").await });

        let mut seen = Vec::new();
        while seen.len() < 2 {
            let (kind, id, body) = read_frame(&mut server).await;
            assert_eq!(kind, SSH_FXP_CLOSE);
            seen.push((id, body));
            server.write_all(&status_ok_frame(id)).await.unwrap();
        }
        if let Ok(Ok((kind, id, body))) = tokio::time::timeout(Duration::from_millis(50), async {
            Ok::<_, ()>(read_frame(&mut server).await)
        })
        .await
        {
            assert_eq!(kind, SSH_FXP_CLOSE);
            seen.push((id, body));
            server.write_all(&status_ok_frame(id)).await.unwrap();
        }

        first.await.unwrap().unwrap();
        third.await.unwrap().unwrap();
        assert!(seen.iter().all(|(_, b)| b.len() >= 9));
    }

    #[tokio::test(start_paused = true)]
    async fn queued_reads_and_writes_outlive_the_request_timeout() {
        let (client, mut server) = tokio::io::duplex(4096);
        let session = RawSftpSession::new(client);
        session.set_timeout(60);

        let responder = tokio::spawn(async move {
            let mut queued = Vec::new();
            for _ in 0..4 {
                let (kind, id, _) = read_frame(&mut server).await;
                queued.push((kind, id));
            }
            for (kind, id) in queued {
                tokio::time::sleep(Duration::from_secs(40)).await;
                let reply = if kind == SSH_FXP_READ {
                    let mut buf = PacketBuilder::new(SSH_FXP_DATA, id);
                    buf.put_bytes(b"data");
                    buf.finish()
                } else {
                    status_ok_frame(id)
                };
                server.write_all(&reply).await.unwrap();
            }
            server
        });

        let (first, second, third, fourth) = tokio::join!(
            session.read(b"h", 0, 4),
            session.read(b"h", 4, 4),
            session.write(b"h", 0, b"data"),
            session.write(b"h", 4, b"data"),
        );
        assert_eq!(first.map(|r| r.data).unwrap(), b"data");
        assert_eq!(second.map(|r| r.data).unwrap(), b"data");
        third.unwrap();
        fourth.unwrap();

        let _silent = responder.await.unwrap();
        let err = session.close(b"h").await.unwrap_err();
        assert!(matches!(err, SftpError::Timeout), "{err:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn zero_timeout_disables_default_reply_deadline() {
        let (client, mut server) = tokio::io::duplex(256);
        let session = Arc::new(RawSftpSession::new(client));
        session.set_timeout(0);

        let responder = tokio::spawn(async move {
            let (kind, id, _) = read_frame(&mut server).await;
            assert_eq!(kind, SSH_FXP_CLOSE);
            tokio::time::sleep(Duration::from_secs(60)).await;
            server.write_all(&status_ok_frame(id)).await.unwrap();
        });

        session.close(b"h").await.unwrap();
        responder.await.unwrap();
    }
}
