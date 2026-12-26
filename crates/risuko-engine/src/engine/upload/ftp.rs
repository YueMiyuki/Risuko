use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use super::config::{join_remote, parent_folders, validate_remote_base_path, FtpConfig};
use super::sink::{Control, Source, UploadError, UPLOAD_CLEANUP_TIMEOUT, UPLOAD_STALL_TIMEOUT};
use crate::engine::ftp::client::{FtpClient, FtpError};
use crate::engine::ftp::tls::ftps_tls_connector;

const COPY_BUF: usize = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const IMPLICIT_TLS_PORT: u16 = 990;

fn ftp_error(context: &str, error: &FtpError) -> UploadError {
    let message = format!("{context}: {error}");
    match error {
        FtpError::UnexpectedResponse(reply) if reply.body.first() == Some(&b'5') => {
            UploadError::fatal(message)
        }
        FtpError::UnexpectedResponse(_) | FtpError::ConnectionError(_) | FtpError::BadResponse => {
            UploadError::transient(message)
        }
        FtpError::SecureError(_) | FtpError::InvalidAddress(_) => UploadError::fatal(message),
    }
}

async fn control<T>(
    what: &str,
    limit: Duration,
    cancel: &CancellationToken,
    step: impl std::future::Future<Output = Result<T, FtpError>>,
) -> Result<T, UploadError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(UploadError::fatal("cancelled")),
        result = tokio::time::timeout(limit, step) => match result {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(e)) => Err(ftp_error(what, &e)),
            Err(_) => Err(UploadError::transient(format!("{what}: timed out"))),
        },
    }
}

pub(super) struct FtpSink {
    cfg: FtpConfig,
}

impl FtpSink {
    pub(super) fn new(cfg: FtpConfig) -> Result<Self, String> {
        if cfg.host.trim().is_empty() {
            return Err("FTP host is empty".into());
        }
        validate_remote_base_path(&cfg.base_path)?;
        Ok(Self { cfg })
    }

    // "/" is the folder the login starts in, as the settings say, not the server's root
    fn target(&self, remote: &str) -> String {
        join_remote(self.cfg.base_path.trim_end_matches('/'), remote)
    }

    fn login(&self) -> (&str, &str) {
        let user = match self.cfg.username.trim() {
            "" => "anonymous",
            _ => &self.cfg.username,
        };
        let password = match self.cfg.password.as_str() {
            "" => "risuko@",
            password => password,
        };
        (user, password)
    }

    async fn connect(&self, cancel: &CancellationToken) -> Result<FtpClient, UploadError> {
        let addr = format!("{}:{}", self.cfg.host, self.cfg.port);
        let host = &self.cfg.host;
        let connecting = async {
            if !self.cfg.secure {
                return FtpClient::connect(&addr).await;
            }
            let tls = ftps_tls_connector(self.cfg.insecure);
            if self.cfg.port == IMPLICIT_TLS_PORT {
                FtpClient::connect_secure_implicit(&addr, tls, host).await
            } else {
                FtpClient::connect(&addr)
                    .await?
                    .into_secure(tls, host)
                    .await
            }
        };
        let what = match self.cfg.secure {
            true => "FTPS connect failed",
            false => "FTP connect failed",
        };
        let mut ftp = control(what, CONNECT_TIMEOUT, cancel, connecting).await?;
        ftp.set_passive_nat_workaround(true);
        let (user, password) = self.login();
        let signing_in = ftp.login(user, password);
        control("FTP login failed", CONNECT_TIMEOUT, cancel, signing_in).await?;
        Ok(ftp)
    }

    pub(super) async fn upload(
        &self,
        source: &Source,
        remote: &str,
        transfer: &Control,
    ) -> Result<(), UploadError> {
        let cancel = &transfer.cancel;
        let remote = self.target(remote);
        let part = format!("{remote}.part");
        let mut file = tokio::fs::File::open(&source.path)
            .await
            .map_err(|e| UploadError::fatal(format!("open {}: {e}", source.path.display())))?;

        let mut ftp = self.connect(cancel).await?;
        control(
            "FTP binary mode",
            CONNECT_TIMEOUT,
            cancel,
            ftp.binary_mode(),
        )
        .await?;
        for folder in parent_folders(&remote) {
            // The folder is usually there already, which the server reports as an error
            let _ = tokio::time::timeout(CONNECT_TIMEOUT, ftp.mkdir(folder)).await;
        }
        let what = format!("FTP STOR {part}");
        let opening = ftp.put_with_stream(&part);
        let mut data = control(&what, CONNECT_TIMEOUT, cancel, opening).await?;
        let copied = transfer
            .unless_cancelled(copy(&mut file, &mut data, transfer))
            .await;
        if let Err(e) = copied {
            let _ = tokio::time::timeout(UPLOAD_CLEANUP_TIMEOUT, ftp.finish_stream(data)).await;
            let _ = tokio::time::timeout(UPLOAD_CLEANUP_TIMEOUT, ftp.rm(&part)).await;
            return Err(e);
        }
        let finishing = ftp.finish_stream(data);
        if let Err(e) = control("FTP finalize", UPLOAD_STALL_TIMEOUT, cancel, finishing).await {
            let _ = tokio::time::timeout(UPLOAD_CLEANUP_TIMEOUT, ftp.rm(&part)).await;
            return Err(e);
        }

        let renaming = ftp.rename(&part, &remote);
        let renamed = control("FTP rename", UPLOAD_CLEANUP_TIMEOUT, cancel, renaming).await;
        if renamed.is_err() {
            // Some servers refuse to rename onto an existing file
            let deleting = ftp.rm(&remote);
            let _ = control("FTP delete", UPLOAD_CLEANUP_TIMEOUT, cancel, deleting).await;
            let what = format!("FTP rename {part} -> {remote}");
            let renaming = ftp.rename(&part, &remote);
            control(&what, UPLOAD_CLEANUP_TIMEOUT, cancel, renaming).await?;
        }
        let _ = tokio::time::timeout(UPLOAD_CLEANUP_TIMEOUT, ftp.quit()).await;
        Ok(())
    }

