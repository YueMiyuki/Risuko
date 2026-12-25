use crate::{util::CancelSignal, PathKind, ShareEnvelope, ShareEvent};
use anyhow::{Context as _, Result};
use iroh::{
    endpoint::{presets, QuicTransportConfig, TransportAddrUsage, VarInt},
    Endpoint, EndpointId, RelayMode,
};
use iroh_blobs::api::Store;
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::mpsc::UnboundedSender;

const PATH_POLL_INTERVAL: Duration = Duration::from_millis(700);

pub(crate) const ONLINE_TIMEOUT: Duration = Duration::from_secs(6);

const WARMUP_TIMEOUT: Duration = Duration::from_secs(30);

const RECEIVE_WINDOW: u32 = 4 << 20;

#[cfg(not(test))]
fn endpoint_builder() -> iroh::endpoint::Builder {
    Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Default)
}

#[cfg(test)]
fn endpoint_builder() -> iroh::endpoint::Builder {
    Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .expect("loopback bind address")
}

pub(crate) async fn bind_endpoint() -> Result<Endpoint> {
    endpoint_builder()
        .bind()
        .await
        .context("failed to bind endpoint")
}

pub(crate) fn receive_endpoint_builder() -> iroh::endpoint::Builder {
    let transport = QuicTransportConfig::builder()
        .stream_receive_window(VarInt::from_u32(RECEIVE_WINDOW))
        .receive_window(VarInt::from_u32(RECEIVE_WINDOW * 2))
        .max_concurrent_bidi_streams(VarInt::from_u32(0))
        .max_concurrent_uni_streams(VarInt::from_u32(0))
        .build();
    endpoint_builder().transport_config(transport)
}

pub(crate) fn spawn_online_warmup(endpoint: Endpoint) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let _ = tokio::time::timeout(WARMUP_TIMEOUT, endpoint.online()).await;
    })
}

pub(crate) async fn shutdown_store(store: Store) {
    let _ = store.wait_idle().await;
    let _ = store.shutdown().await;
}

pub(crate) async fn remove_dir_all_retrying(path: &Path) {
    for attempt in 0..40 {
        match tokio::fs::remove_dir_all(path).await {
            Ok(()) => return,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return,
            Err(_) if attempt + 1 < 40 => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(_) => return,
        }
    }
}

pub(crate) async fn close_endpoint_task(
    cancel: &CancelSignal,
    endpoint_task: tokio::task::JoinHandle<Result<Endpoint>>,
) {
    cancel.cancel();
    if let Ok(Ok(endpoint)) = endpoint_task.await {
        endpoint.close().await;
    }
}

pub(crate) fn stale_dirs(data_dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(data_dir) else {
        return Vec::new();
    };
    read.flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            (name.starts_with("send-") || name.starts_with("recv-"))
                && entry.file_type().is_ok_and(|t| t.is_dir())
        })
        .map(|entry| entry.path())
        .collect()
}

pub(crate) fn spawn_path_poll(
    endpoint: Endpoint,
    remote: EndpointId,
    id: String,
    events: UnboundedSender<ShareEnvelope>,
    stop: Arc<AtomicBool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut last = PathKind::Unknown;
        loop {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if let Some(info) = endpoint.remote_info(remote).await {
                let kind = classify_path(&info);
                if kind != PathKind::Unknown && kind != last {
                    last = kind;
                    let _ = events.send(ShareEnvelope {
                        id: id.clone(),
                        event: ShareEvent::Path { path: kind },
                    });
                }
            }
            tokio::time::sleep(PATH_POLL_INTERVAL).await;
        }
    })
}

fn classify_path(info: &iroh::endpoint::RemoteInfo) -> PathKind {
    let mut direct = false;
    let mut relay = false;
    for addr in info.addrs() {
        if !matches!(addr.usage(), TransportAddrUsage::Active) {
            continue;
        }
        if addr.addr().is_ip() {
            direct = true;
        }
        if addr.addr().is_relay() {
            relay = true;
        }
    }
    match (direct, relay) {
        (true, true) => PathKind::Mixed,
        (true, false) => PathKind::Direct,
        (false, true) => PathKind::Relay,
        (false, false) => PathKind::Unknown,
    }
}

#[cfg(test)]
mod tests;
