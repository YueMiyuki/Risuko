use std::sync::atomic::AtomicBool;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout, Duration, Instant};

use super::server_walk::{SERVER_DWELL, SERVER_PASS_PAUSE};
use super::*;
use crate::kad::KadState;
use crate::protocol::Ed2kPacket;

const OP_ID_CHANGE: u8 = 0x40;
const HASH_LINK: &str = "ed2k://|file|test.bin|1|0123456789abcdef0123456789abcdef|/";

struct Running {
    task: tokio::task::JoinHandle<Result<Ed2kCompleted, String>>,
    cancel: CancellationToken,
    connections: Arc<AtomicU32>,
    kad_status: Arc<risuko_util::sync::Mutex<Option<KadLookupStatus>>>,
}

impl Running {
    async fn cancelled(self) {
        self.cancel.cancel();
        assert_eq!(self.task.await.unwrap().unwrap_err(), "cancelled");
    }

    async fn error(self) -> String {
        timeout(Duration::from_secs(5), self.task)
            .await
            .expect("the task ends")
            .unwrap()
            .unwrap_err()
    }
}

fn start(
    dir: &Path,
    servers: Vec<String>,
    sources: &str,
    proxy: risuko_http::ProxyConnector,
) -> Running {
    let link = crate::parse_ed2k_link(&format!("{HASH_LINK}{sources}")).unwrap();
    let target = partial::PathClaim::acquire(&dir.join("test.bin")).unwrap();
    let cancel = CancellationToken::new();
    let connections = Arc::new(AtomicU32::new(7));
    let kad_status = Arc::new(risuko_util::sync::Mutex::new(None));
    let (token, shown, status) = (cancel.clone(), connections.clone(), kad_status.clone());
    let task = tokio::spawn(async move {
        run_ed2k_download_with_proxy(
            &link,
            target,
            true,
            servers,
            4662,
            None,
            None,
            status,
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            shown,
            token,
            proxy,
            Throttle::unlimited(),
            None,
        )
        .await
    });
    Running {
        task,
        cancel,
        connections,
        kad_status,
    }
}

fn direct() -> risuko_http::ProxyConnector {
    risuko_http::ProxyConnector::direct()
}

// logs every client in and then either stays quiet or hangs up
async fn fake_server(stay: bool) -> (String, mpsc::UnboundedReceiver<Instant>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let (logins, seen) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let _ = logins.send(Instant::now());
            let mut scratch = [0u8; 512];
            let _ = stream.read(&mut scratch).await;
            let id = Ed2kPacket::edonkey(OP_ID_CHANGE, vec![1, 0, 0, 0]);
            let _ = stream.write_all(&id.encode()).await;
            if !stay {
                let _ = stream.shutdown().await;
            }
            // closing with unread data resets the connection and can lose the login answer
            tokio::spawn(
                async move { while stream.read(&mut scratch).await.is_ok_and(|n| n > 0) {} },
            );
        }
    });
    (addr, seen)
}

async fn next_login(logins: &mut mpsc::UnboundedReceiver<Instant>) -> Instant {
    timeout(Duration::from_secs(5), logins.recv())
        .await
        .expect("a login in time")
        .expect("the fake server is running")
}

#[tokio::test]
async fn a_new_partial_records_its_owner_and_reports_kad_as_off() {
    let dir = tempfile::tempdir().unwrap();
    let link = crate::parse_ed2k_link(HASH_LINK).unwrap();
    let target = dir.path().join("test.bin");
    let running = start(dir.path(), vec!["127.0.0.1:1".into()], "", direct());
    let status = running.kad_status.clone();
    assert!(running.error().await.contains("Failed to connect"));
    assert!(partial::part_path(&target).exists());
    assert!(partial::load_met(&partial::met_path(&target), &link).is_some());
    assert_eq!(status.lock().as_ref().unwrap().state, KadState::Disabled);
}

