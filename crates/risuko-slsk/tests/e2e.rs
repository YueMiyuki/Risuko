use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use risuko_http::ProxyConnector;
use risuko_slsk::{
    BrowseStage, DownloadJob, DownloadPhase, Session, SessionConfig, SharedIndex, SlskError,
    SlskTarget, UploadState,
};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn u32(&mut self) -> u32 {
        let value = u32::from_le_bytes(self.0[..4].try_into().unwrap());
        self.0 = &self.0[4..];
        value
    }

    fn str(&mut self) -> String {
        let len = self.u32() as usize;
        let text = String::from_utf8_lossy(&self.0[..len]).into_owned();
        self.0 = &self.0[len..];
        text
    }
}

fn put_str(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(&(text.len() as u32).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
}

fn frame(code: u32, body: &[u8]) -> Vec<u8> {
    let mut out = ((body.len() + 4) as u32).to_le_bytes().to_vec();
    out.extend_from_slice(&code.to_le_bytes());
    out.extend_from_slice(body);
    out
}

#[derive(Default)]
struct Registry {
    parent_port: Option<u16>,
    log: Vec<(String, u32, Vec<u8>)>,
    ports: HashMap<String, u32>,
    senders: HashMap<String, mpsc::UnboundedSender<Vec<u8>>>,
}

async fn fake_server() -> (String, Arc<Mutex<Registry>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let registry = Arc::new(Mutex::new(Registry::default()));
    let shared = registry.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(serve(stream, shared.clone()));
        }
    });
    (addr, registry)
}

async fn read_frame(stream: &mut (impl AsyncReadExt + Unpin)) -> Option<Vec<u8>> {
    let mut len = [0u8; 4];
    stream.read_exact(&mut len).await.ok()?;
    let mut body = vec![0u8; u32::from_le_bytes(len) as usize];
    stream.read_exact(&mut body).await.ok()?;
    Some(body)
}

async fn serve(stream: TcpStream, registry: Arc<Mutex<Registry>>) {
    let (mut reader, mut writer) = stream.into_split();
    let Some(login) = read_frame(&mut reader).await else {
        return;
    };
    let mut r = Reader(&login[4..]);
    let user = r.str();
    let mut reply = vec![1];
    put_str(&mut reply, "hello");
    reply.extend_from_slice(&0u32.to_le_bytes());
    put_str(&mut reply, "");
    reply.push(0);
    writer.write_all(&frame(1, &reply)).await.unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
    registry.lock().unwrap().senders.insert(user.clone(), tx);
    tokio::spawn(async move {
        while let Some(out) = rx.recv().await {
            if writer.write_all(&out).await.is_err() {
                break;
            }
        }
    });
    let localhost = u32::from(Ipv4Addr::LOCALHOST);
    while let Some(message) = read_frame(&mut reader).await {
        let code = u32::from_le_bytes(message[..4].try_into().unwrap());
        let mut r = Reader(&message[4..]);
        if matches!(code, 71 | 126 | 127) {
            registry
                .lock()
                .unwrap()
                .log
                .push((user.clone(), code, message[4..].to_vec()));
        }
        match code {
            71 => {
                let registry = registry.lock().unwrap();
                if let (Some(port), Some(&1), Some(tx)) = (
                    registry.parent_port,
                    message.get(4),
                    registry.senders.get(&user),
                ) {
                    let mut body = 1u32.to_le_bytes().to_vec();
                    put_str(&mut body, "parent");
                    body.extend_from_slice(&localhost.to_le_bytes());
                    body.extend_from_slice(&u32::from(port).to_le_bytes());
                    let _ = tx.send(frame(102, &body));
                }
            }
            2 => {
                let port = r.u32();
                registry.lock().unwrap().ports.insert(user.clone(), port);
            }
            3 => {
                let target = r.str();
                let registry = registry.lock().unwrap();
                let port = registry.ports.get(&target).copied().unwrap_or(0);
                let ip = if registry.senders.contains_key(&target) {
                    localhost
                } else {
                    0
                };
                let mut body = Vec::new();
                put_str(&mut body, &target);
                body.extend_from_slice(&ip.to_le_bytes());
                body.extend_from_slice(&port.to_le_bytes());
                if let Some(tx) = registry.senders.get(&user) {
                    let _ = tx.send(frame(3, &body));
                }
            }
            18 => {
                let token = r.u32();
                let target = r.str();
                let kind = r.str();
                let registry = registry.lock().unwrap();
                let port = registry.ports.get(&user).copied().unwrap_or(0);
                let mut body = Vec::new();
                put_str(&mut body, &user);
                put_str(&mut body, &kind);
                body.extend_from_slice(&localhost.to_le_bytes());
                body.extend_from_slice(&port.to_le_bytes());
                body.extend_from_slice(&token.to_le_bytes());
                body.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0]);
                if let Some(tx) = registry.senders.get(&target) {
                    let _ = tx.send(frame(18, &body));
                }
            }
            26 => {
                let token = r.u32();
                let query = r.str();
                let registry = registry.lock().unwrap();
                for (name, tx) in &registry.senders {
                    if *name != user {
                        let mut body = Vec::new();
                        put_str(&mut body, &user);
                        body.extend_from_slice(&token.to_le_bytes());
                        put_str(&mut body, &query);
                        let _ = tx.send(frame(26, &body));
                    }
                }
            }
            _ => {}
        }
    }
}

