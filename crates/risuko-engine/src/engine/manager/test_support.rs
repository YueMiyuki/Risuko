use super::*;
use crate::engine::events::AppEvent;
use tokio::sync::RwLock;

pub(super) fn make_test_manager(tasks: Vec<DownloadTask>) -> TaskManager {
    let dir = tempfile::TempDir::new().unwrap();
    let session = SessionManager::new(dir.path());
    let options = EngineOptions::from_config(&Map::new(), &Map::new());
    let events = EventBroadcaster::new(16);
    let global_speed_limiter = Arc::new(SpeedLimiter::new(0));
    let cookie_store = Arc::new(CookieStore::new(dir.path()));
    let shared_options = Arc::new(RwLock::new(options));

    TaskManager {
        config_dir: dir.path().to_path_buf(),
        p2p_reload_lock: tokio::sync::Mutex::new(()),
        torrent_adds: Arc::default(),
        p2p_route_generation: Arc::new(AtomicU64::new(0)),
        torrent_resume_seq: AtomicU64::new(0),
        tasks: Arc::new(RevLock::new(tasks)),
        saved_rev: AtomicU64::new(u64::MAX),
        workers: Workers::default(),
        updating_tasks: Arc::new(risuko_util::sync::Mutex::new(HashSet::new())),
        stamp_attempts: Arc::new(risuko_util::sync::Mutex::new(HashSet::new())),
        torrent_upload_bases: risuko_util::sync::Mutex::new(HashMap::new()),
        torrent_ids: Arc::new(RwLock::new(HashMap::new())),
        pending_magnets: Arc::new(RwLock::new(HashMap::new())),
        retry_magnets: Arc::new(risuko_util::sync::Mutex::new(HashSet::new())),
        torrent_finished: Arc::new(tokio::sync::Notify::new()),
        options: shared_options.clone(),
        events,
        session: Arc::new(session),
        save_gate: Arc::new(tokio::sync::Mutex::new(())),
        save_requested: tokio::sync::Notify::new(),
        task_list_changed: tokio::sync::Notify::new(),
        shutting_down: std::sync::atomic::AtomicBool::new(false),
        torrent_engine: Arc::new(RwLock::new(None)),
        global_speed_limiter,
        global_upload_limiter: Arc::new(SpeedLimiter::new(0)),
        cookie_store,
        http_clients: Arc::default(),
        usenet_connection_capacity: Arc::new(ProviderConnectionCapacityRegistry::default()),
        kad_runtime: Arc::new(risuko_util::sync::RwLock::new(KadRuntime::Disabled {
            port: 4672,
        })),
        ed2k_shares: ShareRegistry::new(),
        ed2k_user_hash: [7; 16],
        ed2k_upload: risuko_util::sync::RwLock::new(UploadRuntime::Disabled),
        ed2k_port_mapper: Arc::new(risuko_util::sync::Mutex::new(None)),
        slsk: crate::engine::slsk::SlskRuntime::new(
            dir.path().to_path_buf(),
            Arc::new(SpeedLimiter::new(0)),
            shared_options,
        ),
    }
}

