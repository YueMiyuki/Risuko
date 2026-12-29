use serde_json::{json, Map, Value};

use super::methods::{Call, METHODS};
use super::protocol::RpcError;

const PRODUCT: &str = "aria2-next";
const VERSION: &str = "1.37.0";

// system.listMethods answers in this order
const CALLS: [Call; 10] = [
    Call::GetVersion,
    Call::TellActive,
    Call::TellWaiting,
    Call::TellStopped,
    Call::GetPeers,
    Call::SetBtPeerBlocklist,
    Call::GetGlobalOption,
    Call::ChangeGlobalOption,
    Call::GetGlobalStat,
    Call::ListMethods,
];
pub(super) const READABLE_OPTIONS: [&str; 5] = [
    "max-download-limit",
    "max-upload-limit",
    "listen-port",
    "max-overall-upload-limit",
    "max-overall-download-limit",
];
const WRITABLE_OPTIONS: [&str; 3] = [
    "max-overall-upload-limit",
    "max-overall-download-limit",
    "listen-port",
];

pub(super) fn serves(call: Call) -> bool {
    CALLS.contains(&call)
}

pub(super) fn method_names() -> impl Iterator<Item = &'static str> {
    CALLS
        .iter()
        .filter_map(|call| METHODS.iter().find(|method| method.call == *call))
        .map(|method| method.name)
}

pub(super) fn version() -> Value {
    json!({
        "version": VERSION,
        "product": PRODUCT,
        "rpcVersion": "1",
        "enabledFeatures": super::enabled_features(),
    })
}

pub(super) fn readable_options(options: Value) -> Value {
    let Value::Object(mut map) = options else {
        return Value::Object(Map::new());
    };
    map.retain(|key, _| READABLE_OPTIONS.contains(&key.as_str()));
    Value::Object(map)
}

pub(super) fn check_writable(options: &Map<String, Value>) -> Result<(), RpcError> {
    match options
        .keys()
        .find(|key| !WRITABLE_OPTIONS.contains(&key.as_str()))
    {
        Some(key) => Err(RpcError::invalid_params(format!(
            "Option not allowed on this listener: {key}"
        ))),
        None => Ok(()),
    }
}

pub(super) fn stringify_peer_speeds(mut peers: Value) -> Value {
    for peer in peers.as_array_mut().into_iter().flatten() {
        for key in ["downloadSpeed", "uploadSpeed"] {
            let Some(speed) = peer.get_mut(key) else {
                continue;
            };
            if let Some(number) = speed.as_u64() {
                *speed = number.to_string().into();
            }
        }
    }
    peers
}
