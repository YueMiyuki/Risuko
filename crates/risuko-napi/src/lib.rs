use std::path::PathBuf;
use std::sync::Arc;

use napi::bindgen_prelude::*;
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi_derive::napi;
use serde_json::{Map, Value};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use risuko_engine::engine::events::EngineEvent;
use risuko_engine::engine::manager::TaskManager;
use risuko_engine::engine::task::{Audience, TaskPatch};
use risuko_engine::standalone::{standalone_config_dir, StandaloneConfig, StandaloneEngine};

struct Running {
    engine: StandaloneEngine,
    events: Option<JoinHandle<()>>,
    shutdown_watch: JoinHandle<()>,
}

// Held while an engine starts or stops, so that two never use one config folder
static ENGINE: Mutex<Option<Running>> = Mutex::const_new(None);

#[napi(object)]
pub struct EngineConfig {
    /// Custom config directory (default: the legacy dev.risuko.app in the OS config dir when it exists, else app.risuko.Risuko)
    pub config_dir: Option<String>,
    /// RPC listen port
    pub rpc_port: Option<u16>,
    /// Whether to start the RPC server (default: true)
    pub enable_rpc: Option<bool>,
}

fn not_running() -> Error {
    Error::from_reason("Engine not running")
}

#[napi]
pub async fn start_engine(config: Option<EngineConfig>) -> Result<()> {
    let mut slot = ENGINE.lock().await;
    if slot.is_some() {
        return Err(Error::from_reason("Engine already running"));
    }
    let config = config.unwrap_or(EngineConfig {
        config_dir: None,
        rpc_port: None,
        enable_rpc: None,
    });
    let engine = StandaloneEngine::start(StandaloneConfig {
        config_dir: config
            .config_dir
            .map(PathBuf::from)
            .unwrap_or_else(standalone_config_dir),
        rpc_port: config.rpc_port,
        enable_rpc: config.enable_rpc.unwrap_or(true),
        require_download_dir: false,
        headless_policies: false,
    })
    .await
    .map_err(Error::from_reason)?;

    let signal = engine.shutdown_signal();
    let shutdown_watch = tokio::spawn(async move {
        signal.notified().await;
        let mut slot = ENGINE.lock().await;
        let own = |running: &mut Running| Arc::ptr_eq(&running.engine.shutdown_signal(), &signal);
        if let Some(running) = slot.take_if(own) {
            stop(running).await;
        }
    });
    *slot = Some(Running {
        engine,
        events: None,
        shutdown_watch,
    });
    Ok(())
}

#[napi]
pub async fn stop_engine() -> Result<()> {
    let mut slot = ENGINE.lock().await;
    let running = slot.take().ok_or_else(not_running)?;
    running.shutdown_watch.abort();
    stop(running).await;
    Ok(())
}

async fn stop(running: Running) {
    if let Some(events) = running.events {
        events.abort();
        // Until the task is gone its callback keeps Node alive
        let _ = events.await;
    }
    running.engine.stop().await;
}

async fn manager() -> Result<Arc<TaskManager>> {
    let slot = ENGINE.lock().await;
    let running = slot.as_ref().ok_or_else(not_running)?;
    Ok(running.engine.manager.clone())
}

