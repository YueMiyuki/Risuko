use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::{FuturesUnordered, StreamExt};
use russh::client;
use tokio::io::AsyncReadExt;

use super::config::{join_remote, parent_folders, validate_remote_base_path, SftpConfig};
use super::sink::{Control, Source, UploadError, UPLOAD_CLEANUP_TIMEOUT, UPLOAD_STALL_TIMEOUT};
use crate::engine::ftp::sftp_wire::{
    Limits, OpenFlags, RawSftpSession, SftpError, StatusCode, LIMITS_EXT,
};
use crate::engine::ssh_auth::{
    open_sftp_channel, preferred_algorithms, verify_kex_host_signature, LoginError,
};
use crate::engine::ssh_known_hosts::TofuHandler;

const DEFAULT_WRITE_LEN: usize = 32 * 1024;
const MAX_WRITE_LEN: usize = 256 * 1024;
// SSH_FXP_WRITE framing excluding handle bytes:
// packet_len(4) + type(1) + id(4) + handle_len(4) + offset(8) + data_len(4)
const WRITE_PACKET_OVERHEAD: usize = 25;
const SFTP_MAX_WRITE_AHEAD: usize = 64;
const SFTP_MAX_IN_FLIGHT_BYTES: usize = 4 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
// Room for one slow login, which alone may take a minute
const TEST_TIMEOUT: Duration = Duration::from_secs(90);

fn write_ahead_limit(max_write_len: usize) -> usize {
    let by_bytes = SFTP_MAX_IN_FLIGHT_BYTES
        .checked_div(max_write_len)
        .unwrap_or(SFTP_MAX_WRITE_AHEAD);
    by_bytes.clamp(1, SFTP_MAX_WRITE_AHEAD)
}

fn max_write_len_for_handle(limits: Limits, handle_len: usize) -> Result<usize, UploadError> {
    let mut max_write_len = match limits.write_len.filter(|&limit| limit > 0) {
        Some(limit) => limit.min(MAX_WRITE_LEN as u64) as usize,
        None => DEFAULT_WRITE_LEN,
    };
    if let Some(max_packet_len) = limits.packet_len.filter(|&limit| limit > 0) {
        let framing = (WRITE_PACKET_OVERHEAD as u64).saturating_add(handle_len as u64);
        let payload_budget = max_packet_len.saturating_sub(framing);
        if payload_budget == 0 {
            return Err(UploadError::fatal(format!(
                "SFTP server max packet length ({max_packet_len}) is too small for a write packet ({framing} bytes of framing)"
            )));
        }
        max_write_len = max_write_len.min(payload_budget.min(MAX_WRITE_LEN as u64) as usize);
    }
    Ok(max_write_len)
}

fn sftp_error(context: &str, error: &SftpError) -> UploadError {
    let message = format!("{context}: {error}");
    let refused = match error {
        SftpError::Status(status) => !matches!(
            status.status_code,
            StatusCode::NoConnection | StatusCode::ConnectionLost
        ),
        SftpError::Limited(_) => true,
        SftpError::Io(_)
        | SftpError::Timeout
        | SftpError::UnexpectedPacket
        | SftpError::UnexpectedBehavior(_) => false,
    };
    if refused {
        UploadError::fatal(message)
    } else {
        UploadError::transient(message)
    }
}

fn ssh_connect_error(e: russh::Error) -> UploadError {
    let message = format!("SSH connect failed: {e}");
    if matches!(
        e,
        russh::Error::UnknownKey | russh::Error::NoCommonAlgo { .. }
    ) {
        UploadError::fatal(message)
    } else {
        UploadError::transient(message)
    }
}

struct Connection {
    // Dropping the session ends the connection
    _ssh: client::Handle<TofuHandler>,
    sftp: Arc<RawSftpSession>,
    limits: Limits,
}

pub(super) struct SftpSink {
    cfg: SftpConfig,
}

impl SftpSink {
    pub(super) fn new(cfg: SftpConfig) -> Result<Self, String> {
        if cfg.host.trim().is_empty() {
            return Err("SFTP host is empty".into());
        }
        if cfg.username.trim().is_empty() {
            return Err("SFTP username is empty".into());
        }
        if cfg.password.is_empty() && cfg.private_key.is_empty() {
            return Err("SFTP requires a password or a private key".into());
        }
        validate_remote_base_path(&cfg.base_path)?;
        Ok(Self { cfg })
    }