fn config(server: &str, name: &str, listen: bool, shares: Arc<SharedIndex>) -> SessionConfig {
    SessionConfig {
        username: name.into(),
        password: "pw".into(),
        server: server.into(),
        listen_port: listen.then_some(0),
        proxy: ProxyConnector::direct(),
        shares,
        upload_slots: 2,
        max_queued_per_user: 3,
        upload_throttle: None,
        browse_timeout: Duration::from_secs(20),
    }
}

fn library(contents: &[u8]) -> (TempDir, Arc<SharedIndex>) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("Music");
    std::fs::create_dir_all(root.join("Album")).unwrap();
    std::fs::write(root.join("Album").join("song.bin"), contents).unwrap();
    std::fs::write(dir.path().join("secret.txt"), b"private").unwrap();
    let index = SharedIndex::new();
    index.rescan(&[root]);
    (dir, index)
}

fn job(user: &str, path: &str, dir: &Path) -> (DownloadJob, Arc<AtomicU64>) {
    let completed = Arc::new(AtomicU64::new(0));
    let job = DownloadJob {
        target: SlskTarget {
            username: user.into(),
            path: path.into(),
            size: None,
        },
        part_path: dir.join("song.bin.part"),
        final_path: dir.join("song.bin"),
        keep_existing: true,
        total: Arc::new(AtomicU64::new(0)),
        completed: completed.clone(),
        phase: Arc::new(Mutex::new(DownloadPhase::default())),
        throttle: None,
        cancel: CancellationToken::new(),
    };
    (job, completed)
}

fn payload() -> Vec<u8> {
    (0..300_000u32).map(|n| (n % 251) as u8).collect()
}

const SONG: &str = "Music\\Album\\song.bin";

#[tokio::test]
async fn downloads_a_shared_file_over_a_direct_connection() {
    let (server, _) = fake_server().await;
    let (_keep, shares) = library(&payload());
    let alice = Session::connect(config(&server, "alice", true, shares))
        .await
        .unwrap();
    let bob = Session::connect(config(&server, "bob", true, SharedIndex::new()))
        .await
        .unwrap();
    assert!(alice.listening_port().is_some());
    tokio::time::sleep(Duration::from_millis(200)).await;

    let out = tempfile::tempdir().unwrap();
    let (job, completed) = job("alice", SONG, out.path());
    let path = tokio::time::timeout(Duration::from_secs(30), bob.download(job))
        .await
        .expect("download timed out")
        .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), payload());
    assert_eq!(completed.load(Ordering::Relaxed), 300_000);
    assert!(!out.path().join("song.bin.part").exists());
}

#[tokio::test]
async fn resumes_from_an_existing_partial_file() {
    let (server, _) = fake_server().await;
    let (_keep, shares) = library(&payload());
    let _alice = Session::connect(config(&server, "alice", true, shares))
        .await
        .unwrap();
    let bob = Session::connect(config(&server, "bob", false, SharedIndex::new()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let out = tempfile::tempdir().unwrap();
    std::fs::write(out.path().join("song.bin.part"), &payload()[..120_000]).unwrap();
    let (job, _) = job("alice", SONG, out.path());
    let path = tokio::time::timeout(Duration::from_secs(30), bob.download(job))
        .await
        .expect("download timed out")
        .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), payload());
}

#[tokio::test]
async fn reaches_a_peer_behind_a_firewall_through_the_server() {
    let (server, _) = fake_server().await;
    let (_keep, shares) = library(&payload());
    let _alice = Session::connect(config(&server, "alice", false, shares))
        .await
        .unwrap();
    let bob = Session::connect(config(&server, "bob", true, SharedIndex::new()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let out = tempfile::tempdir().unwrap();
    let (job, _) = job("alice", SONG, out.path());
    let path = tokio::time::timeout(Duration::from_secs(40), bob.download(job))
        .await
        .expect("download timed out")
        .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), payload());
}

