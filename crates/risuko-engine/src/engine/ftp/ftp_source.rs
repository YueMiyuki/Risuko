use std::future::Future;
use std::time::Duration;

use tokio::io::AsyncReadExt;

use super::client::{DataStream, Dialed, FtpClient, FtpError};
use super::server::Server;
use super::transfer::{Error, Remote, Source};
use super::{tls, FtpProtocol};
use crate::engine::options::json_bool;
use crate::engine::util::http_proxy_from_options;

const READ_BYTES: usize = 64 * 1024;
const IMPLICIT_TLS_PORT: u16 = 990;

pub(super) struct FtpSource {
    client: FtpClient,
    path: String,
    timeout: Option<Duration>,
    data: Option<DataStream>,
    buffer: Vec<u8>,
}

async fn step<F: Future>(limit: Option<Duration>, step: F) -> Result<F::Output, Error> {
    match limit {
        Some(limit) => tokio::time::timeout(limit, step)
            .await
            .map_err(|_| Error::Transient("FTP control timed out".to_string())),
        None => Ok(step.await),
    }
}

fn is_passing(error: &FtpError) -> bool {
    match error {
        FtpError::ConnectionError(_) => true,
        FtpError::UnexpectedResponse(reply) => reply.body.first() == Some(&b'4'),
        _ => false,
    }
}

fn classify(context: &str, error: &FtpError) -> Error {
    let message = format!("{context}: {error}");
    match is_passing(error) {
        true => Error::Transient(message),
        false => Error::Fatal(message),
    }
}

fn connect_failed(context: &str) -> impl FnOnce(FtpError) -> Error + '_ {
    move |error| Error::Transient(format!("{context}: {error}"))
}

async fn open_control(server: &Server<'_>) -> Result<FtpClient, Error> {
    let (uri, limit) = (server.uri, server.timeout);
    // no-proxy is judged here once: data connections follow the control connection
    let proxy = http_proxy_from_options(server.options)
        .map_err(Error::Fatal)?
        .filter(|proxy| {
            !proxy
                .no_proxy()
                .is_some_and(|bypass| bypass.matches_host_port(&uri.host, Some(uri.port)))
        });
    let is_secure = uri.protocol == FtpProtocol::Ftps;
    let is_implicit = is_secure && uri.port == IMPLICIT_TLS_PORT;
    let context = match (is_secure, proxy.is_some()) {
        (false, false) => "FTP connect failed",
        (false, true) => "FTP proxy connect failed",
        (true, true) => "FTPS proxy connect failed",
        (true, false) if is_implicit => "FTPS implicit connect failed",
        (true, false) => "FTPS explicit connect failed",
    };
    let dialed = match proxy {
        Some(proxy) => step(limit, Dialed::proxied(proxy, &uri.host, uri.port)).await?,
        None => step(limit, Dialed::direct(&server.address())).await?,
    }
    .map_err(connect_failed(context))?;

    if !is_secure {
        return step(limit, FtpClient::greet(dialed))
            .await?
            .map_err(connect_failed(context));
    }
    let verify = server
        .options
        .get("check-certificate")
        .and_then(json_bool)
        .unwrap_or(true);
    if !verify {
        tracing::warn!(
            "FTPS certificate verification disabled (check-certificate=false) for {}",
            uri.host
        );
    }
    let connector = tls::ftps_tls_connector(!verify);
    if is_implicit {
        return step(
            limit,
            FtpClient::greet_secured(dialed, connector, &uri.host),
        )
        .await?
        .map_err(connect_failed(context));
    }
    let plain = step(limit, FtpClient::greet(dialed))
        .await?
        .map_err(connect_failed(context))?;
    step(limit, plain.into_secure(connector, &uri.host))
        .await?
        .map_err(connect_failed("FTPS AUTH TLS failed"))
}

impl Source for FtpSource {
    const NAME: &'static str = "FTP";

    async fn connect(server: &Server<'_>) -> Result<Self, Error> {
        let limit = server.timeout;
        let mut client = open_control(server).await?;
        client.set_passive_nat_workaround(true);
        let password = server.password.as_deref().unwrap_or_default();
        step(limit, client.login(&server.user, password))
            .await?
            .map_err(|e| classify("FTP login failed", &e))?;
        step(limit, client.binary_mode())
            .await?
            .map_err(|e| classify("Failed to set binary mode", &e))?;
        Ok(Self {
            client,
            path: server.uri.path.clone(),
            timeout: limit,
            data: None,
            buffer: Vec::new(),
        })
    }

    // Servers without SIZE or MDTM refuse them, and the download goes on without
    async fn stat(&mut self) -> Result<Remote, Error> {
        fn answer<T>(reply: Result<T, FtpError>) -> Result<Option<T>, Error> {
            match reply {
                Ok(value) => Ok(Some(value)),
                Err(e) if is_passing(&e) => Err(classify("FTP read error", &e)),
                Err(_) => Ok(None),
            }
        }
        let size = answer(step(self.timeout, self.client.size(&self.path)).await?)?;
        let mtime = answer(step(self.timeout, self.client.mdtm(&self.path)).await?)?;
        Ok(Remote {
            size: size.filter(|size| *size > 0),
            mtime,
        })
    }

    async fn open(&mut self, offset: u64, _size: Option<u64>) -> Result<u64, Error> {
        let Self {
            client,
            path,
            timeout,
            ..
        } = self;
        let retr_failed = |e: FtpError| match is_passing(&e) {
            true => Error::Transient(format!("FTP data connection failed: {e}")),
            false => Error::Fatal(format!("FTP RETR failed: {e}")),
        };
        let mut start = 0;
        if offset > 0 {
            match step(*timeout, client.resume_transfer(offset)).await? {
                Ok(()) => start = offset,
                Err(e) => tracing::warn!("FTP resume not supported: {e}"),
            }
        }
        let data = match step(*timeout, client.retr_as_stream(path)).await? {
            // some servers accept REST and only then refuse the transfer
            Err(e @ FtpError::UnexpectedResponse(_)) if start > 0 && !is_passing(&e) => {
                tracing::warn!("FTP server refused resuming at byte {start}, restarting: {e}");
                start = 0;
                let _ = step(*timeout, client.resume_transfer(0)).await?;
                step(*timeout, client.retr_as_stream(path)).await?
            }
            data => data,
        };
        self.data = Some(data.map_err(retr_failed)?);
        self.buffer.resize(READ_BYTES, 0);
        Ok(start)
    }

    async fn read(&mut self) -> Result<&[u8], Error> {
        let Some(data) = self.data.as_mut() else {
            return Ok(&[]);
        };
        let read = data.read(&mut self.buffer);
        let failed = |e: &dyn std::fmt::Display| Error::Transient(format!("FTP read error: {e}"));
        let count = match self.timeout {
            Some(limit) => tokio::time::timeout(limit, read)
                .await
                .map_err(|_| failed(&"timed out"))?,
            None => read.await,
        }
        .map_err(|e| failed(&e))?;
        Ok(&self.buffer[..count])
    }

    async fn close(&mut self) -> Result<(), String> {
        let finished = match self.data.take() {
            Some(data) => step(self.timeout, self.client.finish_stream(data))
                .await
                .map_err(Error::message)
                .and_then(|done| done.map_err(|e| e.to_string())),
            None => Ok(()),
        };
        let _ = step(self.timeout, self.client.quit()).await;
        finished
    }
}

#[cfg(test)]
mod tests;
