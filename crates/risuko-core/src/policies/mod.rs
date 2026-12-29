use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use risuko_engine::config::ConfigManager;
use risuko_engine::engine::events::AppEvent;
use risuko_engine::engine::options::json_bool;
use risuko_engine::engine::policy::RetryQueue;
use risuko_engine::engine::stats::DownloadStatsManager;
use risuko_engine::engine::upload::UploadSinkManager;
use risuko_engine::traits::EventSink;
use serde_json::{Map, Value};
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use tokio::time::Instant;

use crate::preferences::record_history_directory;

mod approvals;
mod events;
mod low_speed;
mod recorder;
mod sample;
mod scripts;
mod shutdown;
mod traffic;
mod worker;

pub use approvals::ScriptPair;
pub use events::{CoreEvent, MissedTask, StatUpdate};
pub use recorder::Recorder;
#[cfg(test)]
pub(crate) use sample::Sample;
pub use scripts::Scripts;

const OWN_PAUSE_LASTS: Duration = Duration::from_secs(5);

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn number(settings: &Map<String, Value>, key: &str) -> Option<u64> {
    match settings.get(key)? {
        Value::String(text) => text.trim().parse().ok(),
        value => value.as_u64(),
    }
}

#[derive(Default)]
struct Marks {
    own_pauses: HashMap<String, Instant>,
    pausing_all: Option<Instant>,
    announced_seeders: HashSet<String>,
    skipped_hosts: HashSet<String>,
    retried_with_cookies: HashSet<String>,
}

pub struct Policies {
    pub recorder: Recorder,
    pub scripts: Scripts,
    config: Arc<Mutex<ConfigManager>>,
    uploads: OnceLock<Weak<UploadSinkManager>>,
    marks: Mutex<Marks>,
    retries: Mutex<RetryQueue>,
    shutdown: Mutex<Option<AbortHandle>>,
    listeners: Mutex<Vec<mpsc::UnboundedSender<CoreEvent>>>,
    inbox: mpsc::UnboundedSender<AppEvent>,
}

impl EventSink for Policies {
    fn emit(&self, event: AppEvent) {
        let _ = self.inbox.send(event);
    }
}

impl Policies {
    pub fn new(
        config: Arc<Mutex<ConfigManager>>,
        stats: Arc<DownloadStatsManager>,
        config_dir: &Path,
        runtime: &Handle,
    ) -> Arc<Self> {
        let (inbox, events) = mpsc::unbounded_channel();
        let policies = Arc::new(Self {
            recorder: Recorder::new(stats),
            scripts: Scripts::new(config_dir),
            config,
            uploads: OnceLock::new(),
            marks: Mutex::default(),
            retries: Mutex::default(),
            shutdown: Mutex::default(),
            listeners: Mutex::default(),
            inbox,
        });
        runtime.spawn(worker::run(Arc::downgrade(&policies), events));
        policies
    }

    pub(crate) fn watch_uploads(&self, uploads: &Arc<UploadSinkManager>) {
        let _ = self.uploads.set(Arc::downgrade(uploads));
    }

    async fn has_uploads(&self) -> bool {
        match self.uploads.get().and_then(Weak::upgrade) {
            Some(uploads) => uploads.has_pending_jobs().await,
            None => false,
        }
    }

    pub fn subscribe(&self) -> mpsc::UnboundedReceiver<CoreEvent> {
        let (listener, events) = mpsc::unbounded_channel();
        lock(&self.listeners).push(listener);
        events
    }

    pub fn tell(&self, event: CoreEvent) {
        lock(&self.listeners).retain(|listener| listener.send(event.clone()).is_ok());
    }

    // Looks at the tasks again and tells everybody that they changed
    pub(crate) fn refresh(&self) {
        self.emit(AppEvent::TaskListChanged);
    }

    fn user_config<R>(&self, read: impl FnOnce(&Map<String, Value>) -> R) -> R {
        read(lock(&self.config).get_user_config())
    }

    fn is_on(&self, key: &str, default: bool) -> bool {
        let setting = |user: &Map<String, Value>| user.get(key).and_then(json_bool);
        self.user_config(setting).unwrap_or(default)
    }

    fn remember_folder(&self, folder: &str) {
        const SETTING: &str = "history-directories";
        let mut config = lock(&self.config);
        let list = |key: &str| -> Vec<String> {
            let folders = config.get_user_config().get(key).and_then(Value::as_array);
            let folders = folders.into_iter().flatten().filter_map(Value::as_str);
            folders.map(String::from).collect()
        };
        let known = list(SETTING);
        let mut folders = known.clone();
        if !list("favorite-directories").iter().any(|f| f == folder) {
            record_history_directory(&mut folders, folder);
        }
        if folders == known {
            return;
        }
        let update = Map::from_iter([(SETTING.to_string(), folders.into())]);
        let _ = config.set_user_config_map(&update);
        drop(config);
        self.tell(CoreEvent::PreferencesChanged);
    }

    pub(crate) fn expect_pause(&self, gid: &str) {
        let until = Instant::now() + OWN_PAUSE_LASTS;
        lock(&self.marks).own_pauses.insert(gid.to_string(), until);
    }

    pub(crate) fn expect_pause_of_all(&self) {
        lock(&self.marks).pausing_all = Some(Instant::now() + OWN_PAUSE_LASTS);
    }

    fn is_own_pause(&self, gid: &str) -> bool {
        let now = Instant::now();
        let mut marks = lock(&self.marks);
        marks.own_pauses.retain(|_, until| *until >= now);
        let is_own = marks.own_pauses.remove(gid).is_some();
        is_own || marks.pausing_all.is_some_and(|until| until >= now)
    }

    pub fn skip_cloudflare_host(&self, host: &str) {
        let host = host.trim().to_ascii_lowercase();
        lock(&self.marks).skipped_hosts.insert(host);
    }

    pub(crate) fn mark_retried_with_cookies(&self, gid: &str) {
        let mut marks = lock(&self.marks);
        marks.retried_with_cookies.insert(gid.to_string());
    }

    pub fn forget_retry_with_cookies(&self, gid: &str) {
        lock(&self.marks).retried_with_cookies.remove(gid);
    }

    pub(crate) fn forget_seeding(&self, gid: &str) {
        lock(&self.marks).announced_seeders.remove(gid);
    }

    pub(crate) fn forget_retry(&self, gid: &str) {
        lock(&self.retries).forget(gid);
    }

    pub(crate) fn forget_all_retries(&self) {
        lock(&self.retries).clear();
    }

    pub fn pending_retries(&self) -> usize {
        lock(&self.retries).pending()
    }

    pub(crate) fn forget_task(&self, gid: &str) {
        self.recorder.forget(gid);
        self.forget_retry(gid);
        self.forget_seeding(gid);
        self.forget_retry_with_cookies(gid);
    }
}

#[cfg(test)]
mod tests;
