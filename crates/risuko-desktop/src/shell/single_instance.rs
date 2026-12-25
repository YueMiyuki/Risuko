use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{ShellBus, ShellCommand};

const INSTANCE_FILE: &str = "desktop-instance.json";
const STARTUP_LOCK_FILE: &str = "desktop-instance.starting";
const MAX_FORWARD_LINE_BYTES: u64 = 64 * 1024;
const MAX_ACK_BYTES: u64 = 32;
const MAX_CONCURRENT_CONNECTIONS: usize = 8;
const CONNECTION_TIMEOUT: Duration = Duration::from_millis(500);
const STARTUP_LOCK_STALE: Duration = Duration::from_secs(10);
const ACK_LINE: &str = "OK\n";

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
    port: u16,
    token: String,
    pid: u32,
}

impl SingleInstanceGuard {
    pub fn restore(&self) {
        if let Some(parent) = self.lock_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let lock = InstanceLock {
            port: self.port,
            token: self.token.clone(),
            pid: self.pid,
        };
        if let Ok(json) = serde_json::to_string(&lock) {
            let _ = risuko_engine::traits::write_file_atomically_with(
                &self.lock_path,
                json.as_bytes(),
                set_owner_only_permissions,
            );
        }
    }

    pub fn cleanup(&self) {
        let Ok(raw) = std::fs::read_to_string(&self.lock_path) else {
            return;
        };
        let Ok(lock) = serde_json::from_str::<InstanceLock>(&raw) else {
            return;
        };
        if lock.pid == self.pid && constant_time_eq(lock.token.as_bytes(), self.token.as_bytes()) {
            let _ = std::fs::remove_file(&self.lock_path);
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
}

struct ActiveConnGuard(Arc<AtomicUsize>);

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn lock_file_path(config_dir: &Path) -> PathBuf {
    config_dir.join(INSTANCE_FILE)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn random_token() -> String {
    risuko_engine::config::generate_rpc_secret()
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

fn startup_lock_path(config_dir: &Path) -> PathBuf {
    config_dir.join(STARTUP_LOCK_FILE)
}

struct StartupRaceGuard(PathBuf);

impl Drop for StartupRaceGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn try_claim_startup_lock(config_dir: &Path) -> Option<StartupRaceGuard> {
    let _ = std::fs::create_dir_all(config_dir);
    let path = startup_lock_path(config_dir);
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age > STARTUP_LOCK_STALE)
        {
            let _ = std::fs::remove_file(&path);
        }
    }
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .ok()
        .map(|_| StartupRaceGuard(path))
}

pub fn try_forward_to_existing(config_dir: &Path, args: &[String]) -> bool {
    if try_forward_once(config_dir, args) {
        return true;
    }
    if startup_lock_path(config_dir).exists() {
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(100));
            if try_forward_once(config_dir, args) {
                return true;
            }
            if !startup_lock_path(config_dir).exists() {
                break;
            }
        }
    }
    false
}

fn try_forward_once(config_dir: &Path, args: &[String]) -> bool {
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
    let _ = stream.set_write_timeout(Some(CONNECTION_TIMEOUT));
    let _ = stream.set_read_timeout(Some(CONNECTION_TIMEOUT));
    let payload = ForwardPayload {
        token: lock.token,
        args: args.to_vec(),
    };
    let Ok(mut line) = serde_json::to_string(&payload) else {
        return false;
    };
    line.push('\n');
    if stream.write_all(line.as_bytes()).is_err() || stream.flush().is_err() {
        return false;
    }
    let mut ack = String::new();
    let mut reader = BufReader::new(stream.take(MAX_ACK_BYTES));
    if reader.read_line(&mut ack).is_err() {
        return false;
    }
    ack == ACK_LINE
}

fn handle_incoming_connection(mut stream: TcpStream, token: &str, bus: &ShellBus) {
    let deadline = Instant::now() + CONNECTION_TIMEOUT;
    let _ = stream.set_read_timeout(Some(CONNECTION_TIMEOUT));
    let _ = stream.set_write_timeout(Some(CONNECTION_TIMEOUT));

    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return;
        };
        if remaining.is_zero() {
            return;
        }
        let _ = stream.set_read_timeout(Some(remaining));
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let left = (MAX_FORWARD_LINE_BYTES as usize).saturating_sub(buf.len());
                let take = n.min(left);
                buf.extend_from_slice(&chunk[..take]);
                if buf.contains(&b'\n') || buf.len() >= MAX_FORWARD_LINE_BYTES as usize {
                    break;
                }
            }
            Err(_) => return,
        }
    }

    let line = match std::str::from_utf8(&buf) {
        Ok(s) => s.lines().next().unwrap_or(""),
        Err(_) => return,
    };
    let Ok(msg) = serde_json::from_str::<ForwardPayload>(line) else {
        return;
    };
    if !constant_time_eq(msg.token.as_bytes(), token.as_bytes()) {
        return;
    }
    dispatch_forwarded_args(bus, &msg.args);
    if stream.write_all(ACK_LINE.as_bytes()).is_ok() {
        let _ = stream.flush();
    }
}

fn try_acquire_conn_slot(active: &AtomicUsize) -> bool {
    let mut cur = active.load(Ordering::Acquire);
    while cur < MAX_CONCURRENT_CONNECTIONS {
        match active.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return true,
            Err(next) => cur = next,
        }
    }
    false
}

