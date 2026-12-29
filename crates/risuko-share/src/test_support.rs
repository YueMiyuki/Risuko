use crate::{FileMeta, ShareEnvelope, ShareEvent};
use iroh::Endpoint;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub(crate) fn meta(name: &str, size: u64) -> FileMeta {
    FileMeta {
        name: name.to_string(),
        size,
    }
}

pub(crate) async fn direct_addr(endpoint: &Endpoint) -> iroh::EndpointAddr {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let addr = endpoint.addr();
            if addr.ip_addrs().next().is_some() {
                return addr;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("endpoint never reported a direct address")
}

pub(crate) async fn wait_for_outcome(
    events: &mut tokio::sync::mpsc::UnboundedReceiver<ShareEnvelope>,
    id: &str,
) -> ShareEvent {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let envelope = events.recv().await.expect("event channel closed");
            if envelope.id == id
                && matches!(
                    envelope.event,
                    ShareEvent::Completed | ShareEvent::Error { .. }
                )
            {
                return envelope.event;
            }
        }
    })
    .await
    .expect("receive did not finish")
}

pub(crate) async fn wait_until_gone(path: &Path) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while tokio::fs::try_exists(path).await.unwrap_or(true) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{path:?} was not removed"));
}

pub(crate) fn files_under(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                dirs.push(entry.path());
            } else {
                files.push(entry.path().strip_prefix(root).unwrap().to_path_buf());
            }
        }
    }
    files.sort();
    files
}
