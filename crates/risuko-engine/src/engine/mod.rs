pub(crate) mod boot_id;
pub mod cookie_store;
pub(crate) mod dns;
pub use risuko_ed2k as ed2k;
pub(crate) mod error_code;
pub mod events;
pub(crate) mod falloc;
pub(crate) mod ftp;
pub(crate) mod hasher;
pub(crate) mod headless_policy;
pub mod http;
pub(crate) mod m3u8;
pub mod manager;
pub mod media;
pub(crate) mod metalink;
pub(crate) mod netrc;
pub mod options;
pub(crate) mod part_claim;
pub(crate) mod resume_meta;
pub mod routing;
pub mod rpc;
pub(crate) mod rpc_paths;
pub mod saved_login;
pub(crate) mod session;
pub mod speed_limiter;
pub(crate) mod ssh_auth;
pub(crate) mod ssh_known_hosts;
pub mod stats;
pub mod task;
pub mod torrent;
pub mod upload;
pub(crate) mod uri_selector;
pub mod usenet;
pub(crate) mod usenet_par2;
pub(crate) mod usenet_pipeline;
pub mod usenet_transport;
pub mod usenet_worker;
pub(crate) mod util;
pub(crate) mod ws;

pub(crate) mod adc;
pub(crate) mod archive_pipeline;
pub(crate) mod archive_safety;
mod blockcheck;
pub(crate) mod g2;
pub(crate) mod gnutella;

#[cfg(test)]
mod p2p_tests;

pub use headless_policy::{is_permanent_error, task_path_from_status};
pub use part_claim::is_part_claimed;
pub use session::SESSION_FILENAME;

pub const USER_AGENT: &str = concat!("Risuko/", env!("CARGO_PKG_VERSION"));

pub const CHUNK_META_SUFFIX: &str = ".chunks";
pub const RESUME_META_SUFFIX: &str = ".resume";

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio::sync::RwLock;

use crate::config::ConfigManager;
use crate::traits::EventSink;

use self::events::EventBroadcaster;
use self::manager::TaskManager;
use self::options::EngineOptions;
use self::rpc::{RpcCompatMode, RpcServer};
use self::upload::UploadSinkManager;

static ENGINE_INSTANCE: std::sync::LazyLock<Mutex<Option<EngineInstance>>> =
    std::sync::LazyLock::new(|| Mutex::new(None));

static USENET_CREDENTIAL_RESOLVER: std::sync::LazyLock<
    RwLock<Option<std::sync::Arc<dyn usenet::UsenetCredentialResolver>>>,
> = std::sync::LazyLock::new(|| RwLock::new(None));

pub async fn set_usenet_credential_resolver(
    resolver: std::sync::Arc<dyn usenet::UsenetCredentialResolver>,
) {
    *USENET_CREDENTIAL_RESOLVER.write().await = Some(resolver);
}

pub(crate) async fn set_file_usenet_credential_resolver(config_dir: impl Into<PathBuf>) {
    set_usenet_credential_resolver(Arc::new(FileUsenetCredentialResolver::new(config_dir))).await;
}

async fn ensure_file_usenet_credential_resolver(config_dir: impl Into<PathBuf>) {
    let mut guard = USENET_CREDENTIAL_RESOLVER.write().await;
    if guard.is_none() {
        *guard = Some(Arc::new(FileUsenetCredentialResolver::new(config_dir)));
    }
}

pub fn usenet_credential_fallback_path(config_dir: &Path) -> PathBuf {
    config_dir.join("usenet-credentials.json")
}

pub struct FileUsenetCredentialResolver {
    path: PathBuf,
}

impl FileUsenetCredentialResolver {
    pub fn new(config_dir: impl Into<PathBuf>) -> Self {
        Self {
            path: usenet_credential_fallback_path(&config_dir.into()),
        }
    }
}