pub fn start_listener(config_dir: &Path, bus: ShellBus) -> Option<SingleInstanceGuard> {
    let _startup_guard = try_claim_startup_lock(config_dir);
    let listener = TcpListener::bind("127.0.0.1:0").ok()?;
    let port = listener.local_addr().ok()?.port();
    let token = random_token();
    let pid = std::process::id();
    let guard = SingleInstanceGuard {
        lock_path: lock_file_path(config_dir),
        port,
        token: token.clone(),
        pid,
    };
    guard.restore();

    let listener_token = Arc::new(token);
    let active_conns = Arc::new(AtomicUsize::new(0));
    let _ = std::thread::Builder::new()
        .name("risuko-single-instance".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                if !try_acquire_conn_slot(&active_conns) {
                    continue;
                }
                let conn_guard = ActiveConnGuard(active_conns.clone());
                let tok = listener_token.clone();
                let bus_clone = bus.clone();
                let _ = std::thread::Builder::new()
                    .name("risuko-single-instance-conn".into())
                    .spawn(move || {
                        let _guard = conn_guard;
                        handle_incoming_connection(stream, &tok, &bus_clone);
                    });
            }
        });

    Some(guard)
}

pub fn is_supported_task_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("torrent")
                || ext.eq_ignore_ascii_case("meta4")
                || ext.eq_ignore_ascii_case("metalink")
                || ext.eq_ignore_ascii_case("nzb")
        })
}

fn collect_arg_commands(args: &[String]) -> Vec<ShellCommand> {
    let mut cmds = Vec::new();
    for arg in args.iter().skip(1) {
        let trimmed = arg.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') {
            continue;
        }
        if let Some(local_path) = risuko_http::Url::parse(trimmed)
            .ok()
            .filter(|u| u.scheme() == "file")
            .and_then(|u| u.to_file_path().ok())
        {
            if local_path.is_file() && is_supported_task_file(&local_path) {
                cmds.push(ShellCommand::OpenLocalFile(
                    local_path.to_string_lossy().into_owned(),
                ));
            }
            continue;
        }
        if is_deep_link(trimmed) {
            cmds.push(ShellCommand::OpenDeepLink(trimmed.to_string()));
        } else {
            let candidate = Path::new(trimmed);
            if candidate.is_file() && is_supported_task_file(candidate) {
                cmds.push(ShellCommand::OpenLocalFile(trimmed.to_string()));
            }
        }
    }
    cmds
}

pub fn dispatch_forwarded_args(bus: &ShellBus, args: &[String]) {
    bus.send(ShellCommand::ShowMain);
    for cmd in collect_arg_commands(args) {
        bus.send(cmd);
    }
}

pub fn dispatch_initial_args(bus: &ShellBus, args: &[String]) {
    let cmds = collect_arg_commands(args);
    if cmds.is_empty() {
        return;
    }
    bus.send(ShellCommand::ShowMain);
    for cmd in cmds {
        bus.send(cmd);
    }
}

pub fn is_deep_link(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("risuko://")
        .or_else(|| lower.strip_prefix("mo://"))
        .or_else(|| lower.strip_prefix("mo:"))
    {
        let head = rest.trim_start_matches('/');
        return head.starts_with("new-task")
            || head.starts_with("auth")
            || head.starts_with("share");
    }
    lower.starts_with("magnet:")
        || lower.starts_with("thunder://")
        || lower.starts_with("ed2k://")
        || lower.starts_with("slsk://")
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
    use super::*;

    #[test]
    fn random_token_is_64_hex_chars_and_unique() {
        let a = random_token();
        let b = random_token();
        assert_eq!(a.len(), 64);
        assert_eq!(b.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn forward_verifies_ack_and_rejects_mismatched_token() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bus = ShellBus::new();
        let guard = start_listener(dir.path(), bus.clone()).expect("start listener");

        let args = vec![
            "risuko".to_string(),
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".to_string(),
        ];
        assert!(try_forward_to_existing(dir.path(), &args));

        let mut received = Vec::new();
        while let Ok(cmd) = bus.rx.try_recv() {
            received.push(cmd);
        }
        assert!(received
            .iter()
            .any(|c| matches!(c, ShellCommand::OpenDeepLink(_))));

        let lock_path = lock_file_path(dir.path());
        let mut lock: InstanceLock =
            serde_json::from_str(&std::fs::read_to_string(&lock_path).unwrap()).unwrap();
        lock.token = "0".repeat(64);
        std::fs::write(&lock_path, serde_json::to_string(&lock).unwrap()).unwrap();
        assert!(!try_forward_to_existing(dir.path(), &args));

        guard.cleanup();
        assert!(
            lock_path.exists(),
            "cleanup must not delete another instance's lock file"
        );
    }

    #[test]
    fn dispatch_initial_args_ignores_flags_and_parses_file_uris() {
        let bus = ShellBus::new();
        dispatch_initial_args(
            &bus,
            &["risuko".to_string(), "--opened-at-login=1".to_string()],
        );
        assert!(bus.rx.try_recv().is_err());

        let dir = tempfile::tempdir().expect("tempdir");
        let torrent = dir.path().join("sample.torrent");
        std::fs::write(&torrent, b"d8:announce0:e").unwrap();
        let file_uri = risuko_http::Url::from_file_path(&torrent)
            .unwrap()
            .to_string();
        dispatch_initial_args(&bus, &["risuko".to_string(), file_uri]);
        assert!(matches!(bus.rx.try_recv(), Ok(ShellCommand::ShowMain)));
        assert!(matches!(
            bus.rx.try_recv(),
            Ok(ShellCommand::OpenLocalFile(p)) if Path::new(&p) == torrent
        ));
    }
}
