use std::net::SocketAddr;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::MutexGuard;

use super::*;
use crate::ENGINE_TESTS;

pub(super) struct TestCore {
    pub(super) core: Arc<RisukoCore>,
    pub(super) mgr: Arc<TaskManager>,
    pub(super) dir: tempfile::TempDir,
    _turn: MutexGuard<'static, ()>,
}

impl TestCore {
    pub(super) async fn start() -> Self {
        let turn = ENGINE_TESTS.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let (core, _) = core_open_to_websites(&dir).await;
        core.start_engine().await.unwrap();
        Self {
            core,
            mgr: manager().await.unwrap(),
            dir,
            _turn: turn,
        }
    }

    pub(super) fn options(&self, more: Value) -> TaskOptions {
        let mut options = json!({ "dir": self.dir.path().to_string_lossy(), "split": "1" });
        let options = options.as_object_mut().unwrap();
        options.extend(more.as_object().unwrap().clone());
        std::mem::take(options)
    }

    pub(super) async fn add(&self, link: String, more: Value) -> String {
        let added = self.core.add_links(vec![link], &[], self.options(more));
        added.await.unwrap().remove(0)
    }

    pub(super) async fn status(&self, gid: &str) -> Option<engine::task::TaskStatus> {
        self.mgr.read_task(gid, |task| task.status).await
    }

    pub(super) async fn stop(self) {
        let _ = self.core.stop_engine().await;
    }
}

pub(super) async fn until(what: &str, mut is_so: impl AsyncFnMut() -> bool) {
    let wait = async {
        while !is_so().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let waited = tokio::time::timeout(Duration::from_secs(20), wait).await;
    waited.unwrap_or_else(|_| panic!("waited in vain: {what}"));
}

pub(super) struct Served {
    pub(super) name: &'static str,
    pub(super) length: usize,
    pub(super) body: Vec<u8>,
}

// A body shorter than its length keeps the download waiting
pub(super) async fn serve(files: Vec<Served>) -> SocketAddr {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = server.local_addr().unwrap();
    let files = Arc::new(files);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = server.accept().await {
            let files = files.clone();
            tokio::spawn(async move {
                let mut head = [0u8; 2048];
                let read = stream.read(&mut head).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&head[..read]);
                let is_wanted = |file: &&Served| head.starts_with(&format!("GET /{} ", file.name));
                let Some(file) = files.iter().find(is_wanted) else {
                    return;
                };
                let answer = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", file.length);
                let _ = stream.write_all(answer.as_bytes()).await;
                let _ = stream.write_all(&file.body).await;
                std::future::pending::<()>().await;
            });
        }
    });
    address
}

pub(super) async fn core_open_to_websites(tmp: &tempfile::TempDir) -> (Arc<RisukoCore>, u16) {
    let core =
        RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false).unwrap();
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let free_port = free.local_addr().unwrap().port();
    drop(free);
    let opened = json!({
        "rpc-secret": "",
        "rpc-allow-origin-all": true,
        "rpc-listen-port": free_port,
    });
    core.save_preference(opened, true).await.unwrap();
    (core, free_port)
}