impl usenet::UsenetCredentialResolver for FileUsenetCredentialResolver {
    fn resolve<'a>(&'a self, profile_id: &'a str) -> usenet::ResolveFuture<'a> {
        Box::pin(async move {
            let path = self.path.clone();
            let text = match tokio::task::spawn_blocking(move || std::fs::read_to_string(path))
                .await
                .map_err(|error| format!("Failed to read Usenet credentials: {error}"))?
            {
                Ok(text) => text,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(format!("Failed to read Usenet credentials: {error}")),
            };
            let root: serde_json::Value = serde_json::from_str(&text)
                .map_err(|error| format!("Failed to parse Usenet credentials: {error}"))?;
            let Some(entry) = root.get(profile_id).and_then(serde_json::Value::as_object) else {
                return Ok(None);
            };
            let username = entry
                .get("username")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            let password = entry
                .get("password")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            if username.is_none() && password.is_none() {
                Ok(None)
            } else {
                Ok(Some(usenet::UsenetCredentials { username, password }))
            }
        })
    }
}

pub(crate) struct EmptyUsenetCredentialResolver;

impl usenet::UsenetCredentialResolver for EmptyUsenetCredentialResolver {
    fn resolve<'a>(&'a self, _profile_id: &'a str) -> usenet::ResolveFuture<'a> {
        Box::pin(async { Ok(None) })
    }
}

pub async fn usenet_credential_resolver() -> std::sync::Arc<dyn usenet::UsenetCredentialResolver> {
    USENET_CREDENTIAL_RESOLVER
        .read()
        .await
        .clone()
        .unwrap_or_else(|| std::sync::Arc::new(EmptyUsenetCredentialResolver))
}

// A stopping engine is off the instance before its last events are sent, so they name the engine they come from here
static EVENT_MANAGER: risuko_util::sync::Mutex<std::sync::Weak<TaskManager>> =
    risuko_util::sync::Mutex::new(std::sync::Weak::new());

pub fn manager_of_events() -> Option<Arc<TaskManager>> {
    EVENT_MANAGER.lock().upgrade()
}

static ENGINE_STARTED_AT: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

static STARTUP_SNAPSHOT: std::sync::Mutex<
    Option<std::collections::HashMap<String, serde_json::Value>>,
> = std::sync::Mutex::new(None);

pub fn engine_uptime() -> Option<Duration> {
    ENGINE_STARTED_AT
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|t| Instant::now().duration_since(*t)))
}

pub fn startup_snapshot() -> Option<std::collections::HashMap<String, serde_json::Value>> {
    STARTUP_SNAPSHOT.lock().ok().and_then(|g| g.clone())
}

struct EngineInstance {
    manager: Arc<TaskManager>,
    rpc_server: RpcServer,
    pbh_rpc_server: Option<RpcServer>,
    progress_task: tokio::task::JoinHandle<()>,
    auto_save_task: tokio::task::JoinHandle<()>,
    event_bridge_task: tokio::task::JoinHandle<()>,
    event_bridge_closing: tokio_util::sync::CancellationToken,
    event_bridge_stop: tokio_util::sync::CancellationToken,
    task_list_task: tokio::task::JoinHandle<()>,
}

