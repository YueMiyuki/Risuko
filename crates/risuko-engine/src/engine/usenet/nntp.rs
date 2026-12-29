use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use risuko_http::BoxedIo;
use risuko_util::limiter::Throttle;
use rustls::pki_types::ServerName;
use rustls::ClientConfig;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;

use super::credentials::UsenetCredentials;
use super::error::{article_error, protocol, response_error, NntpError};
use super::profile::{validate_provider_profile, UsenetProviderProfile};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const IO_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const MAX_LINE: usize = 64 * 1024;
pub(super) const MAX_ARTICLE_BYTES: usize = 16 * 1024 * 1024;
const MAX_CAPABILITY_LINES: usize = 4096;
const READ_BUFFER_BYTES: usize = 64 * 1024;
const THROTTLE_BATCH_BYTES: usize = 16 * 1024;

pub(super) fn canonical_message_id(message_id: &str) -> Result<String, NntpError> {
    let invalid = || protocol("invalid article id");
    if message_id
        .chars()
        .any(|c| c.is_ascii_control() || c.is_whitespace())
    {
        return Err(invalid());
    }
    let inner = match (message_id.strip_prefix('<'), message_id.ends_with('>')) {
        (Some(rest), true) => &rest[..rest.len().saturating_sub(1)],
        (None, false) => message_id,
        _ => return Err(invalid()),
    };
    if inner.is_empty() || inner.contains(['<', '>']) {
        return Err(invalid());
    }
    Ok(format!("<{inner}>"))
}

// Counts in batches, and also what a broken or cancelled read had received
struct Received {
    counter: Option<Arc<AtomicU64>>,
    pending: u64,
}

impl Received {
    fn flush(&mut self) {
        let pending = std::mem::take(&mut self.pending);
        if let Some(counter) = self.counter.as_ref().filter(|_| pending > 0) {
            counter.fetch_add(pending, Ordering::Relaxed);
        }
    }
}

impl Drop for Received {
    fn drop(&mut self) {
        self.flush();
    }
}

pub struct NntpConnection {
    reader: BufReader<BoxedIo>,
    throttle: Option<Throttle>,
    received: Option<Arc<AtomicU64>>,
}

impl NntpConnection {
    fn over(stream: BoxedIo) -> Self {
        Self {
            reader: BufReader::with_capacity(READ_BUFFER_BYTES, stream),
            throttle: None,
            received: None,
        }
    }

    pub async fn connect_with_proxy(
        profile: &UsenetProviderProfile,
        credentials: Option<UsenetCredentials>,
        proxy: Option<&risuko_http::ProxyConnector>,
    ) -> Result<Self, NntpError> {
        validate_provider_profile(profile).map_err(NntpError::InvalidProfile)?;
        let mut stream = dial(profile, proxy).await?;
        if profile.security_mode == "implicit-tls" {
            stream = tls(&profile.host, stream).await?;
        }
        let mut connection = Self::over(stream);
        let greeting = connection.read_code().await?;
        if greeting != 200 && greeting != 201 {
            return Err(response_error(greeting, "server rejected greeting"));
        }
        if profile.security_mode == "starttls" {
            let answer = connection.command("STARTTLS").await?;
            if answer != 382 {
                return Err(response_error(answer, "STARTTLS was not accepted"));
            }
            connection = connection.upgrade_tls(&profile.host).await?;
        }
        if let Some(credentials) = credentials {
            connection.authenticate(credentials).await?;
        }
        Ok(connection)
    }

    pub(super) fn meter(&mut self, throttle: Throttle, received: Arc<AtomicU64>) {
        self.throttle = Some(throttle);
        self.received = Some(received);
    }

    async fn upgrade_tls(self, host: &str) -> Result<Self, NntpError> {
        if !self.reader.buffer().is_empty() {
            return Err(protocol("STARTTLS response left buffered plaintext"));
        }
        Ok(Self::over(tls(host, self.reader.into_inner()).await?))
    }

    async fn authenticate(&mut self, credentials: UsenetCredentials) -> Result<(), NntpError> {
        let refused = |code, message: &str| NntpError::AuthenticationFailed {
            code,
            message: message.into(),
        };
        let username = credentials
            .username
            .filter(|value| !value.is_empty())
            .ok_or_else(|| refused(481, "username is required when credentials are configured"))?;
        let user = self.command(&format!("AUTHINFO USER {username}")).await?;
        if user == 281 {
            return Ok(());
        }
        if user != 381 {
            return Err(refused(user, "server rejected credentials"));
        }
        let password = credentials
            .password
            .ok_or_else(|| refused(481, "password is required by the server"))?;
        let pass = self.command(&format!("AUTHINFO PASS {password}")).await?;
        if pass != 281 {
            return Err(refused(pass, "server rejected credentials"));
        }
        Ok(())
    }

    // Shows that the server answers commands, for the profile test
    pub async fn capabilities(&mut self) -> Result<(), NntpError> {
        let code = self.command("CAPABILITIES").await?;
        if code != 101 {
            return Err(response_error(code, "CAPABILITIES was not accepted"));
        }
        for _ in 0..MAX_CAPABILITY_LINES {
            if self.read_line().await? == "." {
                return Ok(());
            }
        }
        Err(NntpError::ArticleTooLarge)
    }

    async fn send(&mut self, wire: &[u8]) -> Result<(), NntpError> {
        let stream = self.reader.get_mut();
        timeout(IO_TIMEOUT, async {
            stream.write_all(wire).await?;
            stream.flush().await
        })
        .await
        .map_err(|_| NntpError::Timeout)??;
        Ok(())
    }