    fn key(&self) -> Result<Option<russh::keys::PrivateKey>, UploadError> {
        if self.cfg.private_key.is_empty() {
            return Ok(None);
        }
        match russh::keys::decode_secret_key(&self.cfg.private_key, None) {
            Ok(key) => Ok(Some(key)),
            Err(e) if self.cfg.password.is_empty() => Err(UploadError::fatal(format!(
                "SFTP private key cannot be read: {e} (keys with a passphrase are not supported)"
            ))),
            Err(e) => {
                tracing::warn!("SFTP private key cannot be read, using the password: {e}");
                Ok(None)
            }
        }
    }

    async fn connect(&self) -> Result<Connection, UploadError> {
        let key = self.key()?;
        let config = Arc::new(client::Config {
            window_size: 16 * 1024 * 1024,
            maximum_packet_size: 256 * 1024,
            nodelay: true,
            keepalive_interval: Some(Duration::from_secs(30)),
            inactivity_timeout: Some(Duration::from_secs(60)),
            preferred: preferred_algorithms(),
            ..Default::default()
        });
        let addr = format!("{}:{}", self.cfg.host, self.cfg.port);
        let connect = client::connect(config, &addr, TofuHandler::new(addr.clone()));
        let mut session = tokio::time::timeout(CONNECT_TIMEOUT, connect)
            .await
            .map_err(|_| UploadError::transient("SFTP connect timed out"))?
            .map_err(ssh_connect_error)?;
        if let Err(e) = verify_kex_host_signature(&session) {
            let goodbye = session.disconnect(russh::Disconnect::HostKeyNotVerifiable, "", "");
            let _ = tokio::time::timeout(Duration::from_secs(1), goodbye).await;
            return Err(UploadError::fatal(e));
        }

        let password = (!self.cfg.password.is_empty()).then_some(self.cfg.password.as_str());
        let channel = open_sftp_channel(
            &mut session,
            &self.cfg.username,
            key,
            password,
            Some(CONNECT_TIMEOUT),
        )
        .await
        .map_err(|e| match e {
            LoginError::Rejected => UploadError::fatal(e.to_string()),
            LoginError::TimedOut | LoginError::NoChannel(_) => {
                UploadError::transient(e.to_string())
            }
        })?;

        let sftp = RawSftpSession::new(channel.into_stream());
        sftp.set_timeout(UPLOAD_STALL_TIMEOUT.as_secs());
        let version = sftp
            .init()
            .await
            .map_err(|e| sftp_error("SFTP session init failed", &e))?;
        let mut limits = Limits::default();
        if version.extensions.get(LIMITS_EXT).is_some_and(|v| v == "1") {
            match sftp.limits().await {
                Ok(ext) => {
                    limits = ext.into();
                    sftp.set_limits(limits);
                }
                Err(e) => tracing::warn!("SFTP limits extension failed: {e}"),
            }
        }
        Ok(Connection {
            _ssh: session,
            sftp: Arc::new(sftp),
            limits,
        })
    }

    pub(super) async fn upload(
        &self,
        source: &Source,
        remote: &str,
        control: &Control,
    ) -> Result<(), UploadError> {
        let remote = join_remote(&self.cfg.base_path, remote);
        let part = format!("{remote}.part");
        let connection = control.unless_cancelled(self.connect()).await?;
        let sftp = &connection.sftp;
        for folder in parent_folders(&remote) {
            if sftp.stat(folder).await.is_err() {
                if let Err(e) = sftp.mkdir(folder).await {
                    tracing::debug!("SFTP mkdir {folder} ignored: {e}");
                }
            }
        }
        // Not cut short by a cancel: a file that got opened has to be removed again
        let flags = OpenFlags::CREATE | OpenFlags::WRITE | OpenFlags::TRUNCATE;
        let handle: Arc<[u8]> = sftp
            .open(&part, flags)
            .await
            .map_err(|e| sftp_error("SFTP open failed", &e))?
            .handle
            .into();

        let sent = control
            .unless_cancelled(send_blocks(&connection, &handle, source, control))
            .await;
        if let Err(e) = sent {
            let discard = async {
                let _ = sftp.close(&handle).await;
                if let Err(e) = sftp.remove(&part).await {
                    tracing::debug!("SFTP cleanup of partial {part} ignored: {e}");
                }
            };
            let _ = tokio::time::timeout(UPLOAD_CLEANUP_TIMEOUT, discard).await;
            return Err(e);
        }

        if let Err(e) = sftp.close(&handle).await {
            let _ = sftp.remove(&part).await;
            return Err(sftp_error("SFTP close", &e));
        }
        // Some servers' SFTPv3 `rename` fails if the destination exists
        if let Err(e) = sftp.rename(&part, &remote).await {
            tracing::debug!("SFTP rename {part} -> {remote} failed ({e}); retrying after unlink");
            let _ = sftp.remove(&remote).await;
            if let Err(e) = sftp.rename(&part, &remote).await {
                let _ = sftp.remove(&part).await;
                return Err(sftp_error(&format!("SFTP rename {part} -> {remote}"), &e));
            }
        }
        Ok(())
    }