pub(crate) fn spawn_maintenance_loops(
    manager: &Arc<TaskManager>,
) -> (tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>) {
    let mgr_for_progress = manager.clone();
    let progress_task = tokio::spawn(async move {
        loop {
            let notified = mgr_for_progress.task_mutation_notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !mgr_for_progress.has_progress_work().await {
                notified.await;
                continue;
            }
            let tick = tokio::time::sleep(Duration::from_secs(1));
            tokio::pin!(tick);
            loop {
                tokio::select! {
                    _ = &mut tick => break,
                    _ = mgr_for_progress.wait_for_torrent_change() => break,
                    _ = mgr_for_progress.wait_for_free_slot() => {
                        mgr_for_progress.reconcile_active_set().await;
                    }
                }
            }
            let mgr = mgr_for_progress.clone();
            if let Err(e) = tokio::spawn(async move { mgr.update_progress().await }).await {
                tracing::error!("Progress update panicked: {}", e);
            }
        }
    });

    const EVENT_SAVE_SPACING: Duration = Duration::from_secs(1);
    const EVENT_SAVE_GATHER: Duration = Duration::from_millis(20);
    const FLUSH_LOOK: Duration = Duration::from_secs(1);
    const CHECKPOINT: Duration = Duration::from_secs(30);
    let mgr_for_save = manager.clone();
    let mut events = mgr_for_save.subscribe_events();
    let auto_save_task = tokio::spawn(async move {
        let mut events_open = true;
        let mut flush_owed = false;
        let mut checkpoint: Option<tokio::time::Instant> = None;
        let mut last_save: Option<tokio::time::Instant> = None;
        let save_delay = |last_save: Option<tokio::time::Instant>| {
            last_save.map_or(EVENT_SAVE_GATHER, |at| {
                EVENT_SAVE_SPACING
                    .saturating_sub(at.elapsed())
                    .max(EVENT_SAVE_GATHER)
            })
        };
        loop {
            let notified = mgr_for_save.task_mutation_notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let idle =
                !mgr_for_save.has_unsaved_session() && !mgr_for_save.has_progress_work().await;
            let mut for_flush = false;
            if idle {
                checkpoint = None;
                tokio::select! {
                    _ = mgr_for_save.wait_for_save_request() => {
                        tokio::time::sleep(save_delay(last_save)).await;
                    }
                    _ = tokio::time::sleep(FLUSH_LOOK), if flush_owed => for_flush = true,
                    _ = mgr_for_save.wait_for_session_write() => {
                        flush_owed = true;
                        continue;
                    }
                    _ = notified => {
                        continue;
                    }
                    received = events.recv(), if events_open => {
                        if let Err(tokio::sync::broadcast::error::RecvError::Closed) = received {
                            events_open = false;
                            continue;
                        }
                        tokio::time::sleep(save_delay(last_save)).await;
                        while events.try_recv().is_ok() {}
                    }
                }
            } else {
                // Kept across the flush looks, which would otherwise put the checkpoint off for as long as they go on
                let due =
                    *checkpoint.get_or_insert_with(|| tokio::time::Instant::now() + CHECKPOINT);
                tokio::select! {
                    _ = tokio::time::sleep_until(due) => checkpoint = None,
                    _ = tokio::time::sleep(FLUSH_LOOK), if flush_owed => for_flush = true,
                    _ = mgr_for_save.wait_for_session_write() => {
                        flush_owed = true;
                        continue;
                    }
                    _ = mgr_for_save.wait_for_save_request() => {
                        tokio::time::sleep(save_delay(last_save)).await;
                    }
                    received = events.recv(), if events_open => {
                        if let Err(tokio::sync::broadcast::error::RecvError::Closed) = received {
                            events_open = false;
                            continue;
                        }
                        tokio::time::sleep(save_delay(last_save)).await;
                        while events.try_recv().is_ok() {}
                    }
                }
            }
            // Asked before the failures are read, so a flush that fails in between gets another look
            flush_owed = mgr_for_save.owes_flush();
            let failed = mgr_for_save.fail_unflushed_downloads().await;
            if !mgr_for_save.has_unsaved_session() || (for_flush && !failed) {
                continue;
            }
            let mgr = mgr_for_save.clone();
            checkpoint = None;
            last_save = Some(tokio::time::Instant::now());
            match tokio::spawn(async move { mgr.save_session().await }).await {
                Ok(Err(e)) => tracing::warn!("Auto-save session failed: {}", e),
                Err(e) => tracing::error!("Auto-save session panicked: {}", e),
                Ok(Ok(_)) => {}
            }
        }
    });

    (progress_task, auto_save_task)
}

pub(crate) fn spawn_task_list_notifier(
    manager: &Arc<TaskManager>,
    sink: Arc<dyn EventSink>,
) -> tokio::task::JoinHandle<()> {
    const TASK_LIST_EVENT_GAP: Duration = Duration::from_secs(1);
    let manager = manager.clone();
    tokio::spawn(async move {
        loop {
            manager.wait_for_task_list_change().await;
            sink.emit("engine:task-list-changed", serde_json::json!({}));
            tokio::time::sleep(TASK_LIST_EVENT_GAP).await;
        }
    })
}

fn upload_trigger(event: &events::EngineEvent) -> Option<bool> {
    match event {
        events::EngineEvent::BtDownloadComplete { seeding: true, .. } => Some(true),
        events::EngineEvent::DownloadComplete { seeded: false, .. } => Some(false),
        _ => None,
    }
}

