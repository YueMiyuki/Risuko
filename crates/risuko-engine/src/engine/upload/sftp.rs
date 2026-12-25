use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::engine::ftp::sftp_wire::{
    Limits, OpenFlags, RawSftpSession, SftpError, StatusCode, LIMITS_EXT,
};
use futures_util::stream::{FuturesUnordered, StreamExt};
use russh::client;
use tokio::io::AsyncReadExt;

use super::sink::{
    stalled, validate_remote_base_path, validate_remote_relative, SftpConfig, UploadControl,
    UploadError, UploadFile, UploadSink, UPLOAD_CLEANUP_TIMEOUT, UPLOAD_STALL_TIMEOUT,
};
use crate::engine::ssh_auth::authenticate;
use crate::engine::ssh_known_hosts::TofuHandler;

const DEFAULT_WRITE_LEN: usize = 32 * 1024;
const MAX_WRITE_LEN: usize = 256 * 1024;
// SSH_FXP_WRITE framing excluding handle bytes:
// packet_len(4) + type(1) + id(4) + handle_len(4) + offset(8) + data_len(4)
const WRITE_PACKET_OVERHEAD: usize = 25;
const SFTP_MAX_WRITE_AHEAD: usize = 64;
const SFTP_MAX_IN_FLIGHT_BYTES: usize = 4 * 1024 * 1024;
const SFTP_REQUEST_TIMEOUT: Duration = UPLOAD_STALL_TIMEOUT;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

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

pub struct SftpSink {
    cfg: SftpConfig,
}

impl SftpSink {
    pub fn new(cfg: SftpConfig) -> Result<Self, String> {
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

    async fn connect(
        &self,
    ) -> Result<(client::Handle<TofuHandler>, Arc<RawSftpSession>, Limits), UploadError> {
        let config = Arc::new(client::Config {
            window_size: 16 * 1024 * 1024,
            maximum_packet_size: 256 * 1024,
            nodelay: true,
            keepalive_interval: Some(Duration::from_secs(30)),
            inactivity_timeout: Some(Duration::from_secs(60)),
            preferred: crate::engine::ssh_auth::preferred_algorithms(),
            ..Default::default()
        });
        let addr = format!("{}:{}", self.cfg.host, self.cfg.port);
        let handler = TofuHandler::new(addr.clone());
        let mut session = client::connect(config, &addr, handler)
            .await
            .map_err(ssh_connect_error)?;
        if let Err(e) = crate::engine::ssh_auth::verify_kex_host_signature(&session) {
            let _ = tokio::time::timeout(
                Duration::from_secs(1),
                session.disconnect(russh::Disconnect::HostKeyNotVerifiable, "", ""),
            )
            .await;
            return Err(UploadError::fatal(e));
        }

        let key = if self.cfg.private_key.is_empty() {
            None
        } else {
            let pem = self.cfg.private_key.clone();
            match tokio::task::spawn_blocking(move || russh::keys::decode_secret_key(&pem, None))
                .await
            {
                Ok(Ok(key)) => Some(key),
                Ok(Err(e)) => {
                    tracing::warn!("SFTP key decode error: {e}");
                    None
                }
                Err(e) => {
                    tracing::warn!("SFTP key decode task error: {e}");
                    None
                }
            }
        };
        let password = (!self.cfg.password.is_empty()).then_some(self.cfg.password.as_str());
        if !authenticate(&mut session, &self.cfg.username, key, password)
            .await
            .map_err(UploadError::transient)?
        {
            return Err(UploadError::fatal("SFTP authentication failed"));
        }

        let channel = session
            .channel_open_session()
            .await
            .map_err(|e| UploadError::transient(format!("SSH channel open failed: {e}")))?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|e| UploadError::transient(format!("SFTP subsystem request failed: {e}")))?;

        let sftp = RawSftpSession::new(channel.into_stream());
        sftp.set_timeout(SFTP_REQUEST_TIMEOUT.as_secs());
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
        Ok((session, Arc::new(sftp), limits))
    }

    async fn ensure_parent_dirs(
        &self,
        sftp: &RawSftpSession,
        full_path: &str,
    ) -> Result<(), String> {
        let parent = match full_path.rsplit_once('/') {
            Some((p, _)) if !p.is_empty() => p.to_string(),
            _ => return Ok(()),
        };

        let absolute = parent.starts_with('/');
        let mut accum = String::new();
        if absolute {
            accum.push('/');
        }
        for seg in parent.split('/').filter(|s| !s.is_empty()) {
            if !accum.is_empty() && !accum.ends_with('/') {
                accum.push('/');
            }
            accum.push_str(seg);
            if sftp.stat(&accum).await.is_ok() {
                continue;
            }
            if let Err(e) = sftp.mkdir(&accum).await {
                tracing::debug!("SFTP mkdir {accum} ignored: {e}");
            }
        }
        Ok(())
    }