#[tokio::test]
async fn browse_lists_only_the_shared_folder_and_folder_contents_work() {
    let (server, _) = fake_server().await;
    let (_keep, shares) = library(b"abc");
    let _alice = Session::connect(config(&server, "alice", true, shares))
        .await
        .unwrap();
    let bob = Session::connect(config(&server, "bob", true, SharedIndex::new()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let dirs = bob.browse("alice").await.unwrap();
    let files: Vec<_> = dirs
        .iter()
        .flat_map(|d| d.files.iter().map(|f| f.path.as_str()))
        .collect();
    assert_eq!(files, [SONG]);
    let sub = bob.folder_contents("alice", "Music\\Album").await.unwrap();
    assert_eq!(sub[0].files[0].size, 3);
}

#[tokio::test]
async fn nothing_is_shared_unless_a_folder_was_chosen() {
    let (server, _) = fake_server().await;
    let _carol = Session::connect(config(&server, "carol", true, SharedIndex::new()))
        .await
        .unwrap();
    let bob = Session::connect(config(&server, "bob", true, SharedIndex::new()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    assert!(bob.browse("carol").await.unwrap().is_empty());
    let out = tempfile::tempdir().unwrap();
    let (job, _) = job("carol", SONG, out.path());
    let error = tokio::time::timeout(Duration::from_secs(20), bob.download(job))
        .await
        .unwrap()
        .unwrap_err();
    assert!(matches!(error, SlskError::Denied(_)), "{error}");
}

#[tokio::test]
async fn files_outside_the_shared_folder_are_denied() {
    let (server, _) = fake_server().await;
    let (_keep, shares) = library(b"abc");
    let _alice = Session::connect(config(&server, "alice", true, shares))
        .await
        .unwrap();
    let bob = Session::connect(config(&server, "bob", true, SharedIndex::new()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    for path in [
        "Music\\..\\secret.txt",
        "secret.txt",
        "Music\\Album\\missing.bin",
    ] {
        let out = tempfile::tempdir().unwrap();
        let (job, _) = job("alice", path, out.path());
        let error = tokio::time::timeout(Duration::from_secs(20), bob.download(job))
            .await
            .unwrap()
            .unwrap_err();
        assert!(matches!(error, SlskError::Denied(_)), "{path}: {error}");
    }
}

#[tokio::test]
async fn searches_are_answered_from_the_shared_index() {
    let (server, _) = fake_server().await;
    let (_keep, shares) = library(b"abc");
    let _alice = Session::connect(config(&server, "alice", true, shares))
        .await
        .unwrap();
    let bob = Session::connect(config(&server, "bob", true, SharedIndex::new()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let mut search = bob.search("album song").unwrap();
    let response = tokio::time::timeout(Duration::from_secs(20), search.rx.recv())
        .await
        .expect("no search response")
        .unwrap();
    assert_eq!(response.username, "alice");
    assert_eq!(response.files[0].path, SONG);
    assert_eq!(response.files[0].size, 3);
}

#[tokio::test]
async fn a_cancelled_download_stops_while_queued() {
    let (server, _) = fake_server().await;
    let (_keep, shares) = many_files_library(2);
    let alice = Session::connect(throttled(&server, 1, 5, shares))
        .await
        .unwrap();
    let bob = Session::connect(config(&server, "bob", true, SharedIndex::new()))
        .await
        .unwrap();
    let carol = Session::connect(config(&server, "carol", true, SharedIndex::new()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let out_bob = tempfile::tempdir().unwrap();
    let (job_bob, _) = job("alice", "Music\\Album\\song0.bin", out_bob.path());
    let cancel_bob = job_bob.cancel.clone();
    let bob_task = tokio::spawn(async move { bob.download(job_bob).await });
    for _ in 0..50 {
        if alice
            .uploads()
            .iter()
            .any(|u| u.state == UploadState::Active)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let out_carol = tempfile::tempdir().unwrap();
    let (job_carol, _) = job("alice", "Music\\Album\\song1.bin", out_carol.path());
    let cancel_carol = job_carol.cancel.clone();
    let carol_task = tokio::spawn(async move { carol.download(job_carol).await });
    for _ in 0..50 {
        if alice
            .uploads()
            .iter()
            .any(|u| matches!(u.state, UploadState::Queued(_)))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    cancel_carol.cancel();
    let result = tokio::time::timeout(Duration::from_secs(10), carol_task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(SlskError::Cancelled)), "{result:?}");
    cancel_bob.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), bob_task).await;
    alice.shutdown();
}

#[tokio::test]
async fn wrong_server_address_is_reported_not_hung() {
    let result = Session::connect(config("127.0.0.1:1", "x", false, SharedIndex::new())).await;
    assert!(result.is_err());
}

fn many_files_library(count: usize) -> (TempDir, Arc<SharedIndex>) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("Music");
    std::fs::create_dir_all(root.join("Album")).unwrap();
    for n in 0..count {
        std::fs::write(root.join("Album").join(format!("song{n}.bin")), payload()).unwrap();
    }
    let index = SharedIndex::new();
    index.rescan(&[root]);
    (dir, index)
}

fn throttled(server: &str, slots: usize, queue: usize, shares: Arc<SharedIndex>) -> SessionConfig {
    let limiter = Arc::new(risuko_util::limiter::RateLimiter::new(100_000));
    let mut cfg = config(server, "alice", true, shares);
    cfg.upload_slots = slots;
    cfg.max_queued_per_user = queue;
    cfg.upload_throttle = Some(Arc::new(risuko_util::limiter::Throttle::new(
        limiter,
        Arc::new(risuko_util::limiter::RateLimiter::unlimited()),
    )));
    cfg
}

fn named_job(user: &str, path: &str, dir: &Path, name: &str) -> DownloadJob {
    let (mut job, _) = job(user, path, dir);
    job.part_path = dir.join(format!("{name}.part"));
    job.final_path = dir.join(name);
    job
}

#[tokio::test]
async fn an_offline_user_fails_fast_as_offline() {
    let (server, _) = fake_server().await;
    let bob = Session::connect(config(&server, "bob", true, SharedIndex::new()))
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let error = bob.browse("ghost").await.unwrap_err();
    assert!(matches!(error, SlskError::UserOffline(_)), "{error}");
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn a_partial_file_longer_than_the_remote_file_restarts_cleanly() {
    let (server, _) = fake_server().await;
    let (_keep, shares) = library(&payload());
    let _alice = Session::connect(config(&server, "alice", true, shares))
        .await
        .unwrap();
    let bob = Session::connect(config(&server, "bob", false, SharedIndex::new()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let out = tempfile::tempdir().unwrap();
    std::fs::write(out.path().join("song.bin.part"), vec![9u8; 450_000]).unwrap();
    let (job, _) = job("alice", SONG, out.path());
    let path = tokio::time::timeout(Duration::from_secs(30), bob.download(job))
        .await
        .expect("download timed out")
        .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), payload());
}

#[tokio::test]
async fn slots_queue_uploads_and_report_positions_and_speed() {
    let (server, _) = fake_server().await;
    let (_keep, shares) = many_files_library(2);
    let alice = Session::connect(throttled(&server, 1, 5, shares))
        .await
        .unwrap();
    let bob = Session::connect(config(&server, "bob", true, SharedIndex::new()))
        .await
        .unwrap();
    let carol = Session::connect(config(&server, "carol", true, SharedIndex::new()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let out_bob = tempfile::tempdir().unwrap();
    let out_carol = tempfile::tempdir().unwrap();
    let first = named_job("alice", "Music\\Album\\song0.bin", out_bob.path(), "a.bin");
    let second = named_job(
        "alice",
        "Music\\Album\\song1.bin",
        out_carol.path(),
        "b.bin",
    );
    let task_bob = tokio::spawn(async move { bob.download(first).await });
    let task_carol = tokio::spawn(async move { carol.download(second).await });

    let mut saw_queue = false;
    let mut saw_speed = false;
    for _ in 0..80 {
        let uploads = alice.uploads();
        let active = uploads
            .iter()
            .filter(|u| u.state == risuko_slsk::UploadState::Active)
            .count();
        assert!(active <= 1, "more uploads than slots: {uploads:?}");
        saw_queue |= uploads
            .iter()
            .any(|u| u.state == risuko_slsk::UploadState::Queued(1));
        saw_speed |= uploads.iter().any(|u| u.speed > 0);
        if saw_queue && saw_speed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        saw_queue,
        "the second download was never reported as queued"
    );
    assert!(saw_speed, "an active upload never reported its speed");
    for task in [task_bob, task_carol] {
        let path = tokio::time::timeout(Duration::from_secs(60), task)
            .await
            .expect("download timed out")
            .unwrap()
            .unwrap();
        assert_eq!(std::fs::read(path).unwrap(), payload());
    }
}

#[tokio::test]
async fn one_user_cannot_queue_more_files_than_the_cap() {
    let (server, _) = fake_server().await;
    let (_keep, shares) = many_files_library(6);
    let alice = Session::connect(throttled(&server, 1, 2, shares))
        .await
        .unwrap();
    let bob = Session::connect(config(&server, "bob", true, SharedIndex::new()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let out = tempfile::tempdir().unwrap();
    let mut cancels = Vec::new();
    for n in 0..6 {
        let job = named_job(
            "alice",
            &format!("Music\\Album\\song{n}.bin"),
            out.path(),
            &format!("f{n}.bin"),
        );
        cancels.push(job.cancel.clone());
        let session = bob.clone();
        tokio::spawn(async move { session.download(job).await });
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    let uploads = alice.uploads();
    assert!(uploads.len() <= 3, "queue cap exceeded: {uploads:?}");
    assert!(!uploads.is_empty());
    for cancel in cancels {
        cancel.cancel();
    }
}

#[tokio::test]
async fn turning_sharing_off_drops_queued_and_active_uploads() {
    let (server, _) = fake_server().await;
    let (_keep, shares) = many_files_library(3);
    let alice = Session::connect(throttled(&server, 1, 5, shares))
        .await
        .unwrap();
    let bob = Session::connect(config(&server, "bob", true, SharedIndex::new()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let out = tempfile::tempdir().unwrap();
    let mut cancels = Vec::new();
    for n in 0..3 {
        let job = named_job(
            "alice",
            &format!("Music\\Album\\song{n}.bin"),
            out.path(),
            &format!("f{n}.bin"),
        );
        cancels.push(job.cancel.clone());
        let session = bob.clone();
        tokio::spawn(async move { session.download(job).await });
    }
    for _ in 0..50 {
        if alice.uploads().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(alice.uploads().len() >= 2);
    alice.set_sharing(false);
    for _ in 0..50 {
        if alice.uploads().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(alice.uploads().is_empty(), "{:?}", alice.uploads());
    for cancel in cancels {
        cancel.cancel();
    }
}

fn distributed(code: u8, body: &[u8]) -> Vec<u8> {
    let mut out = ((body.len() + 1) as u32).to_le_bytes().to_vec();
    out.push(code);
    out.extend_from_slice(body);
    out
}

#[tokio::test]
async fn a_sharing_client_joins_and_leaves_the_distributed_network() {
    let (server, registry) = fake_server().await;
    let parent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    registry.lock().unwrap().parent_port = Some(parent.local_addr().unwrap().port());
    let (drop_parent, mut dropped) = mpsc::unbounded_channel::<()>();
    tokio::spawn(async move {
        let (mut stream, _) = parent.accept().await.unwrap();
        let init = read_frame(&mut stream).await.unwrap();
        assert_eq!(init[0], 1);
        let mut r = Reader(&init[1..]);
        assert_eq!(r.str(), "alice");
        assert_eq!(r.str(), "D");
        stream
            .write_all(&distributed(4, &3u32.to_le_bytes()))
            .await
            .unwrap();
        let mut root = Vec::new();
        put_str(&mut root, "rootuser");
        stream.write_all(&distributed(5, &root)).await.unwrap();
        dropped.recv().await;
    });

    let (_keep, shares) = library(b"abc");
    let _alice = Session::connect(config(&server, "alice", true, shares))
        .await
        .unwrap();
    let codes = |registry: &Arc<Mutex<Registry>>| -> Vec<(u32, Vec<u8>)> {
        registry
            .lock()
            .unwrap()
            .log
            .iter()
            .filter(|(user, ..)| user == "alice")
            .map(|(_, code, body)| (*code, body.clone()))
            .collect()
    };
    let mut joined = false;
    for _ in 0..50 {
        let log = codes(&registry);
        joined = log.contains(&(71, vec![0])) && log.contains(&(126, 4u32.to_le_bytes().to_vec()));
        if joined {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(joined, "never joined the parent: {:?}", codes(&registry));
    let mut expected_root = Vec::new();
    put_str(&mut expected_root, "rootuser");
    assert!(codes(&registry).contains(&(127, expected_root)));

    drop_parent.send(()).unwrap();
    let mut rejoined_as_root = false;
    for _ in 0..50 {
        let log = codes(&registry);
        let last_71 = log.iter().rev().find(|(code, _)| *code == 71);
        rejoined_as_root = last_71.is_some_and(|(_, body)| body == &vec![1]) && log.len() > 6;
        if rejoined_as_root {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(rejoined_as_root, "{:?}", codes(&registry));
}

#[tokio::test]
async fn a_dead_proxy_fails_closed_and_never_falls_back_to_a_direct_connection() {
    let (server, registry) = fake_server().await;
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let proxy = risuko_http::Proxy::all(format!("socks5://127.0.0.1:{port}")).unwrap();
    let mut cfg = config(&server, "bob", true, SharedIndex::new());
    cfg.proxy = ProxyConnector::from_proxy(proxy);
    assert!(Session::connect(cfg).await.is_err());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(registry.lock().unwrap().senders.is_empty());
}

struct RawPeer {
    server: TcpStream,
    listener: TcpListener,
}

impl RawPeer {
    async fn join(server: &str, name: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut server = TcpStream::connect(server).await.unwrap();
        let mut login = Vec::new();
        put_str(&mut login, name);
        server.write_all(&frame(1, &login)).await.unwrap();
        read_frame(&mut server).await.unwrap();
        let port = u32::from(listener.local_addr().unwrap().port());
        server
            .write_all(&frame(2, &port.to_le_bytes()))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        Self { server, listener }
    }

    async fn connect_direct(&mut self, user: &str, name: &str) -> TcpStream {
        self.connect_kind(user, name, "P").await
    }

    async fn connect_kind(&mut self, user: &str, name: &str, kind: &str) -> TcpStream {
        let mut query = Vec::new();
        put_str(&mut query, user);
        self.server.write_all(&frame(3, &query)).await.unwrap();
        let port = loop {
            let message = read_frame(&mut self.server).await.unwrap();
            if u32::from_le_bytes(message[..4].try_into().unwrap()) == 3 {
                let mut r = Reader(&message[4..]);
                r.str();
                r.u32();
                break r.u32() as u16;
            }
        };
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let mut init = Vec::new();
        put_str(&mut init, name);
        put_str(&mut init, kind);
        init.extend_from_slice(&0u32.to_le_bytes());
        stream.write_all(&distributed(1, &init)).await.unwrap();
        stream
    }

    async fn solicit(&mut self, user: &str, token: u32) -> TcpStream {
        let mut body = token.to_le_bytes().to_vec();
        put_str(&mut body, user);
        put_str(&mut body, "P");
        self.server.write_all(&frame(18, &body)).await.unwrap();
        let (mut stream, _) = self.listener.accept().await.unwrap();
        let init = read_frame(&mut stream).await.unwrap();
        assert_eq!(init[0], 0);
        assert_eq!(u32::from_le_bytes(init[1..5].try_into().unwrap()), token);
        stream
    }
}

async fn reply_to(stream: &mut TcpStream, code: u32) -> Vec<u8> {
    let message = tokio::time::timeout(Duration::from_secs(5), read_frame(stream))
        .await
        .expect("no reply")
        .expect("connection was closed");
    assert_eq!(u32::from_le_bytes(message[..4].try_into().unwrap()), code);
    message[4..].to_vec()
}

#[tokio::test]
async fn a_losing_connect_back_does_not_kill_the_connection_the_peer_chose() {
    let (server, _) = fake_server().await;
    let (_keep, shares) = library(b"abc");
    let _alice = Session::connect(config(&server, "alice", true, shares))
        .await
        .unwrap();
    let mut slskd = RawPeer::join(&server, "slskd").await;
    let mut chosen = slskd.connect_direct("alice", "slskd").await;
    chosen.write_all(&frame(15, &[])).await.unwrap();
    reply_to(&mut chosen, 16).await;

    let _never_read = slskd.solicit("alice", 77).await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    chosen.write_all(&frame(15, &[])).await.unwrap();
    reply_to(&mut chosen, 16).await;
    chosen.write_all(&frame(4, &[])).await.unwrap();
    assert!(!reply_to(&mut chosen, 5).await.is_empty());
}

#[tokio::test]
async fn browsing_uses_a_connection_the_peer_is_reading() {
    let (server, _) = fake_server().await;
    let (_keep, theirs) = library(b"abc");
    let alice = Session::connect(config(&server, "alice", true, SharedIndex::new()))
        .await
        .unwrap();
    let mut slskd = RawPeer::join(&server, "slskd").await;
    let mut chosen = slskd.connect_direct("alice", "slskd").await;
    chosen.write_all(&frame(15, &[])).await.unwrap();
    reply_to(&mut chosen, 16).await;
    let _never_read = slskd.solicit("alice", 77).await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let browse = tokio::spawn(async move { alice.browse("slskd").await });
    reply_to(&mut chosen, 4).await;
    chosen
        .write_all(&frame(5, &theirs.listing()))
        .await
        .unwrap();
    let dirs = tokio::time::timeout(Duration::from_secs(5), browse)
        .await
        .expect("browse hung")
        .unwrap()
        .unwrap();
    assert!(dirs
        .iter()
        .flat_map(|dir| &dir.files)
        .any(|file| file.path == SONG));
}

impl RawPeer {
    async fn accept(&self) -> TcpStream {
        let (mut stream, _) = tokio::time::timeout(Duration::from_secs(10), self.listener.accept())
            .await
            .expect("nobody connected")
            .unwrap();
        let init = read_frame(&mut stream).await.unwrap();
        assert_eq!(init[0], 1);
        stream
    }
}

async fn browser(server: &str, patience: Duration) -> Session {
    let mut cfg = config(server, "alice", true, SharedIndex::new());
    cfg.browse_timeout = patience;
    Session::connect(cfg).await.unwrap()
}

fn listing_of(folders: usize, files_each: usize) -> Vec<u8> {
    let mut body = (folders as u32).to_le_bytes().to_vec();
    for folder in 0..folders {
        put_str(&mut body, &format!("Music\\Artist {folder}\\Album"));
        body.extend_from_slice(&(files_each as u32).to_le_bytes());
        for file in 0..files_each {
            body.push(1);
            put_str(&mut body, &format!("{file:04} - track.flac"));
            body.extend_from_slice(&1_000u64.to_le_bytes());
            put_str(&mut body, "");
            body.extend_from_slice(&0u32.to_le_bytes());
        }
    }
    body.extend_from_slice(&[0; 8]);
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut encoder, &body).unwrap();
    encoder.finish().unwrap()
}

#[tokio::test]
async fn user_info_reports_slots_queue_and_sharing() {
    let (server, _) = fake_server().await;
    let (_keep, shares) = library(b"abc");
    let _alice = Session::connect(config(&server, "alice", true, shares))
        .await
        .unwrap();
    let mut peer = RawPeer::join(&server, "slskd").await;
    let mut link = peer.connect_direct("alice", "slskd").await;
    link.write_all(&frame(15, &[])).await.unwrap();
    let body = reply_to(&mut link, 16).await;
    let mut r = Reader(&body);
    assert_eq!(r.str(), "");
    assert_eq!(r.0[0], 0);
    r.0 = &r.0[1..];
    assert_eq!(r.u32(), 2);
    assert_eq!(r.u32(), 0);
    assert_eq!(r.0[0], 1);
    r.0 = &r.0[1..];
    assert_eq!(r.u32(), 0);
    assert!(r.0.is_empty());
}

#[tokio::test]
async fn a_large_library_arrives_in_pieces_and_reports_progress() {
    let (server, _) = fake_server().await;
    let alice = browser(&server, Duration::from_secs(20)).await;
    let peer = RawPeer::join(&server, "slskd").await;
    let asking = alice.clone();
    let browse = tokio::spawn(async move { asking.browse("slskd").await });
    let mut link = peer.accept().await;
    reply_to(&mut link, 4).await;

    let reply = frame(5, &listing_of(2_000, 100));
    let (first, rest) = reply.split_at(reply.len() / 2);
    link.write_all(first).await.unwrap();
    let mut seen = None;
    for _ in 0..100 {
        if let Some(BrowseStage::Receiving { received, total }) = alice.browse_stage("slskd") {
            seen = Some((received, total));
            if received + 4 >= first.len() as u64 - 4 {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (received, total) = seen.expect("no progress was reported");
    assert!(received > 0 && received < total, "{received}/{total}");
    assert_eq!(total, reply.len() as u64 - 4);

    link.write_all(rest).await.unwrap();
    let dirs = tokio::time::timeout(Duration::from_secs(30), browse)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(dirs.len(), 2_000);
    assert_eq!(
        dirs.iter().map(|dir| dir.files.len()).sum::<usize>(),
        200_000
    );
    assert!(alice.browse_stage("slskd").is_none());
}

#[tokio::test]
async fn a_silent_peer_times_out_after_one_fresh_connection() {
    let (server, _) = fake_server().await;
    let alice = browser(&server, Duration::from_millis(600)).await;
    let peer = RawPeer::join(&server, "mute").await;
    let asking = alice.clone();
    let browse = tokio::spawn(async move { asking.browse("mute").await });
    let mut first = peer.accept().await;
    reply_to(&mut first, 4).await;
    let mut second = peer.accept().await;
    reply_to(&mut second, 4).await;
    let error = tokio::time::timeout(Duration::from_secs(10), browse)
        .await
        .expect("browse hung")
        .unwrap()
        .unwrap_err();
    assert!(matches!(error, SlskError::Timeout(_)), "{error}");
    assert!(alice.browse_stage("mute").is_none());
}

#[tokio::test]
async fn a_closed_connection_is_retried_once_then_reported() {
    let (server, _) = fake_server().await;
    let alice = browser(&server, Duration::from_secs(20)).await;
    let peer = RawPeer::join(&server, "slskd").await;

    let asking = alice.clone();
    let browse = tokio::spawn(async move { asking.browse("slskd").await });
    let mut first = peer.accept().await;
    reply_to(&mut first, 4).await;
    drop(first);
    let mut second = peer.accept().await;
    reply_to(&mut second, 4).await;
    second
        .write_all(&frame(5, &listing_of(1, 1)))
        .await
        .unwrap();
    assert_eq!(browse.await.unwrap().unwrap().len(), 1);
    drop(second);
    tokio::time::sleep(Duration::from_millis(200)).await;

    let asking = alice.clone();
    let browse = tokio::spawn(async move { asking.browse("slskd").await });
    for _ in 0..2 {
        let mut link = peer.accept().await;
        reply_to(&mut link, 4).await;
    }
    let error = tokio::time::timeout(Duration::from_secs(10), browse)
        .await
        .expect("browse hung")
        .unwrap()
        .unwrap_err();
    assert!(matches!(error, SlskError::Closed(_)), "{error}");
}

#[tokio::test]
async fn cancelling_a_browse_stops_it_and_the_transfer() {
    let (server, _) = fake_server().await;
    let alice = browser(&server, Duration::from_secs(20)).await;
    let peer = RawPeer::join(&server, "slskd").await;
    let asking = alice.clone();
    let browse = tokio::spawn(async move { asking.browse("slskd").await });
    let mut link = peer.accept().await;
    reply_to(&mut link, 4).await;
    let reply = frame(5, &listing_of(100, 100));
    link.write_all(&reply[..64]).await.unwrap();
    for _ in 0..100 {
        if matches!(
            alice.browse_stage("slskd"),
            Some(BrowseStage::Receiving { .. })
        ) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    browse.abort();
    assert!(browse.await.unwrap_err().is_cancelled());
    assert!(alice.browse_stage("slskd").is_none());
    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), link.read_to_end(&mut rest))
        .await
        .expect("the connection stayed open")
        .unwrap();
}

#[tokio::test]
async fn an_oversized_library_is_refused_without_waiting_for_it() {
    let (server, _) = fake_server().await;
    let alice = browser(&server, Duration::from_secs(20)).await;
    let peer = RawPeer::join(&server, "slskd").await;
    let asking = alice.clone();
    let browse = tokio::spawn(async move { asking.browse("slskd").await });
    let mut link = peer.accept().await;
    reply_to(&mut link, 4).await;
    let mut header = (1u32 << 30).to_le_bytes().to_vec();
    header.extend_from_slice(&5u32.to_le_bytes());
    link.write_all(&header).await.unwrap();
    let error = tokio::time::timeout(Duration::from_secs(5), browse)
        .await
        .expect("browse hung")
        .unwrap()
        .unwrap_err();
    assert!(matches!(error, SlskError::ShareListTooLarge), "{error}");
}

#[tokio::test]
async fn a_queued_download_survives_the_uploader_closing_the_idle_connection() {
    let (server, _) = fake_server().await;
    let alice = Session::connect(config(&server, "alice", true, SharedIndex::new()))
        .await
        .unwrap();
    let mut uploader = RawPeer::join(&server, "slskd").await;
    let out = tempfile::tempdir().unwrap();
    let (job, _) = job("slskd", SONG, out.path());
    let asking = alice.clone();
    let download = tokio::spawn(async move { asking.download(job).await });

    let mut link = uploader.accept().await;
    reply_to(&mut link, 43).await;
    drop(link);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(!download.is_finished());

    let mut link = uploader.connect_direct("alice", "slskd").await;
    let mut request = 1u32.to_le_bytes().to_vec();
    request.extend_from_slice(&4242u32.to_le_bytes());
    put_str(&mut request, SONG);
    request.extend_from_slice(&5u64.to_le_bytes());
    link.write_all(&frame(40, &request)).await.unwrap();
    let answer = reply_to(&mut link, 41).await;
    assert_eq!(answer[4], 1);

    let mut file = uploader.connect_kind("alice", "slskd", "F").await;
    file.write_all(&4242u32.to_le_bytes()).await.unwrap();
    let mut offset = [0u8; 8];
    file.read_exact(&mut offset).await.unwrap();
    assert_eq!(u64::from_le_bytes(offset), 0);
    file.write_all(b"hello").await.unwrap();
    let path = tokio::time::timeout(Duration::from_secs(10), download)
        .await
        .expect("download hung")
        .unwrap()
        .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"hello");
}

async fn queued_behind_one_upload(
    files: usize,
    queue_limit: usize,
) -> (
    TempDir,
    TempDir,
    Arc<SharedIndex>,
    Session,
    Vec<tokio::task::JoinHandle<Result<PathBuf, SlskError>>>,
    Vec<CancellationToken>,
) {
    let (server, _) = fake_server().await;
    let (keep, shares) = many_files_library(files);
    let mut held = config(&server, "alice", true, shares.clone());
    held.upload_slots = 1;
    held.max_queued_per_user = 8;
    // Slow enough that the first upload cannot finish while the test runs
    held.upload_throttle = Some(Arc::new(risuko_util::limiter::Throttle::new(
        Arc::new(risuko_util::limiter::RateLimiter::new(1_000)),
        Arc::new(risuko_util::limiter::RateLimiter::unlimited()),
    )));
    let alice = Session::connect(held).await.unwrap();
    alice.set_max_queued_per_user(queue_limit);
    let bob = Session::connect(config(&server, "bob", true, SharedIndex::new()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let out = tempfile::tempdir().unwrap();
    let mut tasks = Vec::new();
    let mut cancels = Vec::new();
    for n in 0..files {
        let job = named_job(
            "alice",
            &format!("Music\\Album\\song{n}.bin"),
            out.path(),
            &format!("f{n}.bin"),
        );
        cancels.push(job.cancel.clone());
        let phase = job.phase.clone();
        let session = bob.clone();
        tasks.push(tokio::spawn(async move { session.download(job).await }));
        // One upload holds the slot, the next ones queue behind it and the rest are told to retry
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let uploads = alice.uploads();
                let settled = if n <= queue_limit {
                    uploads.len() == n + 1
                } else {
                    *phase.lock().unwrap() == DownloadPhase::Retrying
                };
                if settled && matches!(uploads.first(), Some(u) if u.state == UploadState::Active) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the upload was never queued or refused");
    }
    (keep, out, shares, alice, tasks, cancels)
}

async fn refusal(task: tokio::task::JoinHandle<Result<PathBuf, SlskError>>) -> String {
    let result = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("the downloader was never told")
        .unwrap();
    match result {
        Err(SlskError::Denied(reason)) => reason,
        other => panic!("unexpected result {other:?}"),
    }
}

#[tokio::test]
async fn removing_a_queued_upload_tells_the_downloader() {
    let (_keep, _out, _shares, alice, mut tasks, cancels) = queued_behind_one_upload(2, 8).await;
    assert_eq!(alice.uploads().len(), 2);
    assert!(alice.cancel_upload("bob", "Music\\Album\\song1.bin"));
    assert_eq!(refusal(tasks.pop().unwrap()).await, "Cancelled");
    for cancel in cancels {
        cancel.cancel();
    }
}

#[tokio::test]
async fn a_folder_that_stops_being_shared_stops_uploading() {
    let (_keep, _out, shares, alice, tasks, _cancels) = queued_behind_one_upload(2, 8).await;
    shares.rescan(&[]);
    alice.set_sharing(true);
    for task in tasks {
        assert_eq!(refusal(task).await, "File not shared.");
    }
    assert!(alice.uploads().is_empty(), "{:?}", alice.uploads());
}

#[tokio::test]
async fn a_lower_queue_limit_applies_to_the_running_session() {
    let (_keep, _out, _shares, alice, _tasks, cancels) = queued_behind_one_upload(3, 1).await;
    assert_eq!(alice.uploads().len(), 2, "{:?}", alice.uploads());
    for cancel in cancels {
        cancel.cancel();
    }
}

#[tokio::test]
async fn concurrent_browses_share_one_request_and_both_complete() {
    let (server, _) = fake_server().await;
    let alice = browser(&server, Duration::from_secs(10)).await;
    let peer = RawPeer::join(&server, "slskd").await;
    let first = tokio::spawn({
        let s = alice.clone();
        async move { s.browse("slskd").await }
    });
    let second = tokio::spawn({
        let s = alice.clone();
        async move { s.browse("slskd").await }
    });
    let mut link = peer.accept().await;
    reply_to(&mut link, 4).await;
    link.write_all(&frame(5, &listing_of(2, 3))).await.unwrap();
    let (r1, r2) = tokio::time::timeout(Duration::from_secs(10), async {
        (
            first.await.unwrap().unwrap(),
            second.await.unwrap().unwrap(),
        )
    })
    .await
    .expect("concurrent browses timed out");
    assert_eq!(r1.len(), 2);
    assert_eq!(r1, r2);
}

#[tokio::test]
async fn dropping_session_releases_the_listening_port() {
    let (server, _) = fake_server().await;
    let session = Session::connect(config(&server, "alice", true, SharedIndex::new()))
        .await
        .unwrap();
    let port = session.listening_port().expect("expected listening port");
    drop(session);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if tokio::net::TcpListener::bind(("0.0.0.0", port))
                .await
                .is_ok()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("listener was not released after dropping Session");
}

#[tokio::test]
async fn clear_upload_queue_keeps_active_upload_and_cancels_queued() {
    let (_keep, _out, _shares, alice, mut tasks, cancels) = queued_behind_one_upload(2, 8).await;
    assert_eq!(alice.uploads().len(), 2);
    alice.clear_upload_queue();
    assert_eq!(refusal(tasks.pop().unwrap()).await, "Cancelled");
    let remaining = alice.uploads();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].state, UploadState::Active);
    for cancel in cancels {
        cancel.cancel();
    }
}

#[tokio::test]
async fn shares_changed_retires_stale_uploads() {
    let (_keep, _out, shares, alice, tasks, _cancels) = queued_behind_one_upload(2, 8).await;
    shares.rescan(&[]);
    alice.shares_changed();
    for task in tasks {
        assert_eq!(refusal(task).await, "File not shared.");
    }
    assert!(alice.uploads().is_empty());
}

#[tokio::test]
async fn transfer_request_direction_zero_reports_unshared_accurately() {
    let (server, _) = fake_server().await;
    let (_keep, shares) = library(b"abc");
    let _alice = Session::connect(config(&server, "alice", true, shares))
        .await
        .unwrap();
    let mut peer = RawPeer::join(&server, "slskd").await;
    let mut link = peer.connect_direct("alice", "slskd").await;
    let mut req = Vec::new();
    req.extend_from_slice(&0u32.to_le_bytes());
    req.extend_from_slice(&77u32.to_le_bytes());
    put_str(&mut req, "Music\\missing.flac");
    link.write_all(&frame(40, &req)).await.unwrap();
    let body = reply_to(&mut link, 41).await;
    let mut r = Reader(&body);
    assert_eq!(r.u32(), 77);
    assert_eq!(r.0[0], 0);
    r.0 = &r.0[1..];
    assert_eq!(r.str(), "File not shared.");
}
