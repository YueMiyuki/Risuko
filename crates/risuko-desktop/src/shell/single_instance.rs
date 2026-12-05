use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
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

const MAX_FORWARD_LINE_BYTES: u64 = 64 * 1024;

#[cfg(unix)]
fn fill_os_random(buf: &mut [u8]) -> bool {
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(buf))
        .is_ok()
}

#[cfg(not(unix))]
fn fill_os_random(buf: &mut [u8]) -> bool {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    for chunk in buf.chunks_mut(8) {
        let mut h = RandomState::new().build_hasher();
        h.write_u32(std::process::id());
        let v = h.finish().to_le_bytes();
        let n = chunk.len().min(v.len());
        chunk[..n].copy_from_slice(&v[..n]);
    }
    true
}

fn random_token() -> String {
    let mut bytes = [0u8; 32];
    if !fill_os_random(&mut bytes) {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};
        for chunk in bytes.chunks_mut(8) {
            let mut h = RandomState::new().build_hasher();
            h.write_u32(std::process::id());
            let v = h.finish().to_le_bytes();
            chunk.copy_from_slice(&v[..chunk.len()]);
        }
    }
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg(unix)]
fn set_owner_only_permissions(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())
}

#[cfg(not(unix))]
fn set_owner_only_permissions(_path: &Path) -> Result<(), String> {
    Ok(())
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
        let _ = risuko_engine::traits::write_file_atomically_with(
            &lock_path,
            json.as_bytes(),
            set_owner_only_permissions,
        );
    }

    let _ = std::thread::Builder::new()
        .name("risuko-single-instance".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                let mut reader = BufReader::new(stream.take(MAX_FORWARD_LINE_BYTES));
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

#[cfg(test)]
mod tests {
    use super::random_token;

    #[test]
    fn random_token_is_64_hex_chars_and_unique() {
        let a = random_token();
        let b = random_token();
        assert_eq!(a.len(), 64);
        assert_eq!(b.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }
}
