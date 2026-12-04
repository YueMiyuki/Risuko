use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{ShellBus, ShellCommand};

const INSTANCE_FILE: &str = "desktop-instance.json";

#[derive(Serialize, Deserialize)]
struct InstanceLock {
    port: u16,
    token: String,
    pid: u32,
}

#[derive(Serialize, Deserialize)]
struct ForwardPayload {
    token: String,
    args: Vec<String>,
}

pub struct SingleInstanceGuard {
    lock_path: PathBuf,
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.lock_path);
    }
}

fn lock_file_path(config_dir: &Path) -> PathBuf {
    config_dir.join(INSTANCE_FILE)
}

fn random_token() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{:x}-{:x}", std::process::id(), now)
}

pub fn try_forward_to_existing(config_dir: &Path, args: &[String]) -> bool {
    let path = lock_file_path(config_dir);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return false;
    };
    let Ok(lock) = serde_json::from_str::<InstanceLock>(&raw) else {
        return false;
    };
    let addr = SocketAddr::from(([127, 0, 0, 1], lock.port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(350)) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let payload = ForwardPayload {
        token: lock.token,
        args: args.to_vec(),
    };
    let Ok(mut line) = serde_json::to_string(&payload) else {
        return false;
    };
    line.push('\n');
    stream.write_all(line.as_bytes()).is_ok()
}

pub fn start_listener(config_dir: &Path, bus: ShellBus) -> Option<SingleInstanceGuard> {
    let listener = TcpListener::bind("127.0.0.1:0").ok()?;
    let port = listener.local_addr().ok()?.port();
    let token = random_token();
    let lock = InstanceLock {
        port,
        token: token.clone(),
        pid: std::process::id(),
    };
    let _ = std::fs::create_dir_all(config_dir);
    let lock_path = lock_file_path(config_dir);
    if let Ok(json) = serde_json::to_string(&lock) {
        let _ = std::fs::write(&lock_path, json);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o600));
        }
    }

    let _ = std::thread::Builder::new()
        .name("risuko-single-instance".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok() {
                    if let Ok(msg) = serde_json::from_str::<ForwardPayload>(&line) {
                        if msg.token == token {
                            dispatch_forwarded_args(&bus, &msg.args);
                        }
                    }
                }
            }
        });

    Some(SingleInstanceGuard { lock_path })
}

pub fn dispatch_forwarded_args(bus: &ShellBus, args: &[String]) {
    bus.send(ShellCommand::ShowMain);
    for arg in args.iter().skip(1) {
        let trimmed = arg.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') {
            continue;
        }
        if is_deep_link(trimmed) {
            bus.send(ShellCommand::OpenDeepLink(trimmed.to_string()));
        } else if Path::new(trimmed).exists() {
            bus.send(ShellCommand::OpenLocalFile(trimmed.to_string()));
        }
    }
}

pub fn is_deep_link(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.starts_with("risuko://")
        || lower.starts_with("magnet:")
        || lower.starts_with("thunder://")
        || lower.starts_with("ed2k://")
        || lower.starts_with("adc://")
        || lower.starts_with("adcs://")
        || lower.starts_with("dchub://")
        || lower.starts_with("nmdc://")
        || lower.starts_with("gnutella:")
        || lower.starts_with("gnet:")
        || lower.starts_with("g2:")
}