pub(super) async fn wait_for(what: &str, mut check: impl AsyncFnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !check().await {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub(super) fn usenet_task_with_segments(gid: &str, status: TaskStatus) -> DownloadTask {
    let file = |name: &str, count: u32| UsenetTaskFile {
        name: name.into(),
        subject: format!("{name} yEnc"),
        groups: vec!["alt.binaries.example".into()],
        segments: (1..=count)
            .map(|number| UsenetTaskSegment {
                number,
                bytes: 10,
                message_id: format!("<{name}-{number}@example>"),
            })
            .collect(),
    };
    let mut task =
        DownloadTask::new_usenet(gid.into(), "/dl".into(), None, None, Map::new(), Vec::new())
            .with_usenet_data(UsenetTaskData {
                options: UsenetTaskOptions::default(),
                files: vec![file("one.bin", 3), file("two.bin", 2)],
            });
    task.status = status;
    task
}

pub(super) fn make_test_manager_in(
    dir: &tempfile::TempDir,
    tasks: Vec<DownloadTask>,
) -> TaskManager {
    let mut mgr = make_test_manager(tasks);
    mgr.config_dir = dir.path().to_path_buf();
    mgr.session = Arc::new(SessionManager::new(dir.path()));
    mgr
}

pub(super) fn paused_options() -> Map<String, Value> {
    let mut options = Map::new();
    options.insert("pause".into(), Value::from("true"));
    options
}

#[derive(Default)]
pub(super) struct RecordingSink(
    pub(super) risuko_util::sync::Mutex<Vec<(AppEvent, tokio::time::Instant)>>,
);

impl crate::traits::EventSink for RecordingSink {
    fn emit(&self, event: AppEvent) {
        self.0.lock().push((event, tokio::time::Instant::now()));
    }
}

impl RecordingSink {
    pub(super) fn count(&self) -> usize {
        self.0.lock().len()
    }
}

pub(super) async fn notified_manager(
    dir: &tempfile::TempDir,
    tasks: Vec<DownloadTask>,
) -> (
    Arc<TaskManager>,
    Arc<RecordingSink>,
    tokio::task::JoinHandle<()>,
) {
    let mgr = Arc::new(make_test_manager_in(dir, tasks));
    let sink = Arc::new(RecordingSink::default());
    let notifier = crate::engine::spawn_task_list_notifier(&mgr, sink.clone());
    tokio::time::sleep(Duration::from_millis(10)).await;
    (mgr, sink, notifier)
}

pub(super) async fn wait_for_workers_to_exit(mgr: &TaskManager) {
    wait_for("the workers to exit", async || {
        mgr.workers.gids().is_empty()
    })
    .await;
}

pub(super) async fn switch_seeding(mgr: &TaskManager, on: bool) {
    let mut opts = Map::new();
    opts.insert("enable-seeding".into(), Value::String(on.to_string()));
    mgr.change_global_option(opts).await;
}

pub(super) async fn tick_until_seeding(mgr: &TaskManager, gid: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !mgr
        .tasks
        .read()
        .await
        .iter()
        .any(|t| t.gid == gid && t.seeder)
    {
        assert!(std::time::Instant::now() < deadline, "never seeded");
        mgr.update_progress().await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

pub(super) async fn seed_complete_torrent(
    mgr: &TaskManager,
    dir: &Path,
    rule: &[(&str, &str)],
) -> String {
    let (gid, _) = add_complete_torrent_with_rule(mgr, dir, rule).await;
    tick_until_seeding(mgr, &gid).await;
    gid
}

pub(super) async fn seeding_state(mgr: &TaskManager, gid: &str) -> (TaskStatus, bool) {
    let tasks = mgr.tasks.read().await;
    let task = tasks.iter().find(|t| t.gid == gid).unwrap();
    (task.status, task.seeder)
}

pub(super) fn make_task(gid: &str, status: TaskStatus) -> DownloadTask {
    let mut task = DownloadTask::new_http(
        gid.into(),
        vec!["http://example.com/f.bin".into()],
        "/dl".into(),
        None,
        Map::new(),
    );
    task.status = status;
    task
}

pub(super) fn legacy_task(
    gid: &str,
    kind: TaskKind,
    uri: &str,
    dir: &str,
    status: TaskStatus,
) -> DownloadTask {
    let mut task = DownloadTask::new_simple_protocol(
        gid.into(),
        kind,
        uri.into(),
        String::new(),
        10,
        dir.into(),
        None,
        Map::new(),
    );
    task.status = status;
    task
}

pub(super) fn paused() -> Map<String, Value> {
    let mut options = Map::new();
    options.insert("pause".into(), Value::Bool(true));
    options
}

pub(super) fn make_torrent_task(gid: &str, status: TaskStatus) -> DownloadTask {
    let mut task = make_task(gid, status);
    task.kind = TaskKind::Torrent;
    task
}

pub(super) async fn make_test_manager_with_engine() -> (TaskManager, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().unwrap();
    let manager = make_test_manager_with_engine_in(&dir).await;
    (manager, dir)
}

pub(super) async fn make_test_manager_with_engine_in(dir: &tempfile::TempDir) -> TaskManager {
    make_test_manager_with_system_in(dir, Map::new()).await
}

pub(super) async fn make_test_manager_with_system_in(
    dir: &tempfile::TempDir,
    mut system: Map<String, Value>,
) -> TaskManager {
    system.insert(
        "dir".to_string(),
        Value::String(dir.path().join("downloads").to_string_lossy().to_string()),
    );
    system.insert("bt-enable-upnp".to_string(), Value::Bool(false));
    system.insert("bt-enable-lsd".to_string(), Value::Bool(false));
    let options = EngineOptions::from_config(&system, &Map::new());
    TaskManager::new(dir.path(), options, EventBroadcaster::new(16))
        .await
        .unwrap()
}

pub(super) fn saved_torrent_task(gid: &str, status: TaskStatus, info_hash: &str) -> DownloadTask {
    let mut task = make_torrent_task(gid, status);
    task.info_hash = Some(info_hash.to_string());
    task
}

pub(super) fn mk_metalink_file(index: usize, length: u64, completed_length: u64) -> DownloadFile {
    DownloadFile {
        index,
        path: format!("/dl/{index}.bin"),
        length,
        completed_length,
        selected: true,
        uris: vec![FileUri::waiting("http://mirror/".into())],
    }
}

pub(super) fn torrent_file_bytes(name: &str, private: bool) -> Vec<u8> {
    use risuko_bt::bencode::{encode_to_vec, Value as Bencode};
    let mut info = vec![
        (b"length".to_vec(), Bencode::Int(1024)),
        (b"name".to_vec(), Bencode::Bytes(name.as_bytes().to_vec())),
        (b"piece length".to_vec(), Bencode::Int(1024)),
        (b"pieces".to_vec(), Bencode::Bytes(vec![0u8; 20])),
    ];
    if private {
        info.push((b"private".to_vec(), Bencode::Int(1)));
    }
    encode_to_vec(&Bencode::Dict(vec![
        (
            b"announce".to_vec(),
            Bencode::Bytes(b"http://own.example/announce".to_vec()),
        ),
        (b"info".to_vec(), Bencode::Dict(info)),
    ]))
}

pub(super) fn torrent_of(files: &[(&str, &[u8])], source: &str) -> Vec<u8> {
    use risuko_bt::create::{create_torrent, CreateOptions};
    let dir = tempfile::TempDir::new().unwrap();
    for (path, data) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }
    let top = files[0].0.split('/').next().unwrap();
    let options = CreateOptions {
        version: risuko_bt::core::MetaVersion::V1,
        piece_length: Some(STAMPED_PIECE as u32),
        source: Some(source.to_string()),
        ..Default::default()
    };
    let stop = std::sync::atomic::AtomicBool::new(false);
    create_torrent(&dir.path().join(top), &options, |_, _| {}, &stop)
        .unwrap()
        .bytes
}

pub(super) fn task_options(entries: &[(&str, Value)]) -> Map<String, Value> {
    entries
        .iter()
        .map(|(key, value)| (key.to_string(), value.clone()))
        .collect()
}

pub(super) async fn add_finished_file(
    mgr: &TaskManager,
    dir: &Path,
    data: &[u8],
) -> (String, PathBuf) {
    let path = dir.join("downloads").join("setup.bin");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, data).unwrap();
    let gid = mgr
        .add_torrent_task(torrent_of(&[("setup.bin", data)], "first"), Map::new())
        .await
        .unwrap();
    restored_stats(mgr, &gid, "the file to be found", |stats| stats.is_finished).await;
    (gid, path)
}

pub(super) async fn add_saved_magnet(mgr: &TaskManager, dir: &Path, torrent: &[u8]) -> String {
    let hash = risuko_bt::parse_torrent(torrent)
        .unwrap()
        .info_hash
        .to_hex();
    let downloads = dir.join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    std::fs::write(downloads.join(format!("{hash}.torrent")), torrent).unwrap();
    let options = task_options(&[("bt-load-saved-metadata", Value::Bool(true))]);
    mgr.add_magnet_task(&format!("magnet:?xt=urn:btih:{hash}"), options)
        .await
        .unwrap()
}

pub(super) const STAMPED_PIECE: usize = 16 * 1024;

pub(super) async fn add_complete_torrent(mgr: &TaskManager, dir: &Path) -> (String, PathBuf) {
    add_complete_torrent_with_rule(mgr, dir, &[("keep-seeding", "true")]).await
}

pub(super) async fn add_complete_torrent_with_rule(
    mgr: &TaskManager,
    dir: &Path,
    rule: &[(&str, &str)],
) -> (String, PathBuf) {
    let (torrent, pack) = pack_torrent(dir);
    (add_pack(mgr, torrent, &pack, rule).await, pack)
}

pub(super) fn pack_torrent(dir: &Path) -> (Vec<u8>, PathBuf) {
    use risuko_bt::create::{create_torrent, CreateOptions};
    let source = dir.join("source");
    let pack = source.join("pack");
    std::fs::create_dir_all(&pack).unwrap();
    std::fs::write(pack.join("a.bin"), vec![1u8; 40_000]).unwrap();
    std::fs::write(pack.join("b.bin"), vec![2u8; 30_000]).unwrap();
    let created = create_torrent(
        &pack,
        &CreateOptions {
            piece_length: Some(STAMPED_PIECE as u32),
            ..Default::default()
        },
        |_, _| {},
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    (created.bytes, pack)
}

pub(super) async fn add_pack(
    mgr: &TaskManager,
    torrent: Vec<u8>,
    pack: &Path,
    rule: &[(&str, &str)],
) -> String {
    let source = pack.parent().unwrap().to_string_lossy();
    let mut options = Map::new();
    options.insert("dir".into(), Value::from(source.as_ref()));
    options.extend(
        rule.iter()
            .map(|&(key, value)| (key.to_string(), Value::from(value))),
    );
    mgr.add_torrent_task(torrent, options).await.unwrap()
}

pub(super) async fn forget_torrent_like_a_restart(mgr: &TaskManager, gid: &str) {
    let (te, tid) = mgr.torrent_target(gid).await.unwrap();
    te.remove(tid, false).await.unwrap();
    mgr.torrent_ids.write().await.remove(gid);
}

pub(super) async fn restored_stats(
    mgr: &TaskManager,
    gid: &str,
    what: &str,
    settled: impl Fn(&torrent::TorrentStats) -> bool,
) -> torrent::TorrentStats {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if let Some((te, tid)) = mgr.torrent_target(gid).await {
            if let Some(stats) = te.get_torrent_stats(tid).filter(|stats| settled(stats)) {
                return stats;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

pub(super) async fn task_of(mgr: &TaskManager, gid: &str) -> DownloadTask {
    let tasks = mgr.tasks.read().await;
    tasks.iter().find(|t| t.gid == gid).unwrap().clone()
}

pub(super) fn check_from(status: TaskStatus) -> Option<BeforeCheck> {
    Some(BeforeCheck {
        status,
        seeding: false,
    })
}

pub(super) async fn tick_until(mgr: &TaskManager, gid: &str, want: (TaskStatus, bool)) {
    wait_for("the task to settle", async || {
        mgr.update_progress().await;
        seeding_state(mgr, gid).await == want
    })
    .await;
}

pub(super) async fn keeps_a_peer(mgr: &TaskManager, gid: &str) -> bool {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let hash = task_of(mgr, gid).await.info_hash.unwrap();
    let hash = (0..40)
        .step_by(2)
        .map(|at| u8::from_str_radix(&hash[at..at + 2], 16).unwrap());
    let engine = mgr.torrent_engine.read().await.clone().unwrap();
    let port = engine.health_snapshot().unwrap().listen_port;
    let mut peer = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let mut hello = vec![19];
    hello.extend(b"BitTorrent protocol");
    hello.extend([0; 8]);
    hello.extend(hash);
    hello.extend(b"-XX0000-abcdefghijkl");
    peer.write_all(&hello).await.unwrap();
    // A torrent that is paused hangs up after the handshake
    let mut answer = [0; 68 + 1];
    let answer = peer.read_exact(&mut answer);
    let answer = tokio::time::timeout(Duration::from_secs(1), answer).await;
    answer.is_ok_and(|answer| answer.is_ok())
}

pub(super) async fn paused_torrent_task(mgr: &TaskManager, name: &str, private: bool) -> String {
    let mut options = Map::new();
    options.insert("pause".to_string(), Value::Bool(true));
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        mgr.add_torrent_task(torrent_file_bytes(name, private), options),
    )
    .await
    .expect("add_torrent_task did not finish")
    .expect("torrent task")
}

pub(super) const ED2K_HASH: &str = "0123456789abcdef0123456789abcdef";

pub(super) const OTHER_ED2K_HASH: &str = "fedcba9876543210fedcba9876543210";

fn ed2k_uri(hash: &str) -> String {
    format!("ed2k://|file|f.bin|1000|{hash}|/")
}

pub(super) fn write_ed2k_partial(final_path: &Path, hash: &str) {
    use crate::engine::ed2k::partial::{met_path, part_path, save_met, Met};
    let link = crate::engine::ed2k::parse_ed2k_link(&ed2k_uri(hash)).unwrap();
    std::fs::write(part_path(final_path), b"partial").unwrap();
    let met = Met::new(link.file_hash_bytes, link.file_size, None, Vec::new());
    save_met(&met_path(final_path), &met).unwrap();
}

pub(super) fn ed2k_task_in(dir: &Path, gid: &str, status: TaskStatus) -> DownloadTask {
    ed2k_task_for(dir, gid, ED2K_HASH, status)
}

pub(super) fn ed2k_task_for(dir: &Path, gid: &str, hash: &str, status: TaskStatus) -> DownloadTask {
    let mut t = DownloadTask::new_simple_protocol(
        gid.into(),
        TaskKind::Ed2k,
        ed2k_uri(hash),
        "f.bin".into(),
        1000,
        dir.to_string_lossy().into(),
        None,
        Map::new(),
    );
    t.status = status;
    t
}

pub(super) struct TestRunner {
    pub(super) label: &'static str,
    pub(super) fails_with: Option<&'static str>,
}

impl Runner for TestRunner {
    fn label(&self) -> &'static str {
        self.label
    }

    fn run(self: Arc<Self>, job: Job) -> futures_util::future::BoxFuture<'static, Ended> {
        Box::pin(async move {
            if let Some(error) = self.fails_with {
                return Err(error.into());
            }
            job.cancel.cancelled().await;
            Err("cancelled".into())
        })
    }
}

pub(super) fn idle_runner() -> Arc<TestRunner> {
    Arc::new(TestRunner {
        label: "http",
        fails_with: None,
    })
}

pub(super) fn test_job(gid: &str) -> Job {
    Job {
        gid: gid.into(),
        ..Job::new(Vec::new(), "/dl", Map::new())
    }
}

pub(super) struct MockWorker {
    pub(super) cancel: CancellationToken,
    _seat: Seat,
}

pub(super) fn mock_worker(mgr: &TaskManager, job: Job) -> MockWorker {
    MockWorker {
        cancel: job.cancel.clone(),
        _seat: mgr.workers.add(job, idle_runner()),
    }
}

pub(super) fn spawn_mock_worker(
    mgr: &TaskManager,
    gid: &str,
    on_cancel: impl std::future::Future<Output = ()> + Send + 'static,
) -> CancellationToken {
    let worker = mock_worker(mgr, test_job(gid));
    let cancel = worker.cancel.clone();
    tokio::spawn(async move {
        worker.cancel.cancelled().await;
        on_cancel.await;
        drop(worker);
    });
    cancel
}