fn object(value: Option<Value>) -> Map<String, Value> {
    match value {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

#[napi]
pub async fn add_uri(uris: Vec<String>, options: Option<Value>) -> Result<String> {
    let manager = manager().await?;
    let options = object(options);
    let added = match uris.as_slice() {
        [] => return Err(Error::from_reason("URI required")),
        [uri] => manager.add_link(uri, options).await,
        _ => manager.add_http_task(uris, options).await,
    };
    added.map_err(Error::from_reason)
}

#[napi]
pub async fn add_torrent(data: Buffer, options: Option<Value>) -> Result<String> {
    let manager = manager().await?;
    let added = manager
        .add_torrent_task(data.to_vec(), object(options))
        .await;
    added.map_err(Error::from_reason)
}

#[napi]
pub async fn add_magnet(uri: String, options: Option<Value>) -> Result<String> {
    let manager = manager().await?;
    let added = manager.add_magnet_task(&uri, object(options)).await;
    added.map_err(Error::from_reason)
}

#[napi(js_name = "addEd2k")]
pub async fn add_ed2k(uri: String, options: Option<Value>) -> Result<String> {
    let manager = manager().await?;
    let added = manager.add_ed2k_task(&uri, object(options)).await;
    added.map_err(Error::from_reason)
}

#[napi(js_name = "addM3u8")]
pub async fn add_m3u8(uri: String, options: Option<Value>) -> Result<String> {
    let manager = manager().await?;
    let added = manager.add_m3u8_task(&uri, object(options)).await;
    added.map_err(Error::from_reason)
}

#[napi]
pub async fn add_ftp(uri: String, options: Option<Value>) -> Result<String> {
    let manager = manager().await?;
    let added = manager.add_ftp_task(&uri, object(options)).await;
    added.map_err(Error::from_reason)
}

#[napi]
pub async fn pause(gid: String) -> Result<()> {
    let done = manager().await?.pause(&gid).await;
    done.map_err(Error::from_reason)
}

#[napi]
pub async fn unpause(gid: String) -> Result<()> {
    let done = manager().await?.unpause(&gid).await;
    done.map_err(Error::from_reason)
}

#[napi]
pub async fn remove(gid: String) -> Result<()> {
    let done = manager().await?.remove(&gid).await;
    done.map_err(Error::from_reason)
}

#[napi]
pub async fn remove_download_result(gid: String) -> Result<()> {
    let done = manager().await?.remove_download_result(&gid).await;
    done.map_err(Error::from_reason)
}

#[napi]
pub async fn pause_all() -> Result<()> {
    manager().await?.pause_all().await;
    Ok(())
}

#[napi]
pub async fn unpause_all() -> Result<()> {
    manager().await?.unpause_all().await;
    Ok(())
}

#[napi]
pub async fn purge_download_result() -> Result<()> {
    manager().await?.purge_download_result().await;
    Ok(())
}

#[napi]
pub async fn tell_status(gid: String, keys: Option<Vec<String>>) -> Result<Value> {
    let keys = keys.unwrap_or_default();
    let status = manager().await?.tell_status(&gid, &keys).await;
    status.map_err(Error::from_reason)
}

#[napi]
pub async fn tell_active(keys: Option<Vec<String>>) -> Result<Value> {
    let keys = keys.unwrap_or_default();
    Ok(manager().await?.tell_active(&keys).await)
}

#[napi]
pub async fn tell_waiting(offset: i32, num: u32, keys: Option<Vec<String>>) -> Result<Value> {
    let (offset, num, keys) = (i64::from(offset), num as usize, keys.unwrap_or_default());
    Ok(manager().await?.tell_waiting(offset, num, &keys).await)
}

#[napi]
pub async fn tell_stopped(offset: i32, num: u32, keys: Option<Vec<String>>) -> Result<Value> {
    let (offset, num, keys) = (i64::from(offset), num as usize, keys.unwrap_or_default());
    Ok(manager().await?.tell_stopped(offset, num, &keys).await)
}

#[napi]
pub async fn get_global_stat() -> Result<Value> {
    Ok(manager().await?.get_global_stat().await)
}

#[napi]
pub async fn get_global_option() -> Result<Value> {
    Ok(manager().await?.get_global_option().await)
}

#[napi]
pub async fn get_peers(gid: String) -> Result<Value> {
    Ok(manager().await?.get_peers(&gid).await)
}

#[napi]
pub async fn get_files(gid: String) -> Result<Value> {
    let found = manager().await?.get_files(&gid, Audience::App).await;
    found.map_err(Error::from_reason)
}

#[napi]
pub async fn get_uris(gid: String) -> Result<Value> {
    let found = manager().await?.get_uris(&gid, Audience::App).await;
    found.map_err(Error::from_reason)
}

#[napi]
pub async fn get_option(gid: String) -> Result<Value> {
    let found = manager().await?.get_option(&gid).await;
    found.map_err(Error::from_reason)
}

#[napi]
pub async fn change_option(gid: String, options: Value) -> Result<()> {
    let manager = manager().await?;
    let changed = manager.change_option(&gid, object(Some(options))).await;
    changed.map_err(Error::from_reason)
}

#[napi]
pub async fn change_global_option(options: Value) -> Result<()> {
    let manager = manager().await?;
    manager.change_global_option(object(Some(options))).await;
    Ok(())
}

#[napi]
pub async fn update_task(gid: String, patch: Value) -> Result<Value> {
    let manager = manager().await?;
    let patch: TaskPatch = serde_json::from_value(patch)
        .map_err(|e| Error::from_reason(format!("Invalid task patch: {e}")))?;
    let outcome = manager.update_task(&gid, patch).await;
    let outcome = outcome.map_err(Error::from_reason)?;
    serde_json::to_value(outcome).map_err(|e| Error::from_reason(e.to_string()))
}

#[napi]
pub async fn save_session() -> Result<()> {
    let saved = manager().await?.save_session().await;
    saved.map_err(Error::from_reason)
}

type EventCallback = ThreadsafeFunction<
    FnArgs<(String, String)>,
    Unknown<'static>,
    FnArgs<(String, String)>,
    Status,
    false,
>;

/// Subscribe to engine events; the callback receives (eventName, gid). A later call replaces it
#[napi(ts_args_type = "callback: (eventName: string, gid: string) => void")]
pub async fn on_event(callback: EventCallback) -> Result<()> {
    let mut slot = ENGINE.lock().await;
    let running = slot.as_mut().ok_or_else(not_running)?;
    let mut events = running.engine.events.subscribe();
    let forwarding = tokio::spawn(async move {
        loop {
            let event: EngineEvent = match events.recv().await {
                Ok(event) => event,
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            };
            if let Some(name) = event.method_name() {
                let args = (name.to_string(), event.gid().to_string());
                callback.call(args.into(), ThreadsafeFunctionCallMode::NonBlocking);
            }
        }
    });
    if let Some(previous) = running.events.replace(forwarding) {
        previous.abort();
    }
    Ok(())
}
