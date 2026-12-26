mod auth;
mod guard;
mod http;
mod methods;
mod pbh;
mod protocol;
mod redact;
mod socket;
mod ws;

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;
use tokio_util::sync::{CancellationToken, DropGuard};

use super::events::EventBroadcaster;
use super::manager::TaskManager;
use super::options::{json_bool, EngineOptions, PbhRpcConfig};

pub const ALLOW_ORIGIN_ALL_KEY: &str = "rpc-allow-origin-all";
const MAX_CONNECTIONS: usize = 512;
// Without it an idle or silent client keeps one of those places for ever
const HEADER_TIMEOUT: Duration = Duration::from_secs(60);
const ACCEPT_RETRY_PAUSE: Duration = Duration::from_millis(200);
const OPEN_ADDRESS_NEEDS_SECRET: &str =
    "rpc-secret must be non-empty when rpc-host is not a loopback address";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Listener {
    Standard,
    PeerBanHelper,
}

#[derive(Clone)]
struct RpcState {
    manager: Arc<TaskManager>,
    events: EventBroadcaster,
    secret: String,
    session_id: String,
    bind_host: String,
    allow_origin_all: bool,
    from_website: bool,
    shutdown_requests: mpsc::Sender<()>,
    listener: Listener,
}

#[derive(Clone)]
struct Connection {
    stopped: CancellationToken,
    // Held by every task that still uses the socket
    _slot: Arc<OwnedSemaphorePermit>,
    is_loopback: bool,
}

pub fn is_loopback_host(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    trimmed
        .trim_matches(['[', ']'])
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

pub fn enabled_features() -> Vec<&'static str> {
    vec![
        "HTTP",
        "HTTPS",
        "FTP",
        "FTPS",
        "SFTP",
        "BitTorrent",
        "eD2K",
        "Gnutella",
        "ADC",
        "Soulseek",
        "Usenet",
        "HLS",
        "JSON-RPC",
    ]
}

pub struct RpcServer {
    host: String,
    port: u16,
    secret: String,
    session_id: String,
    manager: Arc<TaskManager>,
    events: EventBroadcaster,
    shutdown_requests: mpsc::Sender<()>,
    listener: Listener,
    running: Option<(DropGuard, JoinHandle<()>)>,
}

impl RpcServer {
    pub fn new(
        host: String,
        port: u16,
        secret: String,
        manager: Arc<TaskManager>,
        events: EventBroadcaster,
        shutdown_requests: mpsc::Sender<()>,
    ) -> Self {
        Self {
            host,
            port,
            secret,
            session_id: risuko_util::format_uuid_v4_simple(rand::random()),
            manager,
            events,
            shutdown_requests,
            listener: Listener::Standard,
            running: None,
        }
    }

    pub async fn start(&mut self) -> Result<(), String> {
        let needs_loopback = self.secret.trim().is_empty();
        if needs_loopback && !is_loopback_host(&self.host) {
            return Err(OPEN_ADDRESS_NEEDS_SECRET.to_string());
        }
        let allow_origin_all = self.secret.is_empty()
            && self.listener == Listener::Standard
            && self
                .manager
                .get_global_option()
                .await
                .get(ALLOW_ORIGIN_ALL_KEY)
                .and_then(json_bool)
                .unwrap_or(false);

        let socket = TcpListener::bind((self.host.as_str(), self.port))
            .await
            .map_err(|e| {
                format!(
                    "Failed to resolve or bind RPC address {}:{}: {e}",
                    self.host, self.port
                )
            })?;
        let address = socket
            .local_addr()
            .map_err(|e| format!("Failed to inspect bound RPC address: {e}"))?;
        if needs_loopback && !address.ip().to_canonical().is_loopback() {
            return Err(OPEN_ADDRESS_NEEDS_SECRET.to_string());
        }
        tracing::info!("RPC server listening on {address}");

        let state = RpcState {
            manager: self.manager.clone(),
            events: self.events.clone(),
            secret: self.secret.clone(),
            session_id: self.session_id.clone(),
            bind_host: self.host.clone(),
            allow_origin_all,
            from_website: false,
            shutdown_requests: self.shutdown_requests.clone(),
            listener: self.listener,
        };
        let stopped = CancellationToken::new();
        let task = tokio::spawn(accept_connections(socket, state, stopped.clone()));
        self.running = Some((stopped.drop_guard(), task));
        Ok(())
    }