    pub(super) async fn test(&self) -> Result<(), String> {
        let cancel = CancellationToken::new();
        let mut ftp = self.connect(&cancel).await.map_err(|e| e.message)?;
        control("FTP PWD", CONNECT_TIMEOUT, &cancel, ftp.pwd())
            .await
            .map_err(|e| e.message)?;
        let _ = tokio::time::timeout(UPLOAD_CLEANUP_TIMEOUT, ftp.quit()).await;
        Ok(())
    }
}

// The time limit is for each write, so a slow server that keeps reading is left alone
async fn copy(
    file: &mut (impl AsyncRead + Unpin),
    server: &mut (impl AsyncWrite + Unpin),
    transfer: &Control,
) -> Result<(), UploadError> {
    let failed = |e: std::io::Error| UploadError::transient(format!("FTP write: {e}"));
    let mut buffer = vec![0u8; COPY_BUF];
    loop {
        let n = file
            .read(&mut buffer)
            .await
            .map_err(|e| UploadError::fatal(format!("local read: {e}")))?;
        if n == 0 {
            break;
        }
        let mut written = 0;
        while written < n {
            let step = server.write(&buffer[written..n]);
            match tokio::time::timeout(UPLOAD_STALL_TIMEOUT, step).await {
                Ok(Ok(0)) => return Err(failed(std::io::ErrorKind::WriteZero.into())),
                Ok(Ok(sent)) => written += sent,
                Ok(Err(e)) => return Err(failed(e)),
                Err(_) => return Err(UploadError::stalled()),
            }
        }
        transfer.sent.fetch_add(n as u64, Ordering::Relaxed);
    }
    tokio::time::timeout(UPLOAD_STALL_TIMEOUT, server.flush())
        .await
        .map_err(|_| UploadError::stalled())?
        .map_err(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(code: u16) -> FtpError {
        FtpError::UnexpectedResponse(crate::engine::ftp::client::Response::new(
            code,
            format!("{code} reply").into_bytes(),
        ))
    }

    #[test]
    fn a_base_of_a_slash_uploads_into_the_login_folder() {
        for (base_path, target) in [("", "a/f"), ("/", "a/f"), ("/data/", "/data/a/f")] {
            let sink = FtpSink::new(FtpConfig {
                host: "h".into(),
                port: 21,
                username: String::new(),
                password: String::new(),
                base_path: base_path.into(),
                secure: false,
                insecure: false,
            })
            .unwrap();
            assert_eq!(sink.target("a/f"), target, "{base_path:?}");
        }
    }

    #[test]
    fn permanent_replies_are_fatal_and_temporary_ones_retry() {
        for code in [550, 553, 552, 530, 532, 534, 554] {
            assert!(!ftp_error("x", &reply(code)).retryable, "{code}");
        }
        for code in [421, 425, 426, 451, 431] {
            assert!(ftp_error("x", &reply(code)).retryable, "{code}");
        }
    }

    #[test]
    fn dropped_connections_retry_and_bad_addresses_do_not() {
        let dropped =
            FtpError::ConnectionError(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
        assert!(ftp_error("x", &dropped).retryable);
        assert!(ftp_error("x", &FtpError::BadResponse).retryable);
        assert!(!ftp_error("x", &FtpError::InvalidAddress("nope".into())).retryable);
    }

    #[test]
    fn tls_failures_are_not_retried() {
        let rejected = FtpError::SecureError("invalid peer certificate".into());
        assert!(!ftp_error("x", &rejected).retryable);
    }

    #[tokio::test]
    async fn a_control_wait_times_out_as_transient() {
        let cancel = CancellationToken::new();
        let error = control(
            "FTP login failed",
            Duration::from_millis(20),
            &cancel,
            std::future::pending::<Result<(), FtpError>>(),
        )
        .await
        .unwrap_err();
        assert!(error.retryable);
        assert_eq!(error.message, "FTP login failed: timed out");
    }

    #[tokio::test]
    async fn a_cancelled_control_wait_is_reported_as_cancelled() {
        let cancel = CancellationToken::new();
        cancel.cancel();
        let error = control(
            "FTP login failed",
            Duration::from_secs(60),
            &cancel,
            std::future::pending::<Result<(), FtpError>>(),
        )
        .await
        .unwrap_err();
        assert_eq!(error, UploadError::fatal("cancelled"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_server_that_keeps_reading_gets_the_whole_file() {
        let (mut writer, mut reader) = tokio::io::duplex(4);
        let drain = tokio::spawn(async move {
            let mut got = Vec::new();
            let mut buffer = [0u8; 4];
            while got.len() < 64 {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let n = reader.read(&mut buffer).await.unwrap();
                got.extend_from_slice(&buffer[..n]);
            }
            got
        });
        let transfer = Control::default();
        let data: Vec<u8> = (0..64).collect();
        let started = tokio::time::Instant::now();
        copy(&mut data.as_slice(), &mut writer, &transfer)
            .await
            .unwrap();
        assert!(started.elapsed() > UPLOAD_STALL_TIMEOUT);
        assert_eq!(transfer.sent.load(Ordering::Relaxed), 64);
        assert_eq!(drain.await.unwrap(), data);
    }
}