pub async fn start_engine(
    config: &ConfigManager,
    event_sink: Arc<dyn EventSink>,
    upload_sinks: Option<Arc<UploadSinkManager>>,
) -> Result<(), Box<dyn std::error::Error>> {
    {
        let guard = ENGINE_INSTANCE.lock().await;
        if guard.is_some() {
            tracing::info!("Engine already running");
            return Ok(());
        }
    }

    let config_dir = config.config_dir().to_path_buf();
    ensure_file_usenet_credential_resolver(config_dir.clone()).await;
    saved_login::set_sinks(upload_sinks.clone());
    let system = config.get_system_config();
    let user = config.get_user_config();
    let options = EngineOptions::from_config(system, user);

    std::fs::create_dir_all(&config_dir)?;

    let dir = options.dir();
    if !dir.is_empty() {
        std::fs::create_dir_all(&dir).ok();
    }

    let events = EventBroadcaster::default();
    let rpc_host = options.rpc_host();
    let rpc_port = options.rpc_listen_port();
    let rpc_secret = options.rpc_secret();
    let pbh_config = options.pbh_rpc_config(rpc_port)?;

    tracing::info!("Starting Risuko engine (in-process)");

    let manager = Arc::new(
        TaskManager::new(&config_dir, options, events.clone())
            .await
            .map_err(|e| format!("Failed to create task manager: {}", e))?,
    );

    let (rpc_shutdown_tx, mut rpc_shutdown_rx) = tokio::sync::mpsc::channel::<()>(1);

    let mut rpc_server = RpcServer::new(
        rpc_host.clone(),
        rpc_port,
        rpc_secret,
        manager.clone(),
        events.clone(),
        rpc_shutdown_tx.clone(),
    );
    if let Err(e) = rpc_server.start().await {
        manager.shutdown().await;
        return Err(format!("Failed to start RPC server: {e}").into());
    }

    let pbh_rpc_server = if let Some(pbh) = pbh_config {
        let pbh_listen_port = pbh.port;
        let mut server = RpcServer::new_with_compat(
            rpc_host,
            pbh.port,
            pbh.secret,
            manager.clone(),
            events.clone(),
            rpc_shutdown_tx,
            RpcCompatMode::Aria2Next,
        );
        if let Err(e) = server.start().await {
            rpc_server.stop();
            manager.shutdown().await;
            return Err(format!("Failed to start PeerBanHelper RPC server: {e}").into());
        }
        tracing::info!(
            "PeerBanHelper Aria2Next RPC listening on port {}",
            pbh_listen_port
        );
        Some(server)
    } else {
        drop(rpc_shutdown_tx);
        None
    };

    let (progress_task, auto_save_task) = spawn_maintenance_loops(&manager);
    let task_list_task = spawn_task_list_notifier(&manager, event_sink.clone());

    let sink = event_sink.clone();
    let mut event_rx = events.subscribe();
    let mgr_for_uploads = manager.clone();
    let upload_mgr = upload_sinks.clone();
    let event_bridge_closing = tokio_util::sync::CancellationToken::new();
    let event_bridge_stop = tokio_util::sync::CancellationToken::new();
    let (bridge_closing, bridge_stopped) =
        (event_bridge_closing.clone(), event_bridge_stop.clone());
    *EVENT_MANAGER.lock() = Arc::downgrade(&manager);
    let event_bridge_task = tokio::spawn(async move {
        use events::EngineEvent;
        loop {
            // Taken first, so the bridge stops only with nothing left to pass on
            let received = tokio::select! {
                biased;
                received = event_rx.recv() => received,
                () = bridge_stopped.cancelled() => break,
            };
            match received {
                // A stopping engine pauses what it was fetching, which is no news to whoever stops it
                Ok(event) if bridge_closing.is_cancelled() && !event.ends_a_download() => {}
                Ok(event) => {
                    let (name, gid) = match &event {
                        EngineEvent::DownloadStart { gid } => {
                            ("engine:download-start", gid.as_str())
                        }
                        EngineEvent::DownloadPause { gid } => {
                            ("engine:download-pause", gid.as_str())
                        }
                        EngineEvent::DownloadStop { gid } => ("engine:download-stop", gid.as_str()),
                        EngineEvent::DownloadComplete { gid, .. } => {
                            ("engine:download-complete", gid.as_str())
                        }
                        EngineEvent::DownloadError { gid } => {
                            ("engine:download-error", gid.as_str())
                        }
                        EngineEvent::BtDownloadComplete { gid, .. } => {
                            ("engine:bt-download-complete", gid.as_str())
                        }
                    };
                    sink.emit(name, event.params());

                    if let Some(seeding) = upload_trigger(&event) {
                        if let Some(uploads) = upload_mgr.clone() {
                            let mgr = mgr_for_uploads.clone();
                            let gid_owned = gid.to_string();
                            tokio::spawn(async move {
                                let Some((files, kind, override_id)) =
                                    mgr.files_for_upload(&gid_owned).await
                                else {
                                    return;
                                };
                                for f in files {
                                    uploads
                                        .enqueue_for_file(
                                            &gid_owned,
                                            f.local_path,
                                            f.remote_relative,
                                            f.category,
                                            &kind,
                                            override_id.clone(),
                                            seeding,
                                        )
                                        .await;
                                }
                            });
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!("Event bridge lagged by {} events", n);
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    break;
                }
            }
        }
    });

    let own_manager = Arc::downgrade(&manager);
    let instance = EngineInstance {
        manager,
        rpc_server,
        pbh_rpc_server,
        progress_task,
        auto_save_task,
        event_bridge_task,
        event_bridge_closing,
        event_bridge_stop,
        task_list_task,
    };

    *ENGINE_INSTANCE.lock().await = Some(instance);

    if let Ok(mut g) = STARTUP_SNAPSHOT.lock() {
        let mut snap = std::collections::HashMap::new();
        for key in crate::config::keys::startup_only_keys() {
            let v = user
                .get(key)
                .or_else(|| system.get(key))
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            snap.insert(key.clone(), v);
        }
        *g = Some(snap);
    }
    if let Ok(mut g) = ENGINE_STARTED_AT.lock() {
        *g = Some(Instant::now());
    }

    tokio::spawn(async move {
        if rpc_shutdown_rx.recv().await.is_some() {
            tracing::info!("Shutdown requested via RPC");
            stop_engine_if(|manager| own_manager.as_ptr() == Arc::as_ptr(manager)).await;
        }
    });

    tracing::info!("Risuko engine started on port {}", rpc_port);
    Ok(())
}

pub async fn stop_engine() -> Result<(), Box<dyn std::error::Error>> {
    stop_engine_if(|_| true).await;
    Ok(())
}

const BRIDGE_DRAIN: Duration = Duration::from_secs(2);

async fn stop_engine_if(is_target: impl Fn(&Arc<TaskManager>) -> bool) {
    let mut guard = ENGINE_INSTANCE.lock().await;
    if guard.as_ref().is_some_and(|i| !is_target(&i.manager)) {
        return;
    }
    let instance = guard.take();
    if let Ok(mut g) = ENGINE_STARTED_AT.lock() {
        *g = None;
    }
    if let Some(mut instance) = instance {
        instance.progress_task.abort();
        instance.auto_save_task.abort();
        // Every result is in and told before the bridge goes, or a download that ends meanwhile would be complete with nobody told
        instance.event_bridge_closing.cancel();
        instance.manager.quiesce().await;
        instance.manager.finish_flushing().await;
        instance.event_bridge_stop.cancel();
        let bridge = &mut instance.event_bridge_task;
        if tokio::time::timeout(BRIDGE_DRAIN, bridge).await.is_err() {
            instance.event_bridge_task.abort();
        }
        instance.task_list_task.abort();

        instance.rpc_server.stop();
        if let Some(mut pbh) = instance.pbh_rpc_server {
            pbh.stop();
        }

        instance.manager.shutdown().await;
    }
    drop(guard);

    tracing::info!("Risuko engine stopped");
}

pub async fn reload_p2p_profile(config: &ConfigManager) -> Result<(), Box<dyn std::error::Error>> {
    let Some(manager) = get_manager().await else {
        tracing::info!("Skipping P2P profile reload because the engine manager is unavailable");
        return Ok(());
    };
    let options = EngineOptions::from_config(config.get_system_config(), config.get_user_config());
    manager
        .reload_p2p_profile(options)
        .await
        .map_err(|error| error.into())
}

pub async fn get_manager() -> Option<Arc<TaskManager>> {
    let guard = ENGINE_INSTANCE.lock().await;
    guard.as_ref().map(|i| i.manager.clone())
}

#[cfg(test)]
mod credential_tests {
    use super::*;
    use crate::engine::usenet::UsenetCredentialResolver;
    use serde_json::json;
    use tempfile::TempDir;

    #[tokio::test]
    async fn file_resolver_reads_durable_credentials() {
        let dir = TempDir::new().unwrap();
        let path = usenet_credential_fallback_path(dir.path());
        std::fs::write(
            &path,
            serde_json::to_vec(&json!({
                "primary": { "username": "alice", "password": "secret" }
            }))
            .unwrap(),
        )
        .unwrap();

        let resolver = FileUsenetCredentialResolver::new(dir.path());
        let credentials = resolver.resolve("primary").await.unwrap().unwrap();
        assert_eq!(credentials.username.as_deref(), Some("alice"));
        assert_eq!(credentials.password.as_deref(), Some("secret"));
        assert!(resolver.resolve("missing").await.unwrap().is_none());
    }
}

// One engine runs in a process, so the tests that start it take turns
#[cfg(test)]
pub(crate) static ENGINE_TEST_LOCK: Mutex<()> = Mutex::const_new(());

#[cfg(test)]
mod tests {
    use super::events::EngineEvent;
    use super::{get_manager, start_engine, stop_engine, stop_engine_if, upload_trigger};
    use crate::config::ConfigManager;
    use crate::traits::NoopEventSink;
    use serde_json::json;
    use std::sync::Arc;

    #[tokio::test]
    async fn a_late_shutdown_leaves_the_replacement_engine_running() {
        let _alone = super::ENGINE_TEST_LOCK.lock().await;
        let dir = tempfile::TempDir::new().unwrap();
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let mut config = ConfigManager::with_dir(dir.path().to_path_buf()).unwrap();
        let settings = json!({
            "rpc-listen-port": port,
            "bt-enable-upnp": false,
            "bt-enable-lsd": false,
        });
        config
            .set_system_config_map(settings.as_object().unwrap())
            .unwrap();

        start_engine(&config, Arc::new(NoopEventSink), None)
            .await
            .unwrap();
        let first = get_manager().await.unwrap();
        stop_engine().await.unwrap();
        start_engine(&config, Arc::new(NoopEventSink), None)
            .await
            .unwrap();
        let second = get_manager().await.unwrap();

        stop_engine_if(|manager| Arc::ptr_eq(manager, &first)).await;
        assert!(get_manager().await.is_some());
        stop_engine_if(|manager| Arc::ptr_eq(manager, &second)).await;
        assert!(get_manager().await.is_none());
    }

    #[test]
    fn uploads_start_once_when_the_data_is_complete() {
        let gid = || "g".to_string();
        assert_eq!(
            upload_trigger(&EngineEvent::BtDownloadComplete {
                gid: gid(),
                seeding: true
            }),
            Some(true)
        );
        assert_eq!(
            upload_trigger(&EngineEvent::DownloadComplete {
                gid: gid(),
                seeded: false
            }),
            Some(false)
        );
        for event in [
            EngineEvent::DownloadComplete {
                gid: gid(),
                seeded: true,
            },
            EngineEvent::BtDownloadComplete {
                gid: gid(),
                seeding: false,
            },
            EngineEvent::DownloadPause { gid: gid() },
            EngineEvent::DownloadStop { gid: gid() },
            EngineEvent::DownloadError { gid: gid() },
            EngineEvent::DownloadStart { gid: gid() },
        ] {
            assert_eq!(upload_trigger(&event), None, "{event:?}");
        }
    }
}
