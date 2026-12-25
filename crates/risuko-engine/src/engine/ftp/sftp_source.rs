use std::sync::Arc;
use std::time::Duration;

use russh::client;
use russh::keys::PrivateKey;

use super::read_ahead::{Fetch, ReadAhead};
use super::server::Server;
use super::sftp_wire::{OpenFlags, RawSftpSession, SftpError, StatusCode, LIMITS_EXT};
use super::transfer::{Error, Remote, Source};
use crate::engine::ssh_auth::{self, LoginError};
use crate::engine::ssh_known_hosts::TofuHandler;
use crate::engine::util::http_proxy_from_options;

const DEFAULT_READ_LEN: usize = 64 * 1024;
const MAX_READ_LEN: usize = 256 * 1024;
const DISCONNECT_TIMEOUT: Duration = Duration::from_millis(200);

type Session = client::Handle<TofuHandler>;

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

fn inactivity_timeout(timeout: Option<Duration>) -> Duration {
    timeout.map_or(Duration::from_secs(120), |limit| {
        limit.max(Duration::from_secs(60))
    })
}

fn connect_error(error: russh::Error) -> Error {
    match error {
        russh::Error::UnknownKey => Error::Fatal(format!("SSH host verification failed: {error}")),
        russh::Error::NoCommonAlgo { .. } => {
            Error::Fatal(format!("SSH handshake rejected: {error}"))
        }
        error => Error::Transient(format!("SSH connect failed: {error}")),
    }
}

async fn handshake(server: &Server<'_>) -> Result<Session, Error> {
    let config = Arc::new(client::Config {
        window_size: 16 * 1024 * 1024,
        maximum_packet_size: 256 * 1024,
        nodelay: true,
        keepalive_interval: Some(Duration::from_secs(30)),
        inactivity_timeout: Some(inactivity_timeout(server.timeout)),
        preferred: ssh_auth::preferred_algorithms(),
        ..Default::default()
    });
    let proxy = http_proxy_from_options(server.options).map_err(Error::Fatal)?;
    let handler = TofuHandler::new(server.address());
    let connect = async {
        match proxy {
            Some(proxy) => {
                let stream = proxy
                    .connect_tcp(&server.uri.host, server.uri.port)
                    .await
                    .map_err(|e| Error::Transient(format!("SFTP proxy connect failed: {e}")))?;
                client::connect_stream(config, stream, handler).await
            }
            None => client::connect(config, server.address(), handler).await,
        }
        .map_err(connect_error)
    };
    let session = match server.timeout {
        Some(limit) => tokio::time::timeout(limit, connect)
            .await
            .map_err(|_| Error::Transient("SSH connect failed: timed out".into()))??,
        None => connect.await?,
    };
    if let Err(e) = ssh_auth::verify_kex_host_signature(&session) {
        let goodbye = session.disconnect(russh::Disconnect::HostKeyNotVerifiable, "", "");
        let _ = tokio::time::timeout(DISCONNECT_TIMEOUT, goodbye).await;
        return Err(Error::Fatal(e));
    }
    Ok(session)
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
        let mut session = handshake(server).await?;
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

        let sftp = RawSftpSession::new(channel.into_stream());
        sftp.set_timeout(server.timeout.map_or(0, |limit| limit.as_secs().max(1)));
        let version = sftp
            .init()
            .await
            .map_err(|e| classify("SFTP session init failed", &e))?;
        let mut read_len = DEFAULT_READ_LEN;
        if version.extensions.get(LIMITS_EXT).is_some_and(|v| v == "1") {
            match sftp.limits().await {
                Ok(limits) => {
                    if limits.max_read_len > 0 {
                        let most = usize::try_from(limits.max_read_len).unwrap_or(MAX_READ_LEN);
                        read_len = most.min(MAX_READ_LEN);
                    }
                    sftp.set_limits(limits.into());
                }
                Err(e) => tracing::warn!("SFTP limits extension failed: {e}"),
            }
        }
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
            Ok(reply) => Ok(Remote {
                size: reply.attrs.size.filter(|size| *size > 0),
                mtime: reply.attrs.mtime.map(i64::from),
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
        let handle: Arc<[u8]> = self
            .sftp
            .open(&self.path, OpenFlags::READ)
            .await
            .map_err(|e| classify("SFTP open failed", &e))?
            .handle
            .into();
        let (sftp, file) = (self.sftp.clone(), handle.clone());
        let fetch: Fetch = Box::new(move |offset, len| {
            let (sftp, file) = (sftp.clone(), file.clone());
            Box::pin(async move {
                match sftp.read(&file, offset, len as u32).await {
                    Ok(reply) => Ok(reply.data),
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
