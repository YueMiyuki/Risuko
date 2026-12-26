use std::sync::atomic::AtomicUsize;

use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;
use crate::engine::upload::{PostUploadAction, WebdavConfig};
use crate::traits::{FileStorage, NoopEventSink};

type Act = Box<dyn FnOnce() + Send>;

enum Reply {
    Status(&'static str),
    After(Act, &'static str),
    Never,
}

// A WebDAV server that answers each request with the next reply of the script
struct Harness {
    dir: TempDir,
    mgr: Arc<UploadSinkManager>,
    script: Arc<Mutex<VecDeque<Reply>>>,
    requests: Arc<AtomicUsize>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn answer(
    mut socket: tokio::net::TcpStream,
    script: Arc<Mutex<VecDeque<Reply>>>,
    requests: Arc<AtomicUsize>,
) {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let Ok(byte) = socket.read_u8().await else {
            return;
        };
        head.push(byte);
    }
    let length = String::from_utf8_lossy(&head)
        .to_ascii_lowercase()
        .lines()
        .find_map(|line| line.strip_prefix("content-length:")?.trim().parse().ok())
        .unwrap_or(0);
    let body = &mut (&mut socket).take(length);
    let _ = tokio::io::copy(body, &mut tokio::io::sink()).await;
    requests.fetch_add(1, Ordering::SeqCst);
    let reply = script.lock().unwrap().pop_front();
    let status = match reply {
        Some(Reply::Status(status)) => status,
        Some(Reply::After(act, status)) => {
            act();
            status
        }
        Some(Reply::Never) | None => std::future::pending().await,
    };
    let reply = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let _ = socket.write_all(reply.as_bytes()).await;
}

impl Harness {
    async fn new(post_action: PostUploadAction, replies: Vec<Reply>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let script = Arc::new(Mutex::new(VecDeque::from(replies)));
        let requests = Arc::new(AtomicUsize::new(0));
        let (replies, counted) = (script.clone(), requests.clone());
        let server = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(answer(socket, replies.clone(), counted.clone()));
            }
        });
        let dir = TempDir::new().unwrap();
        let storage = Arc::new(FileStorage::new(dir.path().to_path_buf()));
        let mgr = Arc::new(UploadSinkManager::new(storage, Arc::new(NoopEventSink)));
        mgr.add_sink(UploadSinkRecord {
            id: String::new(),
            label: "Test".into(),
            config: SinkConfig::Webdav(WebdavConfig {
                endpoint,
                base_path: String::new(),
                username: String::new(),
                password: String::new(),
                insecure: false,
            }),
            post_action,
            move_target: Some(dir.path().join("moved")),
            created_at: 0,
            last_used_at: None,
        })
        .await
        .unwrap();
        Self {
            dir,
            mgr,
            script,
            requests,
            server,
        }
    }

    fn then(&self, reply: Reply) {
        self.script.lock().unwrap().push_back(reply);
    }

    fn local(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    async fn enqueue(&self, name: &str) -> String {
        let path = self.local(name);
        std::fs::write(&path, b"payload").unwrap();
        self.mgr
            .enqueue_for_file(name, path, name.to_string(), "http", false)
            .await;
        let jobs = self.mgr.list_jobs().await;
        jobs.into_iter().find(|job| job.gid == name).unwrap().id
    }

    async fn job(&self, id: &str) -> UploadJob {
        let jobs = self.mgr.list_jobs().await;
        jobs.into_iter().find(|job| job.id == id).unwrap()
    }

    async fn until(&self, mut done: impl AsyncFnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(30), async {
            while !done().await {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("never happened");
    }

    async fn finished(&self, id: &str) -> UploadJob {
        self.until(async || !self.mgr.has_pending_jobs().await)
            .await;
        self.job(id).await
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

const BUSY: Reply = Reply::Status("503 Service Unavailable");

#[tokio::test]
async fn a_server_fault_is_retried_and_then_given_up() {
    let replies = vec![BUSY, Reply::Status("201 Created")];
    let h = Harness::new(PostUploadAction::Keep, replies).await;
    let id = h.enqueue("ep01.mkv").await;
    let job = h.finished(&id).await;
    assert_eq!((job.status, job.error), (JobStatus::Complete, None));
    assert_eq!((job.uploaded, h.requests()), (7, 2));

    for _ in 0..MAX_UPLOAD_ATTEMPTS {
        h.then(Reply::Status("503 Service Unavailable"));
    }
    let started = std::time::Instant::now();
    let id = h.enqueue("ep02.mkv").await;
    let job = h.finished(&id).await;
    assert_eq!(job.status, JobStatus::Failed);
    assert!(job.error.unwrap().contains("503"));
    assert_eq!(h.requests(), 2 + MAX_UPLOAD_ATTEMPTS as usize);
    assert!(started.elapsed() >= RETRY_STEP * 3);
}

#[tokio::test]
async fn a_refused_file_stays_and_an_uploaded_one_is_moved() {
    let replies = vec![Reply::Status("403 Forbidden"), Reply::Status("201 Created")];
    let h = Harness::new(PostUploadAction::Move, replies).await;
    let refused = h.enqueue("ep01.mkv").await;
    assert_eq!(h.finished(&refused).await.status, JobStatus::Failed);
    assert_eq!(h.requests(), 1);
    assert!(h.local("ep01.mkv").exists());

    let sent = h.enqueue("ep02.mkv").await;
    assert_eq!(h.finished(&sent).await.status, JobStatus::Complete);
    assert!(!h.local("ep02.mkv").exists());
    assert_eq!(
        std::fs::read(h.local("moved/ep02.mkv")).unwrap(),
        b"payload"
    );

    std::fs::remove_dir_all(h.local("moved")).unwrap();
    std::fs::write(h.local("moved"), b"not a folder").unwrap();
    h.then(Reply::Status("201 Created"));
    let stuck = h.enqueue("ep03.mkv").await;
    let job = h.finished(&stuck).await;
    assert_eq!(job.status, JobStatus::Complete);
    assert!(job.error.unwrap().contains("could not be moved"));
    assert!(h.local("ep03.mkv").exists());
}

#[tokio::test]
async fn a_file_that_changes_under_the_upload_is_sent_again_before_it_is_deleted() {
    let h = Harness::new(PostUploadAction::Trash, Vec::new()).await;
    let path = h.local("log.txt");
    let grow = Box::new(move || std::fs::write(path, b"payload and more").unwrap());
    h.then(Reply::After(grow, "201 Created"));
    h.then(Reply::Status("201 Created"));
    let id = h.enqueue("log.txt").await;

    let job = h.finished(&id).await;
    assert_eq!(job.status, JobStatus::Complete);
    assert_eq!((job.size, h.requests()), (16, 2));
    assert!(!h.local("log.txt").exists());
}

#[tokio::test]
async fn cancelled_uploads_free_their_worker_and_keep_the_file() {
    let h = Harness::new(PostUploadAction::Trash, vec![Reply::Never]).await;
    let mut running = Vec::new();
    // Two workers by default, so the third has to wait
    for name in ["a", "b", "c"] {
        if name == "b" {
            h.then(Reply::Never);
        }
        running.push(h.enqueue(name).await);
    }
    h.until(async || h.requests() == 2).await;
    assert_eq!(h.job(&running[2]).await.status, JobStatus::Queued);

    h.mgr.cancel_job(&running[2]).await.unwrap();
    assert_eq!(h.job(&running[2]).await.status, JobStatus::Cancelled);
    assert!(h.mgr.cancel_job(&running[2]).await.is_err());
    for id in &running[..2] {
        h.mgr.cancel_job(id).await.unwrap();
    }
    assert_eq!(h.finished(&running[0]).await.status, JobStatus::Cancelled);
    assert!(h.local("a").exists());

    h.then(Reply::Status("201 Created"));
    let next = h.enqueue("d").await;
    assert_eq!(h.finished(&next).await.status, JobStatus::Complete);
    assert_eq!(h.requests(), 3);

    h.mgr.clear_history().await;
    assert!(h.mgr.list_jobs().await.is_empty());
}

struct Counter(AtomicUsize);

impl EventSink for Counter {
    fn emit(&self, _: AppEvent) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test(start_paused = true)]
async fn changes_are_announced_once_per_second_and_the_last_one_is_not_lost() {
    let counter = Arc::new(Counter(AtomicUsize::new(0)));
    let announcer = Announcer::new(counter.clone());
    for _ in 0..50 {
        announcer.announce();
    }
    assert_eq!(counter.0.load(Ordering::SeqCst), 1);
    tokio::time::sleep(ANNOUNCE_GAP * 3).await;
    assert_eq!(counter.0.load(Ordering::SeqCst), 2);
}
