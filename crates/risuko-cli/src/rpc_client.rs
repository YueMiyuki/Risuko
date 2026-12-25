use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{json, Map, Value};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq, Eq)]
pub enum EngineStatus {
    Running,
    NotRunning,
    AuthFailed(String),
    Unreachable(String),
}

pub struct RpcClient {
    host: String,
    port: u16,
    url: String,
    secret: Option<String>,
    client: risuko_http::Client,
    next_id: AtomicU64,
}

impl RpcClient {
    pub fn new(host: &str, port: u16, secret: Option<String>) -> Self {
        let client = risuko_http::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .expect("Failed to build HTTP client with custom config");
        let host = match host.trim() {
            "" | "0.0.0.0" | "::" | "[::]" => "127.0.0.1",
            host => host,
        };
        let url = if host.contains(':') && !host.starts_with('[') {
            format!("http://[{host}]:{port}/jsonrpc")
        } else {
            format!("http://{host}:{port}/jsonrpc")
        };
        Self {
            host: host.to_string(),
            port,
            url,
            secret: secret.filter(|secret| !secret.is_empty()),
            client,
            next_id: AtomicU64::new(1),
        }
    }

    pub async fn call(&self, method: &str, mut params: Vec<Value>) -> Result<Value, RpcError> {
        if let Some(secret) = &self.secret {
            params.insert(0, json!(format!("token:{secret}")));
        }
        let body = json!({
            "jsonrpc": "2.0",
            "id": self.next_id.fetch_add(1, Ordering::Relaxed),
            "method": method,
            "params": params,
        });
        let response = self
            .client
            .post(&self.url)
            .json(&body)
            .send()
            .await
            .map_err(|e| RpcError::Connection(e.to_string()))?;
        let mut answer: Value = response
            .json()
            .await
            .map_err(|e| RpcError::Parse(e.to_string()))?;
        if let Some(error) = answer.get("error") {
            let message = error["message"].as_str().unwrap_or("Unknown RPC error");
            return Err(RpcError::Rpc(message.to_string()));
        }
        match answer.get_mut("result") {
            Some(result) => Ok(result.take()),
            None => Err(RpcError::Parse(
                "Missing 'result' in RPC response".to_string(),
            )),
        }
    }

    pub async fn add(&self, method: &str, params: Vec<Value>) -> crate::CliResult<String> {
        match self.call(method, params).await?.as_str() {
            Some(gid) if !gid.is_empty() => Ok(gid.to_string()),
            _ => Err("Failed to get task GID from engine".into()),
        }
    }

    pub async fn add_torrent(
        &self,
        torrent: &[u8],
        options: &Map<String, Value>,
    ) -> crate::CliResult<String> {
        let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, torrent);
        let params = vec![json!(data), json!([]), json!(options)];
        self.add("risuko.addTorrent", params).await
    }

    pub async fn status(&self) -> EngineStatus {
        let address = (self.host.as_str(), self.port);
        let connect = tokio::net::TcpStream::connect(address);
        match tokio::time::timeout(CONNECT_TIMEOUT, connect).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                return EngineStatus::NotRunning
            }
            Ok(Err(e)) => return EngineStatus::Unreachable(e.to_string()),
            Err(_) => return EngineStatus::Unreachable("connect timed out".into()),
        }
        match self.call("risuko.getVersion", vec![]).await {
            Ok(_) => EngineStatus::Running,
            Err(RpcError::Rpc(e)) => EngineStatus::AuthFailed(e),
            Err(e) => EngineStatus::Unreachable(e.to_string()),
        }
    }
}

#[derive(Debug)]
pub enum RpcError {
    Connection(String),
    Parse(String),
    Rpc(String),
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RpcError::Connection(e) => write!(f, "Connection error: {e}"),
            RpcError::Parse(e) => write!(f, "Parse error: {e}"),
            RpcError::Rpc(e) => write!(f, "RPC error: {e}"),
        }
    }
}

impl std::error::Error for RpcError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::start_server;

    #[tokio::test]
    async fn free_port_is_not_running() {
        let port = {
            let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            l.local_addr().unwrap().port()
        };
        let client = RpcClient::new("127.0.0.1", port, None);
        assert_eq!(client.status().await, EngineStatus::NotRunning);
    }

    #[tokio::test]
    async fn wrong_secret_is_not_mistaken_for_not_running() {
        let (mut server, port, _dir) = start_server("right-secret").await;
        let client =
            |secret: Option<&str>| RpcClient::new("127.0.0.1", port, secret.map(str::to_string));

        for secret in [Some("wrong"), None] {
            let status = client(secret).status().await;
            assert!(matches!(status, EngineStatus::AuthFailed(_)), "{status:?}");
        }
        let right = client(Some("right-secret"));
        assert_eq!(right.status().await, EngineStatus::Running);
        let error = right.call("risuko.noSuchMethod", vec![]).await;
        assert!(error.unwrap_err().to_string().contains("Method not found"));
        server.stop().await;
    }
}
