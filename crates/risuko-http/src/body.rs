use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt};
use http_body::Frame;
use http_body_util::{combinators::BoxBody, BodyExt, Full, StreamBody};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;
use tokio_util::sync::CancellationToken;

use crate::error::{Error, Result};

const FILE_CHUNK: usize = 256 * 1024;

pub(crate) type RespBody = BoxBody<Bytes, Error>;

#[derive(Clone)]
pub enum ReqBody {
    Empty,
    Bytes(Bytes),
    File(FileBody),
}

impl ReqBody {
    pub(crate) fn into_hyper_body(self) -> BoxBody<Bytes, Error> {
        match self {
            ReqBody::Empty => Full::default().map_err(|never| match never {}).boxed(),
            ReqBody::Bytes(bytes) => Full::new(bytes).map_err(|never| match never {}).boxed(),
            ReqBody::File(file) => file.into_hyper_body(),
        }
    }
}

// A range of a file that is opened each time the request is sent, so a redirect can replay it
#[derive(Clone)]
pub struct FileBody {
    path: PathBuf,
    offset: u64,
    length: Option<u64>,
    on_progress: Arc<dyn Fn(u64) + Send + Sync>,
    cancel: Option<CancellationToken>,
}

pub fn file_stream_body_with_progress(
    path: PathBuf,
    on_progress: impl Fn(u64) + Send + Sync + 'static,
    cancel: Option<CancellationToken>,
) -> ReqBody {
    FileBody::request_body(path, 0, None, Arc::new(on_progress), cancel)
}

pub fn file_stream_body_range_with_progress(
    path: PathBuf,
    offset: u64,
    len: u64,
    on_progress: impl Fn(u64) + Send + Sync + 'static,
    cancel: Option<CancellationToken>,
) -> ReqBody {
    FileBody::request_body(path, offset, Some(len), Arc::new(on_progress), cancel)
}

impl FileBody {
    fn request_body(
        path: PathBuf,
        offset: u64,
        wanted: Option<u64>,
        on_progress: Arc<dyn Fn(u64) + Send + Sync>,
        cancel: Option<CancellationToken>,
    ) -> ReqBody {
        let length = match std::fs::metadata(&path) {
            Ok(meta) => {
                let available = meta.len().saturating_sub(offset);
                Some(wanted.map_or(available, |wanted| wanted.min(available)))
            }
            Err(_) => wanted,
        };
        ReqBody::File(Self {
            path,
            offset,
            length,
            on_progress,
            cancel,
        })
    }

    pub(crate) fn content_length(&self) -> Option<u64> {
        self.length
    }

    fn into_hyper_body(self) -> BoxBody<Bytes, Error> {
        let Self {
            path,
            offset,
            length,
            on_progress,
            cancel,
        } = self;
        let mut sent = 0;
        let frames = futures_util::stream::once(open(path, offset, length))
            .try_flatten()
            .map(move |chunk| {
                if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
                    return Err(Error::Body("cancelled".into()));
                }
                let chunk = chunk?;
                sent += chunk.len() as u64;
                on_progress(sent);
                Ok(Frame::data(chunk))
            });
        BodyExt::boxed(StreamBody::new(Box::pin(frames)))
    }
}

async fn open(
    path: PathBuf,
    offset: u64,
    length: Option<u64>,
) -> Result<impl futures_util::Stream<Item = Result<Bytes>>> {
    let failed = |what: &str, path: &Path, e: std::io::Error| {
        Error::Body(format!("{what} {}: {e}", path.display()))
    };
    let mut file = tokio::fs::File::open(&path)
        .await
        .map_err(|e| failed("open", &path, e))?;
    let size = file
        .metadata()
        .await
        .map_err(|e| failed("stat", &path, e))?
        .len();
    let available = size.saturating_sub(offset);
    if let Some(length) = length.filter(|length| *length > available) {
        return Err(Error::Body(format!(
            "requested range {length} bytes from offset {offset} but only {available} available in {}",
            path.display()
        )));
    }
    file.seek(std::io::SeekFrom::Start(offset))
        .await
        .map_err(|e| failed("seek", &path, e))?;
    let reader = file.take(length.unwrap_or(u64::MAX));
    Ok(ReaderStream::with_capacity(reader, FILE_CHUNK).map_err(move |e| failed("read", &path, e)))
}