    fn full_remote_path(&self, remote_relative: &str) -> String {
        let rel = remote_relative.trim_start_matches('/');
        if self.cfg.base_path == "/" {
            return format!("/{rel}");
        }
        let base = self.cfg.base_path.trim_end_matches('/');
        if base.is_empty() {
            rel.to_string()
        } else {
            format!("{base}/{rel}")
        }
    }
}

impl UploadSink for SftpSink {
    fn upload<'a>(
        &'a self,
        file: &'a UploadFile,
        ctl: &'a UploadControl,
    ) -> super::sink::UploadFuture<'a> {
        Box::pin(async move {
            if ctl.cancel.is_cancelled() {
                return Err(UploadError::fatal("cancelled"));
            }
            let safe_rel =
                validate_remote_relative(&file.remote_relative).map_err(UploadError::fatal)?;

            let (_ssh, sftp, limits) = tokio::time::timeout(CONNECT_TIMEOUT, self.connect())
                .await
                .map_err(|_| UploadError::transient("SFTP connect timed out"))?
                .inspect_err(|e| tracing::error!("SFTP connect failed: {e}"))?;
            let remote = self.full_remote_path(&safe_rel);
            tracing::debug!("SFTP upload starting: remote={remote}");
            self.ensure_parent_dirs(&sftp, &remote)
                .await
                .inspect_err(|e| tracing::debug!("SFTP ensure_parent_dirs({remote}) failed: {e}"))
                .map_err(UploadError::fatal)?;

            let remote_tmp = format!("{remote}.part");
            let handle: Arc<[u8]> = sftp
                .open(
                    &remote_tmp,
                    OpenFlags::CREATE | OpenFlags::WRITE | OpenFlags::TRUNCATE,
                )
                .await
                .map_err(|e| {
                    tracing::debug!("SFTP open {remote_tmp}: {e}");
                    tracing::error!("SFTP open failed: {e}");
                    sftp_error("SFTP open failed", &e)
                })?
                .handle
                .into();

            async fn discard_partial(handle: &[u8], sftp: &RawSftpSession, remote_tmp: &str) {
                let cleanup = async {
                    let _ = sftp.close(handle).await;
                    if let Err(e) = sftp.remove(remote_tmp).await {
                        tracing::debug!("SFTP cleanup of partial {remote_tmp} ignored: {e}");
                    }
                };
                let _ = tokio::time::timeout(UPLOAD_CLEANUP_TIMEOUT, cleanup).await;
            }

            let max_write_len = match max_write_len_for_handle(limits, handle.len()) {
                Ok(len) => len,
                Err(e) => {
                    discard_partial(&handle, &sftp, &remote_tmp).await;
                    return Err(e);
                }
            };

            let local: PathBuf = file.local_path.clone();
            let mut local_file = match tokio::fs::File::open(&local).await {
                Ok(file) => file,
                Err(e) => {
                    discard_partial(&handle, &sftp, &remote_tmp).await;
                    return Err(UploadError::fatal(format!("open {}: {e}", local.display())));
                }
            };

            let write_ahead = write_ahead_limit(max_write_len);
            let mut offset: u64 = 0;
            let mut sent: u64 = 0;
            let mut eof = false;
            let mut in_flight = FuturesUnordered::new();

            while !eof || !in_flight.is_empty() {
                while !eof && in_flight.len() < write_ahead {
                    if ctl.cancel.is_cancelled() {
                        drop(in_flight);
                        discard_partial(&handle, &sftp, &remote_tmp).await;
                        return Err(UploadError::fatal("cancelled"));
                    }
                    let mut chunk = vec![0u8; max_write_len];
                    let mut filled = 0;
                    while filled < max_write_len {
                        match local_file.read(&mut chunk[filled..]).await {
                            Ok(0) => {
                                eof = true;
                                break;
                            }
                            Ok(n) => filled += n,
                            Err(e) => {
                                drop(in_flight);
                                discard_partial(&handle, &sftp, &remote_tmp).await;
                                return Err(UploadError::fatal(format!("local read: {e}")));
                            }
                        }
                    }
                    if filled == 0 {
                        break;
                    }
                    chunk.truncate(filled);
                    let chunk_offset = offset;
                    let chunk_len = filled as u64;
                    offset += chunk_len;
                    let sftp_ref = Arc::clone(&sftp);
                    let handle_ref = Arc::clone(&handle);
                    in_flight.push(async move {
                        sftp_ref
                            .write(&handle_ref, chunk_offset, &chunk)
                            .await
                            .map(|_| chunk_len)
                    });
                }

                if in_flight.is_empty() {
                    break;
                }

                let step = tokio::select! {
                    _ = ctl.cancel.cancelled() => {
                        drop(in_flight);
                        discard_partial(&handle, &sftp, &remote_tmp).await;
                        return Err(UploadError::fatal("cancelled"));
                    }
                    res = tokio::time::timeout(UPLOAD_STALL_TIMEOUT, in_flight.next()) => res,
                };
                match step {
                    Ok(Some(Ok(n))) => {
                        sent += n;
                        ctl.report(sent, file.size.max(sent));
                    }
                    Ok(Some(Err(e))) => {
                        drop(in_flight);
                        discard_partial(&handle, &sftp, &remote_tmp).await;
                        return Err(sftp_error("SFTP write", &e));
                    }
                    Ok(None) => break,
                    Err(_) => {
                        drop(in_flight);
                        discard_partial(&handle, &sftp, &remote_tmp).await;
                        return Err(UploadError::transient(stalled()));
                    }
                }
            }

            if let Err(e) = sftp.close(&handle).await {
                if let Err(re) = sftp.remove(&remote_tmp).await {
                    tracing::debug!("SFTP cleanup after close failure ignored: {re}");
                }
                return Err(sftp_error("SFTP close", &e));
            }

            // Some servers' SFTPv3 `rename` fails if the destination exists
            if let Err(e) = sftp.rename(&remote_tmp, &remote).await {
                tracing::debug!(
                    "SFTP rename {remote_tmp} -> {remote} failed ({e}); retrying after unlink"
                );
                let _ = sftp.remove(&remote).await;
                if let Err(e2) = sftp.rename(&remote_tmp, &remote).await {
                    let _ = sftp.remove(&remote_tmp).await;
                    return Err(sftp_error(
                        &format!("SFTP rename {remote_tmp} -> {remote}"),
                        &e2,
                    ));
                }
            }

            ctl.report(file.size, file.size);
            let remote_for_url = remote.trim_start_matches('/');
            Ok(format!(
                "sftp://{}@{}:{}/{}",
                self.cfg.username, self.cfg.host, self.cfg.port, remote_for_url
            ))
        })
    }

    fn test<'a>(&'a self) -> super::sink::TestFuture<'a> {
        Box::pin(async move {
            tokio::time::timeout(Duration::from_secs(20), async {
                let (_ssh, sftp, _) = self.connect().await.map_err(|e| e.message)?;
                let probe = if self.cfg.base_path.trim().is_empty() {
                    "/".to_string()
                } else {
                    self.cfg.base_path.clone()
                };
                match sftp.stat(&probe).await {
                    Ok(_) => Ok::<_, String>(()),
                    Err(SftpError::Status(status))
                        if status.status_code == StatusCode::NoSuchFile =>
                    {
                        Ok(())
                    }
                    Err(e) => Err(format!("stat {probe}: {e}")),
                }
            })
            .await
            .map_err(|_| "SFTP test timed out".to_string())?
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(host: &str, user: &str, pass: &str, key: &str, base: &str) -> SftpConfig {
        SftpConfig {
            host: host.into(),
            port: 22,
            username: user.into(),
            password: pass.into(),
            private_key: key.into(),
            base_path: base.into(),
        }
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
    fn rejects_empty_host() {
        assert!(SftpSink::new(cfg("", "u", "p", "", "")).is_err());
        assert!(SftpSink::new(cfg("   ", "u", "p", "", "")).is_err());
    }

    #[test]
    fn rejects_empty_username() {
        assert!(SftpSink::new(cfg("h", "", "p", "", "")).is_err());
    }

    #[test]
    fn rejects_no_credentials() {
        assert!(SftpSink::new(cfg("h", "u", "", "", "")).is_err());
    }

    #[test]
    fn accepts_password_only() {
        assert!(SftpSink::new(cfg("h", "u", "secret", "", "")).is_ok());
    }

    #[test]
    fn accepts_private_key_only() {
        assert!(SftpSink::new(cfg("h", "u", "", "PEM-DATA", "")).is_ok());
    }

    #[test]
    fn full_remote_no_base() {
        let s = SftpSink::new(cfg("h", "u", "p", "", "")).unwrap();
        assert_eq!(s.full_remote_path("foo/bar.bin"), "foo/bar.bin");
        assert_eq!(s.full_remote_path("/foo/bar.bin"), "foo/bar.bin");
    }

    #[test]
    fn full_remote_with_base() {
        let s = SftpSink::new(cfg("h", "u", "p", "", "/data/uploads")).unwrap();
        assert_eq!(
            s.full_remote_path("foo/bar.bin"),
            "/data/uploads/foo/bar.bin"
        );
    }

    #[test]
    fn full_remote_strips_trailing_base_slash() {
        let s = SftpSink::new(cfg("h", "u", "p", "", "/data/")).unwrap();
        assert_eq!(s.full_remote_path("file.bin"), "/data/file.bin");
    }

    #[test]
    fn full_remote_strips_leading_relative_slash() {
        let s = SftpSink::new(cfg("h", "u", "p", "", "/data")).unwrap();
        assert_eq!(s.full_remote_path("/file.bin"), "/data/file.bin");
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
