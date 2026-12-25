use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use risuko_http::{Client, Jar};
use risuko_util::sync::Mutex;
use serde_json::{Map, Value};

use super::headers::{apply_netrc_auth, build_headers};
use super::settings::seconds;

const MAX_SHARED_CLIENTS: usize = 8;
const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 60;
const DEFAULT_NZB_BODY_TIMEOUT_SECS: u64 = 30;

#[derive(Default)]
pub struct ClientCache(Mutex<HashMap<[Option<String>; 4], Client>>);

impl ClientCache {
    pub(crate) fn range_client(&self, options: &Map<String, Value>) -> Result<Client, String> {
        let key = ["user-agent", "connect-timeout", "all-proxy", "no-proxy"]
            .map(|name| options.get(name).map(Value::to_string));
        let mut clients = self.0.lock();
        if let Some(client) = clients.get(&key) {
            return Ok(client.clone());
        }
        let client = build_client(options, false, true, None)?;
        if clients.len() >= MAX_SHARED_CLIENTS {
            clients.clear();
        }
        clients.insert(key, client.clone());
        Ok(client)
    }

    pub(crate) fn clear(&self) {
        self.0.lock().clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0.lock().len()
    }
}

fn text<'a>(options: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    options
        .get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

pub(super) fn build_client(
    options: &Map<String, Value>,
    decompress: bool,
    http1_only: bool,
    cookie_jar: Option<Arc<Jar>>,
) -> Result<Client, String> {
    let user_agent = options
        .get("user-agent")
        .and_then(Value::as_str)
        .unwrap_or("Mozilla/5.0");
    // Shared between tasks, so a connection the network dropped must not linger
    let is_shared = http1_only && cookie_jar.is_none();
    let mut builder = Client::builder()
        .user_agent(user_agent)
        .redirect(risuko_http::redirect::Policy::limited(10))
        .connect_timeout(seconds(
            options,
            "connect-timeout",
            DEFAULT_CONNECT_TIMEOUT_SECS,
        ))
        .tcp_nodelay(true)
        .http1_only(http1_only)
        .tcp_keepalive(Duration::from_secs(60))
        .pool_idle_timeout(Duration::from_secs(if is_shared { 5 } else { 90 }))
        .pool_max_idle_per_host(64);
    if decompress {
        builder = builder.gzip(true).deflate(true);
    }
    if let Some(url) = text(options, "all-proxy") {
        let proxy =
            risuko_http::Proxy::all(url).map_err(|e| format!("Invalid configured proxy: {e}"))?;
        builder = builder.proxy(proxy);
    }
    if let Some(hosts) = text(options, "no-proxy") {
        let matcher = risuko_http::NoProxy::parse(hosts);
        if !matcher.is_empty() {
            builder = builder.no_proxy(matcher);
        }
    }
    if let Some(jar) = cookie_jar {
        builder = builder.cookie_provider(jar);
    }
    builder
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {e}"))
}

pub(crate) fn load_cookie_jar(options: &Map<String, Value>) -> Option<Arc<Jar>> {
    let path = options
        .get("load-cookies")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())?;
    let jar = Arc::new(Jar::new());
    let loaded = std::fs::File::open(path).and_then(|file| jar.load_netscape(file));
    match loaded {
        Ok(count) => {
            tracing::info!("Loaded {count} cookies from {path}");
            Some(jar)
        }
        Err(e) => {
            tracing::warn!("Failed to load cookie file {path}: {e}");
            None
        }
    }
}

pub async fn fetch_for_metalink_probe(
    uri: &str,
    options: &Map<String, Value>,
) -> Result<Vec<u8>, String> {
    const CAP: u64 = 4 << 20;
    const LIMIT: Duration = Duration::from_secs(30);
    tokio::time::timeout(
        LIMIT,
        fetch_capped(uri, options, CAP, "metalink probe", LIMIT),
    )
    .await
    .map_err(|_| "metalink probe timed out".to_string())?
}

pub async fn fetch_for_nzb(uri: &str, options: &Map<String, Value>) -> Result<Vec<u8>, String> {
    const CAP: u64 = 16 << 20;
    let body_timeout = seconds(options, "nzb-body-timeout", DEFAULT_NZB_BODY_TIMEOUT_SECS);
    fetch_capped(uri, options, CAP, "NZB URL", body_timeout).await
}

async fn fetch_capped(
    uri: &str,
    options: &Map<String, Value>,
    cap: u64,
    what: &str,
    body_timeout: Duration,
) -> Result<Vec<u8>, String> {
    let client = build_client(options, true, false, load_cookie_jar(options))?;
    let mut headers = build_headers(options);
    apply_netrc_auth(&mut headers, uri, options);
    let header_timeout = seconds(options, "connect-timeout", DEFAULT_CONNECT_TIMEOUT_SECS);
    let response = tokio::time::timeout(header_timeout, client.get(uri).headers(headers).send())
        .await
        .map_err(|_| format!("{what} response timed out"))?
        .map_err(|e| format!("{what} fetch failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("{what} returned an error: {e}"))?;

    let too_large = || format!("{what} payload too large");
    let announced = response.content_length();
    if announced.is_some_and(|length| length > cap) {
        return Err(too_large());
    }
    let mut body = Vec::with_capacity(announced.unwrap_or(0) as usize);
    let mut stream = std::pin::pin!(response.bytes_stream());
    loop {
        let item = tokio::time::timeout(body_timeout, stream.next())
            .await
            .map_err(|_| format!("{what} response body timed out"))?;
        let Some(item) = item else { break };
        let chunk = item.map_err(|e| format!("{what} body read failed: {e}"))?;
        if body.len() as u64 + chunk.len() as u64 > cap {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_fetched_document_has_a_size_limit() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut head = [0; 1024];
                let _ = tokio::io::AsyncReadExt::read(&mut stream, &mut head).await;
                let reply = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n0123456789";
                let _ = tokio::io::AsyncWriteExt::write_all(&mut stream, reply).await;
            }
        });
        let uri = format!("http://{address}/list");
        let options = Map::new();
        let fetch = |cap| fetch_capped(&uri, &options, cap, "list", Duration::from_secs(5));

        assert_eq!(fetch(10).await.unwrap(), b"0123456789");
        assert_eq!(fetch(9).await.unwrap_err(), "list payload too large");
    }
}
