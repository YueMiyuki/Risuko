use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::Path;

use risuko_util::sync::Mutex;

use super::table::{public_dht_endpoint, valid_routing_addr};
use super::Dht;
use crate::core::Id20;

#[cfg(test)]
mod tests;

const MAX_PERSISTED_ROUTES: usize = 4096;

impl Dht {
    pub async fn persist_routing_state(&self) {
        let Some(path) = self.routing_state_path.clone() else {
            return;
        };
        let routes = self.routing_snapshot();
        if routes.is_empty() {
            return;
        }
        let ids = self.persisted_ids();
        let log_path = path.clone();
        match tokio::task::spawn_blocking(move || save_routing_state_file(&path, &routes, &ids))
            .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                tracing::warn!(path = %log_path.display(), "failed to persist DHT routing state: {error}");
            }
            Err(error) => {
                tracing::warn!(path = %log_path.display(), "DHT routing state persistence task failed: {error}");
            }
        }
    }

    fn persisted_ids(&self) -> SavedIds {
        if self.proxy_datagram.is_some() {
            return self.saved_ids;
        }
        SavedIds {
            v4: Some(self.node_id(false)),
            v6: Some(self.node_id(true)),
        }
    }

    pub(super) fn persist_configured_routing_state(&self) {
        let Some(path) = self.routing_state_path.as_deref() else {
            return;
        };
        let routes = self.routing_snapshot();
        if routes.is_empty() {
            return;
        }
        if let Err(error) = save_routing_state_file(path, &routes, &self.persisted_ids()) {
            tracing::warn!(path = %path.display(), "failed to persist DHT routing state: {error}");
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SavedIds {
    pub(super) v4: Option<Id20>,
    pub(super) v6: Option<Id20>,
}

#[derive(Debug, Default)]
pub(super) struct RoutingState {
    pub(super) contacts: Vec<(Id20, SocketAddr)>,
    pub(super) ids: SavedIds,
}

const NODE_ID_V4_KEY: &str = "node-id4";
const NODE_ID_V6_KEY: &str = "node-id6";

pub(super) fn load_routing_state_file(path: &Path) -> std::io::Result<RoutingState> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(RoutingState::default())
        }
        Err(error) => return Err(error),
    };
    let mut state = RoutingState::default();
    let mut seen = HashSet::new();
    for line in text
        .lines()
        .skip_while(|line| *line == "risuko-dht-routing-v1")
    {
        let Some((id_hex, addr_text)) = line.split_once('\t') else {
            continue;
        };
        let slot = match id_hex {
            NODE_ID_V4_KEY => Some(&mut state.ids.v4),
            NODE_ID_V6_KEY => Some(&mut state.ids.v6),
            _ => None,
        };
        if let Some(slot) = slot {
            if let Ok(id) = addr_text.parse::<Id20>() {
                *slot = Some(id);
            }
            continue;
        }
        if state.contacts.len() >= MAX_PERSISTED_ROUTES {
            break;
        }
        let Ok(id_bytes) = hex::decode(id_hex) else {
            continue;
        };
        let Ok(id) = Id20::from_slice(&id_bytes) else {
            continue;
        };
        let Ok(addr) = addr_text.parse::<SocketAddr>() else {
            continue;
        };
        if public_dht_endpoint(addr) && seen.insert((id, addr)) {
            state.contacts.push((id, addr));
        }
    }
    Ok(state)
}

pub(super) fn save_routing_state_file(
    path: &Path,
    contacts: &[(Id20, SocketAddr)],
    ids: &SavedIds,
) -> std::io::Result<usize> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    let mut data = String::from("risuko-dht-routing-v1\n");
    for (key, id) in [(NODE_ID_V4_KEY, ids.v4), (NODE_ID_V6_KEY, ids.v6)] {
        if let Some(id) = id {
            data.push_str(key);
            data.push('\t');
            data.push_str(&id.to_hex());
            data.push('\n');
        }
    }
    let mut written = 0usize;
    let mut seen = HashSet::new();
    for (id, addr) in contacts {
        if written >= MAX_PERSISTED_ROUTES {
            break;
        }
        if valid_routing_addr(*addr) && seen.insert((*id, *addr)) {
            data.push_str(&id.to_hex());
            data.push('\t');
            data.push_str(&addr.to_string());
            data.push('\n');
            written += 1;
        }
    }
    static WRITE_LOCK: Mutex<()> = Mutex::new(());
    let _write = WRITE_LOCK.lock();
    let temporary = path.with_extension("tmp");
    {
        let mut file = std::fs::File::create(&temporary)?;
        use std::io::Write;
        file.write_all(data.as_bytes())?;
        risuko_util::sync_all(&file)?;
    }
    std::fs::rename(&temporary, path)?;
    Ok(written)
}
