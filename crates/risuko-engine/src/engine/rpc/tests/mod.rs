mod files;
mod methods;
mod options;
mod paths;
mod pbh;
mod soulseek;
mod transport;
mod websites;

use std::sync::Arc;

use serde_json::{json, Map, Value};
use tempfile::TempDir;

use super::protocol::{self, INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND};
use super::{Listener, RpcServer, RpcState, ALLOW_ORIGIN_ALL_KEY};
use crate::engine::events::EventBroadcaster;
use crate::engine::manager::TaskManager;
use crate::engine::rpc_paths::ALLOW_ANY_DIR_KEY;

async fn make_rpc_state(secret: &str) -> (RpcState, TempDir) {
    let events = EventBroadcaster::default();
    let config_dir = TempDir::new().unwrap();
    let mut system = serde_json::Map::new();
    system.insert(
        "dir".into(),
        json!(config_dir
            .path()
            .join("downloads")
            .to_string_lossy()
            .to_string()),
    );
    system.insert("bt-enable-upnp".into(), json!(false));
    system.insert("bt-enable-lsd".into(), json!(false));
    let options =
        crate::engine::options::EngineOptions::from_config(&system, &serde_json::Map::new());
    let manager = Arc::new(
        TaskManager::new(config_dir.path(), options, events.clone())
            .await
            .unwrap(),
    );
    let (shutdown_requests, _) = tokio::sync::mpsc::channel(1);

    (
        RpcState {
            manager,
            events,
            secret: secret.to_string(),
            session_id: "test-session".to_string(),
            bind_host: "127.0.0.1".to_string(),
            allow_origin_all: false,
            from_website: false,
            shutdown_requests,
            listener: Listener::Standard,
        },
        config_dir,
    )
}

fn authed_call(method: &str, params: Vec<Value>) -> Value {
    let mut all = vec![json!("token:secret")];
    all.extend(params);
    json!({
        "jsonrpc": "2.0",
        "id": "1",
        "method": method,
        "params": all
    })
}

async fn answered(state: &RpcState, message: Value) -> Value {
    let answer = protocol::answer(state, Ok(message)).await.unwrap();
    serde_json::to_value(answer).unwrap()
}

async fn call(state: &RpcState, method: &str, params: Vec<Value>) -> Value {
    answered(state, authed_call(method, params)).await
}

fn text(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}

fn refused(response: &Value) -> bool {
    response["error"]["code"] == INVALID_PARAMS
}

fn error_message(response: &Value) -> String {
    response["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

async fn task_count(state: &RpcState) -> usize {
    [
        state.manager.tell_active(&[]).await,
        state.manager.tell_waiting(0, 100, &[]).await,
        state.manager.tell_stopped(0, 100, &[]).await,
    ]
    .iter()
    .map(|list| list.as_array().map_or(0, Vec::len))
    .sum()
}

async fn allow_any_dir(state: &RpcState) {
    let mut opts = Map::new();
    opts.insert(ALLOW_ANY_DIR_KEY.into(), json!(true));
    state.manager.change_global_option(opts).await;
}

async fn add_paused(state: &RpcState, mut options: Value) -> Value {
    options["pause"] = json!("true");
    call(
        state,
        "aria2.addUri",
        vec![json!(["http://127.0.0.1:1/a.bin"]), options],
    )
    .await
}