#[tokio::test]
async fn a_partial_without_a_record_is_never_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("test.bin");
    std::fs::write(partial::part_path(&target), b"foreign").unwrap();
    let running = start(dir.path(), Vec::new(), "", direct());
    assert!(running
        .error()
        .await
        .contains("belongs to another download"));
    assert_eq!(
        std::fs::read(partial::part_path(&target)).unwrap(),
        b"foreign"
    );
    assert!(!partial::met_path(&target).exists());
}

#[tokio::test]
async fn a_server_without_sources_is_left_and_the_list_starts_over() {
    let dir = tempfile::tempdir().unwrap();
    let (first, mut first_logins) = fake_server(true).await;
    let (second, mut second_logins) = fake_server(true).await;
    let download = start(dir.path(), vec![first, second], "", direct());
    let began = next_login(&mut first_logins).await;
    next_login(&mut second_logins).await;
    let again = next_login(&mut first_logins).await;
    assert!(again - began >= SERVER_DWELL + SERVER_PASS_PAUSE);
    download.cancelled().await;
}

#[tokio::test]
async fn a_server_is_kept_once_any_source_was_found() {
    let dir = tempfile::tempdir().unwrap();
    let (first, mut first_logins) = fake_server(true).await;
    let (second, mut second_logins) = fake_server(true).await;
    let servers = vec![first, second];
    let download = start(dir.path(), servers, "|sources,127.0.0.1:9|/", direct());
    next_login(&mut first_logins).await;
    sleep(SERVER_DWELL * 3).await;
    assert!(second_logins.try_recv().is_err());
    download.cancelled().await;
}

#[tokio::test]
async fn the_only_server_is_reconnected_after_a_pause_and_not_left_while_up() {
    let dir = tempfile::tempdir().unwrap();
    let (dropping, mut logins) = fake_server(false).await;
    let download = start(dir.path(), vec![dropping], "", direct());
    let first = next_login(&mut logins).await;
    let second = next_login(&mut logins).await;
    assert!(second - first >= SERVER_PASS_PAUSE);
    download.cancelled().await;

    let dir = tempfile::tempdir().unwrap();
    let (staying, mut logins) = fake_server(true).await;
    let download = start(dir.path(), vec![staying], "", direct());
    next_login(&mut logins).await;
    sleep(SERVER_DWELL + SERVER_PASS_PAUSE * 2).await;
    assert!(logins.try_recv().is_err());
    download.cancelled().await;
}

#[tokio::test]
async fn a_download_nobody_has_ends_only_when_no_server_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let (dropping, mut logins) = fake_server(false).await;
    let download = start(dir.path(), vec![dropping.clone()], "", direct());
    for _ in 0..3 {
        next_login(&mut logins).await;
    }
    download.error().await;
    assert!(logins.try_recv().is_err());

    let dir = tempfile::tempdir().unwrap();
    let (staying, mut logins) = fake_server(true).await;
    let download = start(dir.path(), vec![dropping, staying], "", direct());
    for _ in 0..5 {
        next_login(&mut logins).await;
    }
    assert!(!download.task.is_finished());
    download.cancelled().await;
}

#[tokio::test]
async fn progress_is_published_while_a_server_connect_hangs() {
    let dir = tempfile::tempdir().unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("socks5://{}", proxy.local_addr().unwrap());
    let answered = Arc::new(AtomicBool::new(false));
    let seen = answered.clone();
    let holding = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = proxy.accept().await {
            seen.store(true, Ordering::Relaxed);
            held.push(stream);
        }
    });
    let connector = risuko_http::ProxyConnector::from_proxy(risuko_http::Proxy::all(url).unwrap());
    let download = start(dir.path(), vec!["127.0.0.1:1".into()], "", connector);
    sleep(Duration::from_millis(1500)).await;
    assert!(answered.load(Ordering::Relaxed));
    assert_eq!(download.connections.load(Ordering::Relaxed), 0);
    download.cancelled().await;
    holding.abort();
}