    pub async fn stop(&mut self) {
        let Some((guard, task)) = self.running.take() else {
            return;
        };
        drop(guard);
        if let Err(e) = task.await {
            tracing::error!("RPC accept task failed: {e}");
        }
    }
}

async fn accept_connections(socket: TcpListener, state: RpcState, stopped: CancellationToken) {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let serve = async {
        while let Ok(slot) = slots.clone().acquire_owned().await {
            let (stream, peer) = match socket.accept().await {
                Ok(accepted) => accepted,
                Err(e) => {
                    // Out of file descriptors, accept fails again at once
                    tracing::debug!("RPC accept failed: {e}");
                    tokio::time::sleep(ACCEPT_RETRY_PAUSE).await;
                    continue;
                }
            };
            let _ = stream.set_nodelay(true);
            let connection = Connection {
                stopped: stopped.clone(),
                _slot: Arc::new(slot),
                is_loopback: peer.ip().to_canonical().is_loopback()
                    && stream
                        .local_addr()
                        .is_ok_and(|a| a.ip().to_canonical().is_loopback()),
            };
            tokio::spawn(serve_connection(stream, state.clone(), connection));
        }
    };
    tokio::select! {
        biased;
        _ = stopped.cancelled() => {}
        _ = serve => {}
    }
}

async fn serve_connection(stream: TcpStream, state: RpcState, connection: Connection) {
    let stopped = connection.stopped.clone();
    let service = service_fn(move |request: hyper::Request<Incoming>| {
        let state = state.clone();
        let connection = connection.clone();
        async move { Ok::<_, std::convert::Infallible>(http::handle(state, &connection, request).await) }
    });
    let serving = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades();
    tokio::select! {
        biased;
        _ = stopped.cancelled() => {}
        _ = serving => {}
    }
}

pub(crate) struct RpcEndpoints {
    host: String,
    port: u16,
    secret: String,
    pbh: Option<PbhRpcConfig>,
}

impl RpcEndpoints {
    pub(crate) fn from_options(options: &EngineOptions) -> Result<Self, String> {
        let port = options.rpc_listen_port();
        Ok(Self {
            host: options.rpc_host(),
            port,
            secret: options.rpc_secret(),
            pbh: options.pbh_rpc_config(port)?,
        })
    }
}

pub(crate) struct RpcListeners {
    main: RpcServer,
    pbh: Option<RpcServer>,
}

impl RpcListeners {
    pub(crate) async fn start(
        endpoints: RpcEndpoints,
        manager: &Arc<TaskManager>,
        events: &EventBroadcaster,
    ) -> Result<(Self, mpsc::Receiver<()>), String> {
        let (requests, shutdown_requests) = mpsc::channel(1);
        let server = |port, secret| {
            RpcServer::new(
                endpoints.host.clone(),
                port,
                secret,
                manager.clone(),
                events.clone(),
                requests.clone(),
            )
        };
        let mut main = server(endpoints.port, endpoints.secret);
        main.start()
            .await
            .map_err(|e| format!("Failed to start RPC server: {e}"))?;
        let mut pbh = None;
        if let Some(config) = endpoints.pbh {
            let mut listener = server(config.port, config.secret);
            listener.listener = Listener::PeerBanHelper;
            if let Err(e) = listener.start().await {
                main.stop().await;
                return Err(format!("Failed to start PeerBanHelper RPC server: {e}"));
            }
            tracing::info!(
                "PeerBanHelper Aria2Next RPC listening on port {}",
                config.port
            );
            pbh = Some(listener);
        }
        Ok((Self { main, pbh }, shutdown_requests))
    }

    pub(crate) async fn stop(mut self) {
        self.main.stop().await;
        if let Some(mut pbh) = self.pbh {
            pbh.stop().await;
        }
    }
}
