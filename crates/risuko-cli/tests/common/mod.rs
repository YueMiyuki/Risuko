#![allow(dead_code)]

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const SECRET: &str = "kill-and-resume";

pub fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.extend_from_slice(&state.to_le_bytes());
    }
    out.truncate(len);
    out
}

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub fn free_port() -> u16 {
    risuko_util::free_test_port().expect("a free test port")
}

#[derive(Default)]
pub struct Served {
    pub bytes: AtomicU64,
    pub connections: AtomicU64,
    pub requests: AtomicU64,
}

pub struct Origin {
    pub port: u16,
    pub served: Arc<Served>,
}

impl Origin {
    pub fn start(files: HashMap<String, Arc<Vec<u8>>>, pause: Duration) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = Arc::new(Served::default());
        let files = Arc::new(files);
        let stats = served.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (files, stats) = (files.clone(), stats.clone());
                std::thread::spawn(move || {
                    let _ = serve(stream, &files, &stats, pause);
                });
            }
        });
        Self { port, served }
    }

    pub fn url(&self, name: &str) -> String {
        format!("http://127.0.0.1:{}/{name}", self.port)
    }
}

pub fn read_head(stream: &mut TcpStream) -> std::io::Result<Option<String>> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte)? == 0 {
            return Ok(None);
        }
        head.push(byte[0]);
    }
    Ok(Some(String::from_utf8_lossy(&head).into_owned()))
}

fn serve(
    mut stream: TcpStream,
    files: &HashMap<String, Arc<Vec<u8>>>,
    stats: &Served,
    pause: Duration,
) -> std::io::Result<()> {
    stats.connections.fetch_add(1, Ordering::Relaxed);
    while let Some(head) = read_head(&mut stream)? {
        stats.requests.fetch_add(1, Ordering::Relaxed);
        let mut words = head.split_whitespace();
        let method = words.next().unwrap_or_default();
        let path = words.next().unwrap_or_default();
        let path = path.trim_start_matches('/').split('?').next().unwrap();
        let Some(body) = files.get(path) else {
            stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")?;
            continue;
        };
        let last = body.len() - 1;
        let range = head.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            let (start, end) = value.trim().strip_prefix("bytes=")?.split_once('-')?;
            let end = end.parse().unwrap_or(last).min(last);
            name.eq_ignore_ascii_case("range")
                .then_some((start.parse::<usize>().ok()?, end))
        });
        let (start, end) = range.unwrap_or((0, last));
        let status = if range.is_some() {
            format!(
                "206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}",
                body.len()
            )
        } else {
            "200 OK".to_string()
        };
        let length = end + 1 - start;
        write!(
            stream,
            "HTTP/1.1 {status}\r\nETag: \"v1\"\r\nAccept-Ranges: bytes\r\nContent-Length: {length}\r\n\r\n"
        )?;
        if method == "HEAD" {
            continue;
        }
        for part in body[start..=end].chunks(64 * 1024) {
            stream.write_all(part)?;
            stats.bytes.fetch_add(part.len() as u64, Ordering::Relaxed);
            std::thread::sleep(pause);
        }
    }
    Ok(())
}

pub struct Engine {
    home: PathBuf,
    port: u16,
    child: Option<Child>,
}

impl Engine {
    pub fn new(home: &Path, downloads: &Path) -> Self {
        let config = if cfg!(target_os = "macos") {
            home.join("Library/Application Support/app.risuko.Risuko")
        } else {
            home.join(".config/app.risuko.Risuko")
        };
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(downloads).unwrap();
        let port = free_port();
        let system = json!({
            "dir": downloads,
            "rpc-listen-port": port,
            "rpc-secret": SECRET,
            "rpc-secret-initialized": true,
            "listen-port": free_port(),
            "dht-listen-port": free_port(),
            "bt-enable-upnp": false,
            "bt-enable-lsd": false,
            "ed2k-enable-kad": false,
            "ed2k-enable-upload": false,
            "ed2k-server": "",
        });
        std::fs::write(config.join("system.json"), system.to_string()).unwrap();
        Self {
            home: home.to_path_buf(),
            port,
            child: None,
        }
    }

    pub fn start(&mut self) {
        let child = Command::new(env!("CARGO_BIN_EXE_risuko"))
            .args(["serve", "--rpc-port", &self.port.to_string()])
            .env("HOME", &self.home)
            .env_remove("XDG_CONFIG_HOME")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        self.child = Some(child);
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.call("getVersion", json!([])).is_err() {
            assert!(Instant::now() < deadline, "the engine never came up");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn kill(&mut self) {
        let mut child = self.child.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let mut all = vec![json!(format!("token:{SECRET}"))];
        all.extend(params.as_array().unwrap().iter().cloned());
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": format!("aria2.{method}"),
            "params": all,
        })
        .to_string();
        let exchange = || -> std::io::Result<String> {
            let mut stream = TcpStream::connect(("127.0.0.1", self.port))?;
            write!(
                stream,
                "POST /jsonrpc HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )?;
            let mut reply = String::new();
            stream.read_to_string(&mut reply)?;
            Ok(reply)
        };
        let reply = exchange().map_err(|e| e.to_string())?;
        let (_, body) = reply.split_once("\r\n\r\n").ok_or("no body")?;
        let (from, to) = body.find('{').zip(body.rfind('}')).ok_or("no JSON")?;
        let mut reply: Value = serde_json::from_str(&body[from..=to]).map_err(|e| e.to_string())?;
        match reply.get("error") {
            Some(error) => Err(error.to_string()),
            None => Ok(reply["result"].take()),
        }
    }

    pub fn status(&self, gid: &str) -> Option<String> {
        let task = self.call("tellStatus", json!([gid, ["status"]])).ok()?;
        Some(task["status"].as_str()?.to_string())
    }

    // A task added less than a second before the kill may not be in the saved session yet
    pub fn resume(&self, gid: &str, add: impl Fn(&Self) -> String) -> String {
        if self.status(gid).is_none() {
            return add(self);
        }
        let _ = self.call("unpause", json!([gid]));
        gid.to_string()
    }

    pub fn wait_until_complete(&self, gid: &str) {
        self.wait_until(gid, Duration::from_millis(20), |status| {
            status == Some("complete")
        });
    }

    pub fn wait_until(
        &self,
        gid: &str,
        every: Duration,
        mut reached: impl FnMut(Option<&str>) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let status = self.status(gid);
            if reached(status.as_deref()) {
                return;
            }
            if status.as_deref() == Some("error") {
                let task = self.call("tellStatus", json!([gid, ["errorMessage"]]));
                panic!("the download failed: {task:?}");
            }
            assert!(Instant::now() < deadline, "stuck as {status:?}");
            std::thread::sleep(every);
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
