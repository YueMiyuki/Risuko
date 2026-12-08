mod body;
mod client;
mod connector;
mod cookies;
mod decompress;
mod doh;
mod error;
mod into_url;
mod proxy;
pub mod redirect;
mod request;
mod resolver;
mod response;

pub use body::ReqBody;
pub use client::{tls_roots, Client, ClientBuilder};
pub use connector::{
    datagram_source_matches, BoxedIo, ProxyAssociation, ProxyConnector, ProxyDatagram,
    ProxyDatagramSource,
};
pub use cookies::Jar;
pub use doh::{DohConfig, DohResolver};
pub use error::Error;
pub use into_url::IntoUrl;
pub use proxy::{NoProxy, Proxy};
pub use redirect::Policy;
pub use request::RequestBuilder;
pub use resolver::{set_global_resolver, Addrs, Resolve, Resolving};
pub use response::Response;

pub use http::header;
pub use http::{HeaderValue, Method, StatusCode};
pub use url::Url;

pub fn file_stream_body_with_progress<F>(
    path: std::path::PathBuf,
    on_progress: F,
    cancel: Option<tokio_util::sync::CancellationToken>,
) -> ReqBody
where
    F: Fn(u64) + Send + Sync + 'static,
{
    file_stream_body_range_inner(
        path,
        0,
        None,
        Some(std::sync::Arc::new(on_progress)),
        cancel,
    )
}

pub fn file_stream_body_range_with_progress<F>(
    path: std::path::PathBuf,
    offset: u64,
    len: u64,
    on_progress: F,
    cancel: Option<tokio_util::sync::CancellationToken>,
) -> ReqBody
where
    F: Fn(u64) + Send + Sync + 'static,
{
    file_stream_body_range_inner(
        path,
        offset,
        Some(len),
        Some(std::sync::Arc::new(on_progress)),
        cancel,
    )
}

fn file_stream_body_range_inner(
    path: std::path::PathBuf,
    offset: u64,
    content_length: Option<u64>,
    on_progress: Option<std::sync::Arc<dyn Fn(u64) + Send + Sync + 'static>>,
    cancel: Option<tokio_util::sync::CancellationToken>,
) -> ReqBody {
    use futures_util::stream::TryStreamExt;
    use http_body::Frame;
    use http_body_util::{combinators::BoxBody, StreamBody};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    let verified_length = match std::fs::metadata(&path) {
        Ok(meta) => {
            let remaining = meta.len().saturating_sub(offset);
            Some(match content_length {
                Some(n) => n.min(remaining),
                None => remaining,
            })
        }
        Err(_) => content_length,
    };
    let take = verified_length;

    enum FileStreamState {
        Init {
            path: std::path::PathBuf,
            offset: u64,
            take: Option<u64>,
            on_progress: Option<Arc<dyn Fn(u64) + Send + Sync + 'static>>,
            cancel: Option<tokio_util::sync::CancellationToken>,
            counter: Arc<AtomicU64>,
        },
        Reading {
            reader:
                tokio_util::io::ReaderStream<Box<dyn tokio::io::AsyncRead + Send + Sync + Unpin>>,
            on_progress: Option<Arc<dyn Fn(u64) + Send + Sync + 'static>>,
            cancel: Option<tokio_util::sync::CancellationToken>,
            counter: Arc<AtomicU64>,
        },
    }

    ReqBody::from_stream(
        move || {
            let state = FileStreamState::Init {
                path: path.clone(),
                offset,
                take,
                on_progress: on_progress.clone(),
                cancel: cancel.clone(),
                counter: Arc::new(AtomicU64::new(0)),
            };
            let stream = futures_util::stream::try_unfold(state, |mut state| async move {
                use futures_util::StreamExt;
                use tokio::io::{AsyncReadExt, AsyncSeekExt};
                loop {
                    match state {
                        FileStreamState::Init {
                            path,
                            offset,
                            take,
                            on_progress,
                            cancel,
                            counter,
                        } => {
                            let mut file = tokio::fs::File::open(&path).await.map_err(|e| {
                                Error::Body(format!("open {}: {e}", path.display()))
                            })?;
                            let file_size = file
                                .metadata()
                                .await
                                .map_err(|e| Error::Body(format!("stat {}: {e}", path.display())))?
                                .len();
                            let remaining = file_size.saturating_sub(offset);
                            let effective_take = match take {
                                Some(n) if n > remaining => {
                                    return Err(Error::Body(format!(
                                        "requested range {n} bytes from offset {offset} but only {remaining} available in {}",
                                        path.display()
                                    )));
                                }
                                Some(n) => Some(n.min(remaining)),
                                None => None,
                            };
                            if offset > 0 {
                                file.seek(std::io::SeekFrom::Start(offset))
                                    .await
                                    .map_err(|e| {
                                        Error::Body(format!(
                                            "seek {} to {offset}: {e}",
                                            path.display()
                                        ))
                                    })?;
                            }
                            let reader: Box<dyn tokio::io::AsyncRead + Send + Sync + Unpin> =
                                match effective_take {
                                    Some(n) => Box::new(file.take(n)),
                                    None => Box::new(file),
                                };
                            state = FileStreamState::Reading {
                                reader: tokio_util::io::ReaderStream::with_capacity(
                                    reader,
                                    256 * 1024,
                                ),
                                on_progress,
                                cancel,
                                counter,
                            };
                        }
                        FileStreamState::Reading {
                            mut reader,
                            on_progress,
                            cancel,
                            counter,
                        } => {
                            let Some(chunk) = reader.next().await else {
                                return Ok(None);
                            };
                            if let Some(ref c) = cancel {
                                if c.is_cancelled() {
                                    return Err(Error::Body("cancelled".into()));
                                }
                            }
                            let bytes = chunk.map_err(|e| Error::Body(e.to_string()))?;
                            if let Some(ref cb) = on_progress {
                                let sent = counter.fetch_add(bytes.len() as u64, Ordering::Relaxed)
                                    + bytes.len() as u64;
                                cb(sent);
                            }
                            return Ok(Some((
                                bytes,
                                FileStreamState::Reading {
                                    reader,
                                    on_progress,
                                    cancel,
                                    counter,
                                },
                            )));
                        }
                    }
                }
            });
            let frame_stream = stream.map_ok(Frame::data);
            BoxBody::new(StreamBody::new(frame_stream))
        },
        verified_length,
    )
}