    pub(super) async fn test(&self) -> Result<(), String> {
        tokio::time::timeout(TEST_TIMEOUT, self.probe())
            .await
            .map_err(|_| "SFTP test timed out".to_string())?
    }

    async fn probe(&self) -> Result<(), String> {
        let connection = self.connect().await.map_err(|e| e.message)?;
        let probe = match self.cfg.base_path.trim() {
            "" => "/",
            _ => &self.cfg.base_path,
        };
        match connection.sftp.stat(probe).await {
            Ok(_) => Ok(()),
            Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
                Ok(())
            }
            Err(e) => Err(format!("stat {probe}: {e}")),
        }
    }
}

// Writes the file with several requests on their way at once
async fn send_blocks(
    connection: &Connection,
    handle: &Arc<[u8]>,
    source: &Source,
    control: &Control,
) -> Result<(), UploadError> {
    let block = max_write_len_for_handle(connection.limits, handle.len())?;
    let mut file = tokio::fs::File::open(&source.path)
        .await
        .map_err(|e| UploadError::fatal(format!("open {}: {e}", source.path.display())))?;
    let write_ahead = write_ahead_limit(block);
    let mut offset: u64 = 0;
    let mut is_read = false;
    let mut in_flight = FuturesUnordered::new();
    loop {
        while !is_read && in_flight.len() < write_ahead {
            let mut chunk = vec![0u8; block];
            let mut filled = 0;
            while filled < block && !is_read {
                let n = file
                    .read(&mut chunk[filled..])
                    .await
                    .map_err(|e| UploadError::fatal(format!("local read: {e}")))?;
                filled += n;
                is_read = n == 0;
            }
            if filled == 0 {
                break;
            }
            chunk.truncate(filled);
            let (sftp, handle) = (connection.sftp.clone(), handle.clone());
            let at = offset;
            offset += filled as u64;
            in_flight.push(async move {
                let written = sftp.write(&handle, at, &chunk).await;
                written.map(|_| chunk.len() as u64)
            });
        }
        let step = tokio::time::timeout(UPLOAD_STALL_TIMEOUT, in_flight.next())
            .await
            .map_err(|_| UploadError::stalled())?;
        let Some(written) = step else {
            return Ok(());
        };
        let written = written.map_err(|e| sftp_error("SFTP write", &e))?;
        control.sent.fetch_add(written, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(user: &str, password: &str, key: &str) -> SftpConfig {
        SftpConfig {
            host: "h".into(),
            port: 22,
            username: user.into(),
            password: password.into(),
            private_key: key.into(),
            base_path: String::new(),
        }
    }

    #[test]
    fn a_destination_needs_a_user_and_one_way_to_sign_in() {
        assert!(SftpSink::new(cfg("", "p", "")).is_err());
        assert!(SftpSink::new(cfg("u", "", "")).is_err());
        assert!(SftpSink::new(cfg("u", "secret", "")).is_ok());
        assert!(SftpSink::new(cfg("u", "", "PEM-DATA")).is_ok());
    }

    #[test]
    fn a_key_that_cannot_be_read_is_reported_when_nothing_else_can_sign_in() {
        let sink = SftpSink::new(cfg("u", "", "PEM-DATA")).unwrap();
        let error = sink.key().unwrap_err();
        assert!(!error.retryable);
        assert!(error.message.contains("private key"), "{error}");
        let sink = SftpSink::new(cfg("u", "secret", "PEM-DATA")).unwrap();
        assert!(sink.key().unwrap().is_none());
    }

    fn status(code: StatusCode) -> SftpError {
        SftpError::Status(crate::engine::ftp::sftp_wire::Status {
            status_code: code,
            error_message: "server said".into(),
        })
    }

    #[test]
    fn server_refusals_are_fatal_and_dropped_connections_retry() {
        for code in [
            StatusCode::PermissionDenied,
            StatusCode::NoSuchFile,
            StatusCode::OpUnsupported,
            StatusCode::Failure,
        ] {
            assert!(!sftp_error("x", &status(code)).retryable, "{code:?}");
        }
        for code in [StatusCode::ConnectionLost, StatusCode::NoConnection] {
            assert!(sftp_error("x", &status(code)).retryable, "{code:?}");
        }
        for dropped in [
            SftpError::Timeout,
            SftpError::Io("reset".into()),
            SftpError::UnexpectedBehavior("session closed".into()),
            SftpError::UnexpectedBehavior("sender dropped".into()),
            SftpError::UnexpectedPacket,
        ] {
            assert!(sftp_error("x", &dropped).retryable, "{dropped:?}");
        }
        assert!(!sftp_error("x", &SftpError::Limited("too big".into())).retryable);
    }

    #[test]
    fn max_write_len_respects_small_server_limit_and_caps_large_limit() {
        assert_eq!(
            max_write_len_for_handle(Limits::default(), 4).unwrap(),
            DEFAULT_WRITE_LEN
        );
        assert_eq!(
            max_write_len_for_handle(
                Limits {
                    write_len: Some(4096),
                    ..Default::default()
                },
                4,
            )
            .unwrap(),
            4096
        );
        assert_eq!(
            max_write_len_for_handle(
                Limits {
                    write_len: Some(1),
                    ..Default::default()
                },
                4,
            )
            .unwrap(),
            1
        );
        assert_eq!(
            max_write_len_for_handle(
                Limits {
                    write_len: Some(1024 * 1024),
                    ..Default::default()
                },
                4,
            )
            .unwrap(),
            MAX_WRITE_LEN
        );
    }

    #[test]
    fn max_write_len_accounts_for_actual_handle_framing_and_matches_wire_packet() {
        let handle = "h".repeat(256);
        let packet_len = 32 * 1024;
        let limits = Limits {
            packet_len: Some(packet_len as u64),
            write_len: Some(MAX_WRITE_LEN as u64),
            ..Default::default()
        };
        let chunk_len = max_write_len_for_handle(limits, handle.len()).unwrap();
        assert_eq!(chunk_len, packet_len - WRITE_PACKET_OVERHEAD - handle.len());

        let encoded = crate::engine::ftp::sftp_wire::encode_write_packet(
            1,
            handle.as_bytes(),
            0,
            &vec![0u8; chunk_len],
        );
        assert_eq!(encoded.len(), packet_len);

        // Constrained packet limits <= 256 bytes are still bounded accurately
        let small = max_write_len_for_handle(
            Limits {
                packet_len: Some(200),
                ..Default::default()
            },
            4,
        )
        .unwrap();
        assert_eq!(small, 200 - WRITE_PACKET_OVERHEAD - 4);
    }

    #[test]
    fn max_write_len_rejects_packet_limit_too_small_for_framing() {
        let exact_framing = (WRITE_PACKET_OVERHEAD + 8) as u64;
        let err = max_write_len_for_handle(
            Limits {
                packet_len: Some(exact_framing),
                ..Default::default()
            },
            8,
        )
        .unwrap_err();
        assert!(!err.retryable);

        let tiny = max_write_len_for_handle(
            Limits {
                packet_len: Some(10),
                ..Default::default()
            },
            4,
        )
        .unwrap_err();
        assert!(!tiny.retryable);

        assert_eq!(
            max_write_len_for_handle(
                Limits {
                    packet_len: Some(exact_framing + 1),
                    ..Default::default()
                },
                8,
            )
            .unwrap(),
            1
        );
    }

    #[test]
    fn write_ahead_limit_bounds_in_flight_bytes_and_request_count() {
        assert_eq!(write_ahead_limit(MAX_WRITE_LEN), 16);
        assert_eq!(write_ahead_limit(128 * 1024), 32);
        assert_eq!(write_ahead_limit(64 * 1024), SFTP_MAX_WRITE_AHEAD);
        assert_eq!(write_ahead_limit(DEFAULT_WRITE_LEN), SFTP_MAX_WRITE_AHEAD);
        assert_eq!(write_ahead_limit(1), SFTP_MAX_WRITE_AHEAD);
        assert_eq!(write_ahead_limit(0), SFTP_MAX_WRITE_AHEAD);
        assert_eq!(write_ahead_limit(SFTP_MAX_IN_FLIGHT_BYTES + 1), 1);
        for chunk_len in [
            1,
            4096,
            DEFAULT_WRITE_LEN,
            64 * 1024,
            128 * 1024,
            MAX_WRITE_LEN,
        ] {
            let ahead = write_ahead_limit(chunk_len);
            assert!((1..=SFTP_MAX_WRITE_AHEAD).contains(&ahead));
            assert!(ahead * chunk_len <= SFTP_MAX_IN_FLIGHT_BYTES);
        }
    }

    #[test]
    fn ssh_connect_rejections_are_fatal_and_disconnects_are_transient() {
        assert!(!ssh_connect_error(russh::Error::UnknownKey).retryable);
        assert!(
            !ssh_connect_error(russh::Error::NoCommonAlgo {
                kind: russh::AlgorithmKind::Key,
                ours: vec!["ssh-ed25519".into()],
                theirs: vec!["ssh-rsa".into()],
            })
            .retryable
        );
        assert!(ssh_connect_error(russh::Error::Disconnect).retryable);
    }
}
