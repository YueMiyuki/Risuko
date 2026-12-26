use std::sync::Arc;
use std::time::Duration;

use russh::keys::PrivateKey;

use super::read_ahead::{Fetch, ReadAhead};
use super::server::Server;
use super::sftp_wire::{OpenFlags, RawSftpSession, SftpError, StatusCode};
use super::transfer::{Error, Remote, Source};
use super::FtpUri;
use crate::engine::ssh_auth::{self, ConnectError, LoginError, Session};
use crate::engine::util::http_proxy_from_options;

const DEFAULT_READ_LEN: usize = 64 * 1024;
const MAX_READ_LEN: usize = 256 * 1024;

pub(super) struct SftpSource {
    // the SSH connection lives as long as this does
    _session: Session,
    sftp: Arc<RawSftpSession>,
    path: String,
    timeout: Option<Duration>,
    read_len: usize,
    open: Option<(Arc<[u8]>, ReadAhead)>,
}

// A status is the server's answer, anything else is the connection
fn classify(context: &str, error: &SftpError) -> Error {
    let message = format!("{context}: {error}");
    match error {
        SftpError::Status(_) => Error::Fatal(message),
        _ => Error::Transient(message),
    }
}

impl From<ConnectError> for Error {
    fn from(error: ConnectError) -> Self {
        match error {
            ConnectError::Refused(message) => Self::Fatal(message),
            ConnectError::Lost(message) => Self::Transient(message),
        }
    }
}

// A key that cannot be used is only passed over when there is a password to try
async fn key_for(server: &Server<'_>) -> Result<(Option<PrivateKey>, Option<String>), Error> {
    let Some(source) = server.private_key.as_deref().filter(|key| !key.is_empty()) else {
        return Ok((None, None));
    };
    match ssh_auth::load_private_key(source, server.key_passphrase.as_deref()).await {
        Ok(key) => Ok((Some(key), None)),
        Err(e) if server.password.is_none() => Err(Error::Fatal(e)),
        Err(e) => {
            tracing::warn!("{e}");
            Ok((None, Some(e)))
        }
    }
}

impl Source for SftpSource {
    const NAME: &'static str = "SFTP";

    async fn connect(server: &Server<'_>) -> Result<Self, Error> {
        let proxy = http_proxy_from_options(server.options).map_err(Error::Fatal)?;
        let FtpUri { host, port, .. } = server.uri;
        let mut session = ssh_auth::connect(host, *port, proxy.as_ref(), server.timeout).await?;
        let (key, key_error) = key_for(server).await?;
        let password = server.password.as_deref();
        let channel =
            ssh_auth::open_sftp_channel(&mut session, &server.user, key, password, server.timeout)
                .await
                .map_err(|e| match (e, key_error) {
                    (e @ LoginError::TimedOut, _) => Error::Transient(e.to_string()),
                    (e, Some(key_error)) => Error::Fatal(format!("{e} ({key_error})")),
                    (e, None) => Error::Fatal(e.to_string()),
                })?;

        let secs = server.timeout.map_or(0, |limit| limit.as_secs().max(1));
        let sftp = RawSftpSession::start(channel.into_stream(), secs)
            .await
            .map_err(|e| classify("SFTP session init failed", &e))?;
        let most = sftp.limits.read_len.map(|len| len.min(MAX_READ_LEN as u64));
        let read_len = most.map_or(DEFAULT_READ_LEN, |len| len as usize);
        Ok(Self {
            _session: session,
            sftp: Arc::new(sftp),
            path: server.uri.path.clone(),
            timeout: server.timeout,
            read_len,
            open: None,
        })
    }

    async fn stat(&mut self) -> Result<Remote, Error> {
        match self.sftp.stat(&self.path).await {
            Ok(file) => Ok(Remote {
                size: file.size.filter(|size| *size > 0),
                mtime: file.mtime.map(i64::from),
            }),
            Err(e @ SftpError::Status(_)) => {
                tracing::warn!("SFTP stat failed (continuing without size): {e}");
                Ok(Remote {
                    size: None,
                    mtime: None,
                })
            }
            // carrying on would take a partial file for a stale one and start over
            Err(e) => Err(classify("SFTP read error", &e)),
        }
    }

    async fn open(&mut self, offset: u64, size: Option<u64>) -> Result<u64, Error> {
        // without a size nothing says that the offset is inside the file
        let start = size.map_or(0, |_| offset);
        let opened = self.sftp.open(&self.path, OpenFlags::READ).await;
        let handle = opened.map_err(|e| classify("SFTP open failed", &e))?;
        let (sftp, file) = (self.sftp.clone(), handle.clone());
        let fetch: Fetch = Box::new(move |offset, len| {
            let (sftp, file) = (sftp.clone(), file.clone());
            Box::pin(async move {
                match sftp.read(&file, offset, len as u32).await {
                    Ok(data) => Ok(data),
                    Err(SftpError::Status(status)) if status.status_code == StatusCode::Eof => {
                        Ok(Default::default())
                    }
                    Err(e) => Err(e.to_string()),
                }
            })
        });
        let reads = ReadAhead::new(fetch, start, size, self.read_len, self.timeout);
        self.open = Some((handle, reads));
        Ok(start)
    }

    async fn read(&mut self) -> Result<&[u8], Error> {
        match self.open.as_mut() {
            Some((_, reads)) => reads.next().await,
            None => Ok(&[]),
        }
    }

    async fn close(&mut self) -> Result<(), String> {
        let Some((handle, _)) = self.open.take() else {
            return Ok(());
        };
        self.sftp.close(&handle).await.map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests;
