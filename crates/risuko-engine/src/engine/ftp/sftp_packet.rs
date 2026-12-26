use std::fmt;
use std::ops::BitOr;

pub(super) const SSH_FXP_INIT: u8 = 1;
pub(super) const SSH_FXP_VERSION: u8 = 2;
pub(super) const SSH_FXP_OPEN: u8 = 3;
pub(super) const SSH_FXP_CLOSE: u8 = 4;
pub(super) const SSH_FXP_READ: u8 = 5;
pub(super) const SSH_FXP_WRITE: u8 = 6;
pub(super) const SSH_FXP_REMOVE: u8 = 13;
pub(super) const SSH_FXP_MKDIR: u8 = 14;
pub(super) const SSH_FXP_STAT: u8 = 17;
pub(super) const SSH_FXP_RENAME: u8 = 18;
pub(super) const SSH_FXP_STATUS: u8 = 101;
pub(super) const SSH_FXP_HANDLE: u8 = 102;
pub(super) const SSH_FXP_DATA: u8 = 103;
pub(super) const SSH_FXP_ATTRS: u8 = 105;
pub(super) const SSH_FXP_EXTENDED: u8 = 200;
pub(super) const SSH_FXP_EXTENDED_REPLY: u8 = 201;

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

impl OpenFlags {
    pub(super) fn bits(self) -> u32 {
        self.0
    }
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

#[derive(Clone, Debug, Default)]
pub struct FileAttributes {
    pub size: Option<u64>,
    pub mtime: Option<u32>,
}

pub fn encode_write_packet(id: u32, handle: &[u8], offset: u64, data: &[u8]) -> Vec<u8> {
    let length = 4 + 1 + 4 + 4 + handle.len() + 8 + 4 + data.len();
    let mut packet = PacketBuilder::with_capacity(length, SSH_FXP_WRITE, id);
    packet.put_bytes(handle);
    packet.put_u64(offset);
    packet.put_bytes(data);
    packet.finish()
}

pub(super) fn expect_ok_status(kind: u8, body: &[u8]) -> Result<(), SftpError> {
    if kind != SSH_FXP_STATUS {
        return Err(SftpError::UnexpectedPacket);
    }
    match parse_status(body) {
        SftpError::Status(status) if status.status_code == StatusCode::Ok => Ok(()),
        error => Err(error),
    }
}

pub(super) fn parse_status(body: &[u8]) -> SftpError {
    let mut cur = Cursor::new(body);
    let (Ok(_id), Ok(code)) = (cur.read_u32(), cur.read_u32()) else {
        return SftpError::UnexpectedPacket;
    };
    SftpError::Status(Status {
        status_code: StatusCode::from_u32(code),
        error_message: cur.read_string().unwrap_or_default(),
    })
}

pub(super) fn parse_attrs(cur: &mut Cursor<'_>) -> Result<FileAttributes, SftpError> {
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

pub(super) struct PacketBuilder {
    buf: Vec<u8>,
}

impl PacketBuilder {
    pub fn new(kind: u8, id: u32) -> Self {
        Self::with_capacity(64, kind, id)
    }

    fn with_capacity(capacity: usize, kind: u8, id: u32) -> Self {
        let mut buf = Vec::with_capacity(capacity);
        buf.extend_from_slice(&[0u8; 4]);
        buf.push(kind);
        buf.extend_from_slice(&id.to_be_bytes());
        Self { buf }
    }

    pub fn put_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    pub fn put_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    pub fn put_bytes(&mut self, b: &[u8]) {
        self.put_u32(b.len() as u32);
        self.buf.extend_from_slice(b);
    }

    pub fn put_str(&mut self, s: &str) {
        self.put_bytes(s.as_bytes());
    }

    pub fn finish(mut self) -> Vec<u8> {
        let len = (self.buf.len() - 4) as u32;
        self.buf[..4].copy_from_slice(&len.to_be_bytes());
        self.buf
    }
}

pub(super) struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn is_empty(&self) -> bool {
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

    pub fn read_u32(&mut self) -> Result<u32, SftpError> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn read_u64(&mut self) -> Result<u64, SftpError> {
        let b = self.take(8)?;
        Ok(u64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    pub fn read_bytes(&mut self) -> Result<&'a [u8], SftpError> {
        let len = self.read_u32()? as usize;
        self.take(len)
    }

    pub fn read_string(&mut self) -> Result<String, SftpError> {
        let bytes = self.read_bytes()?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }
}