    // The ids must come from canonical_message_id
    pub(super) async fn request_articles<'a>(
        &mut self,
        ids: impl Iterator<Item = &'a str>,
    ) -> Result<(), NntpError> {
        let wire: String = ids.map(|id| format!("ARTICLE {id}\r\n")).collect();
        self.send(wire.as_bytes()).await
    }

    async fn command(&mut self, command: &str) -> Result<u16, NntpError> {
        if command.contains(['\r', '\n']) {
            return Err(protocol("invalid NNTP command"));
        }
        self.send(format!("{command}\r\n").as_bytes()).await?;
        self.read_code().await
    }

    async fn fill(&mut self) -> Result<&[u8], NntpError> {
        Ok(timeout(IO_TIMEOUT, self.reader.fill_buf())
            .await
            .map_err(|_| NntpError::Timeout)??)
    }

    async fn read_line(&mut self) -> Result<String, NntpError> {
        let mut line = Vec::new();
        loop {
            let available = self.fill().await?;
            if available.is_empty() {
                if line.is_empty() {
                    return Err(closed());
                }
                break;
            }
            let newline = memchr::memchr(b'\n', available);
            let take = newline.map_or(available.len(), |index| index + 1);
            if line.len() + take > MAX_LINE {
                return Err(NntpError::ResponseTooLong);
            }
            line.extend_from_slice(&available[..take]);
            self.reader.consume(take);
            if newline.is_some() {
                break;
            }
        }
        while matches!(line.last(), Some(b'\r' | b'\n')) {
            line.pop();
        }
        String::from_utf8(line).map_err(|_| protocol("NNTP response is not UTF-8"))
    }

    async fn read_code(&mut self) -> Result<u16, NntpError> {
        let line = self.read_line().await?;
        line.get(..3)
            .and_then(|code| code.parse().ok())
            .ok_or_else(|| protocol("malformed response code"))
    }

    pub(super) async fn read_article(&mut self) -> Result<Vec<u8>, NntpError> {
        let code = self.read_code().await?;
        if !matches!(code, 220..=222) {
            return Err(article_error(code));
        }
        let mut article = Vec::with_capacity(READ_BUFFER_BYTES);
        let mut received = Received {
            counter: self.received.clone(),
            pending: 0,
        };
        let mut unpaid = 0;
        let mut partial = Vec::new();
        loop {
            if self.reader.buffer().is_empty() {
                self.fill().await?;
            }
            let available = self.reader.buffer();
            if available.is_empty() {
                return Err(closed());
            }
            let newline = memchr::memchr(b'\n', available);
            let take = newline.map_or(available.len(), |index| index + 1);
            unpaid += take;
            received.pending += take as u64;
            let line = &available[..newline.unwrap_or(take)];
            let mut is_end = false;
            if newline.is_some() && partial.is_empty() {
                is_end = push_line(&mut article, line)?;
            } else {
                if partial.len() + line.len() > MAX_LINE {
                    return Err(NntpError::ResponseTooLong);
                }
                partial.extend_from_slice(line);
                if newline.is_some() {
                    is_end = push_line(&mut article, &partial)?;
                    partial.clear();
                }
            }
            self.reader.consume(take);
            if is_end || unpaid >= THROTTLE_BATCH_BYTES {
                received.flush();
                if let Some(throttle) = &self.throttle {
                    throttle.acquire(std::mem::take(&mut unpaid)).await;
                }
            }
            if is_end {
                return Ok(article);
            }
        }
    }
}

fn closed() -> NntpError {
    NntpError::Io("NNTP server closed the connection".into())
}

fn push_line(article: &mut Vec<u8>, line: &[u8]) -> Result<bool, NntpError> {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    if line == b"." {
        return Ok(true);
    }
    let line = line.strip_prefix(b".").unwrap_or(line);
    if article.len() + line.len() + 1 > MAX_ARTICLE_BYTES {
        return Err(NntpError::ArticleTooLarge);
    }
    article.extend_from_slice(line);
    article.push(b'\n');
    Ok(false)
}

async fn dial(
    profile: &UsenetProviderProfile,
    proxy: Option<&risuko_http::ProxyConnector>,
) -> Result<BoxedIo, NntpError> {
    let connect = async {
        match proxy {
            Some(proxy) => proxy
                .connect_tcp(&profile.host, profile.port)
                .await
                .map_err(|error| match error {
                    risuko_http::Error::ProxyAuthentication(message) => {
                        NntpError::AuthenticationFailed { code: 0, message }
                    }
                    error => NntpError::Io(error.to_string()),
                }),
            None => {
                let tcp = TcpStream::connect((profile.host.as_str(), profile.port)).await?;
                tcp.set_nodelay(true)?;
                Ok(BoxedIo::new(tcp))
            }
        }
    };
    timeout(CONNECT_TIMEOUT, connect)
        .await
        .map_err(|_| NntpError::Timeout)?
}

async fn tls(host: &str, stream: BoxedIo) -> Result<BoxedIo, NntpError> {
    static CONNECTOR: LazyLock<TlsConnector> = LazyLock::new(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
        TlsConnector::from(Arc::new(
            ClientConfig::builder()
                .with_root_certificates(risuko_http::tls_roots())
                .with_no_client_auth(),
        ))
    });
    let name = match host.parse::<IpAddr>() {
        Ok(ip) => ServerName::from(ip),
        Err(_) => ServerName::try_from(host.to_owned())
            .map_err(|error| NntpError::Tls(format!("invalid server name: {error}")))?,
    };
    let tls = timeout(IO_TIMEOUT, CONNECTOR.connect(name, stream))
        .await
        .map_err(|_| NntpError::Timeout)?
        .map_err(|error| NntpError::Tls(error.to_string()))?;
    Ok(BoxedIo::new(tls))
}

#[cfg(test)]
mod tests;
