use std::time::Duration;

use risuko_http::header::{HeaderMap, AUTHORIZATION, COOKIE, USER_AGENT};
use risuko_http::{Client, RequestBuilder};
use serde_json::{Map, Value};

use super::parser::{self, Playlist};
use crate::engine::http;
use crate::engine::options::json_u64;

const MAX_PLAYLIST_BYTES: usize = 4 * 1024 * 1024;
const PLAYLIST_TIMEOUT: Duration = Duration::from_secs(30);
const PLAYLIST_ATTEMPTS: u32 = 3;
const PLAYLIST_OFFLINE_ATTEMPTS: u32 = 5;
const MAX_KEY_BYTES: usize = 1024;
const KEY_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub(super) enum Trouble {
    Offline(String),
    Retry(String),
    Fatal(String),
}

impl Trouble {
    pub fn request(context: &str, error: &risuko_http::Error) -> Self {
        let message = format!("{context}: {error}");
        match waiting_can_help(error) {
            true => Self::Offline(message),
            false => Self::Retry(message),
        }
    }
}

fn waiting_can_help(error: &risuko_http::Error) -> bool {
    use risuko_http::Error;
    match error {
        Error::Url(_)
        | Error::Builder(_)
        | Error::Redirect(_)
        | Error::ProxyAuthentication(_)
        | Error::Socks5Required => false,
        Error::Tls(message) => !message.contains("certificate"),
        _ => true,
    }
}

pub(super) struct Requests<'a> {
    client: Client,
    base: HeaderMap,
    primary: &'a str,
    options: &'a Map<String, Value>,
}

impl<'a> Requests<'a> {
    pub fn new(
        primary: &'a str,
        options: &'a Map<String, Value>,
        http1_only: bool,
    ) -> Result<Self, String> {
        Ok(Self {
            client: client(options, http1_only)?,
            base: http::build_headers(options),
            primary,
            options,
        })
    }

    pub fn get(&self, url: &str) -> RequestBuilder {
        self.client.get(url).headers(self.headers(url))
    }

    // Credentials go to the hosts they belong to, and netrc is read anew in case it changed
    fn headers(&self, url: &str) -> HeaderMap {
        let mut headers = http::static_headers_for_uri(&self.base, url, self.primary, self.options);
        http::apply_netrc_auth(&mut headers, url, self.options);
        headers
    }

    // A new task fails quickly on a bad link, one that has data waits for a lost network
    pub async fn playlist(&self, url: &str, has_data: bool) -> Result<Playlist, String> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let trouble = match self.playlist_bytes(url).await {
                Ok(bytes) => return parser::parse(&bytes, url),
                Err(trouble) => trouble,
            };
            let (message, is_offline) = match trouble {
                Trouble::Fatal(message) => return Err(message),
                Trouble::Offline(message) => (message, true),
                Trouble::Retry(message) => (message, false),
            };
            let delay = if is_offline && has_data {
                (attempt < PLAYLIST_OFFLINE_ATTEMPTS).then(|| Duration::from_secs(1 << attempt))
            } else {
                (attempt < PLAYLIST_ATTEMPTS)
                    .then(|| Duration::from_millis(500 * u64::from(attempt)))
            };
            let Some(delay) = delay else {
                return Err(message);
            };
            tokio::time::sleep(delay).await;
        }
    }

    async fn playlist_bytes(&self, url: &str) -> Result<bytes::Bytes, Trouble> {
        let fetch = async {
            let response = self
                .get(url)
                .send()
                .await
                .map_err(|e| Trouble::request("Failed to fetch playlist", &e))?;
            if !response.status().is_success() {
                return Err(Trouble::Retry(format!(
                    "Playlist fetch failed with status {}",
                    response.status()
                )));
            }
            response
                .bytes_limited(MAX_PLAYLIST_BYTES)
                .await
                .map_err(|e| {
                    let message = format!("Failed to read playlist body: {e}");
                    match e {
                        risuko_http::Error::Body(_) => Trouble::Retry(message),
                        _ => Trouble::Offline(message),
                    }
                })
        };
        tokio::time::timeout(PLAYLIST_TIMEOUT, fetch)
            .await
            .map_err(|_| Trouble::Offline("Playlist fetch timed out".to_string()))?
    }

    pub async fn key(&self, url: &str) -> Result<[u8; 16], Trouble> {
        let fetch = async {
            let response = self
                .get(url)
                .send()
                .await
                .map_err(|e| Trouble::request("Failed to fetch decryption key", &e))?;
            if !response.status().is_success() {
                return Err(Trouble::Retry(format!(
                    "Decryption key fetch failed with status {}",
                    response.status()
                )));
            }
            let bytes = response
                .bytes_limited(MAX_KEY_BYTES)
                .await
                .map_err(|e| Trouble::Retry(format!("Failed to read decryption key: {e}")))?;
            <[u8; 16]>::try_from(&bytes[..]).map_err(|_| {
                Trouble::Retry(format!(
                    "Invalid decryption key length: expected 16 bytes, got {}",
                    bytes.len()
                ))
            })
        };
        tokio::time::timeout(KEY_TIMEOUT, fetch)
            .await
            .map_err(|_| Trouble::Offline("Decryption key fetch timed out".to_string()))?
    }
}

fn client(options: &Map<String, Value>, http1_only: bool) -> Result<Client, String> {
    let text = |key: &str| {
        options
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let connect_timeout = options
        .get("connect-timeout")
        .and_then(json_u64)
        .filter(|secs| *secs > 0)
        .unwrap_or(30);
    let mut defaults = http::build_headers(options);
    // these go on each request, for the hosts that may see them
    defaults.remove(AUTHORIZATION);
    defaults.remove(COOKIE);

    let mut builder = Client::builder()
        .redirect(risuko_http::redirect::Policy::limited(10))
        // HTTP/1.1 gives every concurrent segment its own connection
        .http1_only(http1_only)
        .connect_timeout(Duration::from_secs(connect_timeout))
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(60));
    if !defaults.contains_key(USER_AGENT) {
        builder = builder.user_agent("Mozilla/5.0");
    }
    builder = builder.default_headers(defaults);
    if let Some(proxy) = text("all-proxy") {
        builder = builder
            .proxy(risuko_http::Proxy::all(proxy).map_err(|e| format!("Invalid proxy: {e}"))?);
    }
    if let Some(bypass) = text("no-proxy") {
        let bypass = risuko_http::NoProxy::parse(bypass);
        if !bypass.is_empty() {
            builder = builder.no_proxy(bypass);
        }
    }
    if let Some(jar) = http::load_cookie_jar(options) {
        builder = builder.cookie_provider(jar);
    }
    builder
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {e}"))
}

#[cfg(test)]
mod tests;
