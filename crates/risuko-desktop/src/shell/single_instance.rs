use std::fs::{File, TryLockError};
use std::io::{BufRead as _, BufReader, Read, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{Command, Outside};

// Where the running instance listens, in the format of version 2.1.0
const ADDRESS_FILE: &str = "desktop-instance.json";
// Locked for as long as the process lives, so a crash frees it
const LOCK_FILE: &str = "desktop-instance.lock";
const MAX_LINE: u64 = 1024 * 1024;
const ACK: &str = "OK\n";
const RECEIVE_WITHIN: Duration = Duration::from_millis(500);
const ACK_WITHIN: Duration = Duration::from_secs(2);
// The owner of the lock may still be stopping its engine, which takes up to 15 s
const WAIT_FOR_OWNER: Duration = Duration::from_secs(20);

#[derive(Serialize, Deserialize)]
struct Address {
    port: u16,
    token: String,
    pid: u32,
}

#[derive(Serialize, Deserialize)]
struct Forwarded {
    token: String,
    args: Vec<String>,
}

pub struct SingleInstance {
    dir: PathBuf,
    lock: Option<File>,
    address: Option<Address>,
    is_open: Arc<AtomicBool>,
}

impl SingleInstance {
    // Stops taking links but keeps other instances from starting
    pub fn withdraw(&self) {
        self.is_open.store(false, Ordering::SeqCst);
        let path = self.dir.join(ADDRESS_FILE);
        let ours = self.address.as_ref().map(|address| &address.token);
        if read_address(&path).is_some_and(|found| Some(&found.token) == ours) {
            let _ = std::fs::remove_file(path);
        }
    }

    // Lets a successor start
    pub fn release(&mut self) {
        self.withdraw();
        self.lock = None;
    }

    pub fn reclaim(&mut self) {
        if self.lock.is_none() {
            self.lock = open_lock(&self.dir).filter(|file| file.try_lock().is_ok());
        }
        self.announce();
    }

    fn announce(&self) {
        let Some(address) = &self.address else {
            return;
        };
        if let Err(err) = write_address(&self.dir, address) {
            tracing::warn!("Other instances cannot find this one: {err}");
        }
        self.is_open.store(true, Ordering::SeqCst);
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        self.withdraw();
    }
}

fn open_lock(dir: &Path) -> Option<File> {
    let _ = std::fs::create_dir_all(dir);
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).write(true);
    options.open(dir.join(LOCK_FILE)).ok()
}

fn read_address(path: &Path) -> Option<Address> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

// Not synced to disk: after a crash the address is stale anyway
fn write_address(dir: &Path, address: &Address) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    // a temporary file is readable by its owner only
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(&serde_json::to_vec(address)?)?;
    file.persist(dir.join(ADDRESS_FILE))?;
    Ok(())
}

// None when another instance runs and has the arguments, or does not answer
pub fn claim(dir: &Path, args: &[String], outside: Outside) -> Option<SingleInstance> {
    let args = with_absolute_files(args);
    let deadline = Instant::now() + WAIT_FOR_OWNER;
    let lock = loop {
        if forward(dir, &args) {
            return None;
        }
        let Some(file) = open_lock(dir) else {
            break None;
        };
        match file.try_lock() {
            Ok(()) => break Some(file),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(TryLockError::WouldBlock) => {
                eprintln!("Risuko is already running and does not answer");
                return None;
            }
            // a filesystem without locks
            Err(TryLockError::Error(_)) => break None,
        }
    };
    let is_open = Arc::new(AtomicBool::new(false));
    let instance = SingleInstance {
        dir: dir.to_path_buf(),
        lock,
        address: listen(outside, is_open.clone()),
        is_open,
    };
    instance.announce();
    Some(instance)
}

fn listen(outside: Outside, is_open: Arc<AtomicBool>) -> Option<Address> {
    let listener = TcpListener::bind("127.0.0.1:0").ok()?;
    let address = Address {
        port: listener.local_addr().ok()?.port(),
        token: risuko_engine::config::generate_rpc_secret(),
        pid: std::process::id(),
    };
    let token = address.token.clone();
    std::thread::Builder::new()
        .name("risuko-single-instance".into())
        .spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    Ok(stream) if is_open.load(Ordering::SeqCst) => {
                        receive(stream, &token, &outside);
                    }
                    Ok(_) => {}
                    // such as no file descriptors left, which would otherwise spin
                    Err(_) => std::thread::sleep(Duration::from_millis(100)),
                }
            }
        })
        .ok()?;
    Some(address)
}

// Reads with one deadline for the whole line, however slowly it trickles in
struct Deadline<'a> {
    stream: &'a TcpStream,
    at: Instant,
}

impl Read for Deadline<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.at.saturating_duration_since(Instant::now());
        // a zero timeout is refused, which ends the read
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buf)
    }
}

fn read_line(stream: &TcpStream, within: Duration) -> Option<String> {
    let at = Instant::now() + within;
    let mut line = String::new();
    let limited = Deadline { stream, at }.take(MAX_LINE);
    BufReader::new(limited).read_line(&mut line).ok()?;
    Some(line)
}

fn same_token(a: &str, b: &str) -> bool {
    let differences = a
        .bytes()
        .zip(b.bytes())
        .fold(0, |all, (x, y)| all | (x ^ y));
    a.len() == b.len() && differences == 0
}

fn receive(mut stream: TcpStream, token: &str, outside: &Outside) {
    let Some(line) = read_line(&stream, RECEIVE_WITHIN) else {
        return;
    };
    let Ok(message) = serde_json::from_str::<Forwarded>(&line) else {
        return;
    };
    if !same_token(&message.token, token) {
        return;
    }
    outside.send(Command::ShowMain);
    for command in message.args.iter().skip(1).filter_map(|arg| of_arg(arg)) {
        outside.send(command);
    }
    let _ = stream.set_write_timeout(Some(RECEIVE_WITHIN));
    let _ = stream.write_all(ACK.as_bytes());
}

fn forward(dir: &Path, args: &[String]) -> bool {
    let send = || {
        let address = read_address(&dir.join(ADDRESS_FILE))?;
        let to = SocketAddr::from(([127, 0, 0, 1], address.port));
        let mut stream = TcpStream::connect_timeout(&to, Duration::from_millis(350)).ok()?;
        stream.set_write_timeout(Some(ACK_WITHIN)).ok()?;
        let message = Forwarded {
            token: address.token,
            args: args.to_vec(),
        };
        let mut line = serde_json::to_string(&message).ok()?;
        line.push('\n');
        stream.write_all(line.as_bytes()).ok()?;
        read_line(&stream, ACK_WITHIN)
    };
    send().is_some_and(|answer| answer == ACK)
}

// The running instance has its own working directory
fn with_absolute_files(args: &[String]) -> Vec<String> {
    let absolute = |arg: &String| {
        let is_file = !arg.starts_with('-') && Path::new(arg).is_file();
        let path = is_file.then(|| std::path::absolute(arg).ok()).flatten();
        path.map_or_else(|| arg.clone(), |path| path.to_string_lossy().into_owned())
    };
    args.iter().map(absolute).collect()
}

pub fn dispatch_initial_args(outside: &Outside, args: &[String]) {
    let commands: Vec<_> = args.iter().skip(1).filter_map(|arg| of_arg(arg)).collect();
    if !commands.is_empty() {
        outside.send(Command::ShowMain);
        commands
            .into_iter()
            .for_each(|command| outside.send(command));
    }
}

pub fn is_supported_task_file(path: &Path) -> bool {
    let extension = path.extension().and_then(|e| e.to_str());
    extension.is_some_and(|extension| {
        ["torrent", "meta4", "metalink", "nzb"]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    })
}

fn path_of_file_url(text: &str) -> Option<Option<PathBuf>> {
    let url = risuko_http::Url::parse(text).ok()?;
    (url.scheme() == "file").then(|| url.to_file_path().ok())
}

fn open_file(path: &Path) -> Option<Command> {
    is_supported_task_file(path).then(|| Command::OpenFile(path.to_string_lossy().into_owned()))
}

// What the system asks to open while the app runs
pub fn of_url(url: &str) -> Option<Command> {
    let url = url.trim();
    match path_of_file_url(url) {
        Some(path) => open_file(&path?),
        None => (!url.is_empty()).then(|| Command::OpenLink(url.to_string())),
    }
}

// A command line may hold anything, so only links and files that exist count
fn of_arg(arg: &str) -> Option<Command> {
    let arg = arg.trim();
    if arg.is_empty() || arg.starts_with('-') {
        return None;
    }
    let path = match path_of_file_url(arg) {
        Some(path) => path?,
        None if is_deep_link(arg) => return Some(Command::OpenLink(arg.to_string())),
        None => PathBuf::from(arg),
    };
    path.is_file().then(|| open_file(&path)).flatten()
}

fn is_deep_link(text: &str) -> bool {
    const SCHEMES: [&str; 11] = [
        "magnet:",
        "thunder://",
        "ed2k://",
        "slsk://",
        "adc://",
        "adcs://",
        "dchub://",
        "nmdc://",
        "gnutella:",
        "gnet:",
        "g2:",
    ];
    let lower = text.to_ascii_lowercase();
    let app = ["risuko://", "mo://", "mo:"];
    if let Some(rest) = app.iter().find_map(|scheme| lower.strip_prefix(scheme)) {
        let action = rest.trim_start_matches('/');
        return ["new-task", "auth", "share"]
            .iter()
            .any(|known| action.starts_with(known));
    }
    SCHEMES.iter().any(|scheme| lower.starts_with(scheme))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAGNET: &str = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567";

    fn args(last: &str) -> Vec<String> {
        vec!["risuko".to_string(), last.to_string()]
    }

    #[test]
    fn only_one_instance_runs_and_it_gets_the_links_of_the_others() {
        let dir = tempfile::tempdir().expect("folder");
        let (outside, commands) = Outside::new();
        let mut first = claim(dir.path(), &args(MAGNET), outside.clone()).expect("first");
        assert!(claim(dir.path(), &args(MAGNET), outside).is_none());
        assert_eq!(commands.try_recv(), Ok(Command::ShowMain));
        assert_eq!(commands.try_recv(), Ok(Command::OpenLink(MAGNET.into())));

        let address = dir.path().join(ADDRESS_FILE);
        let mut forged = read_address(&address).expect("address");
        forged.token = "0".repeat(64);
        write_address(dir.path(), &forged).expect("write");
        assert!(!forward(dir.path(), &args(MAGNET)));
        first.withdraw();
        assert!(address.exists(), "another instance's address stays");

        first.release();
        let (next_outside, _) = Outside::new();
        assert!(claim(dir.path(), &args(MAGNET), next_outside).is_some());
    }

    #[test]
    fn a_stale_address_and_lock_file_do_not_stop_a_start() {
        let dir = tempfile::tempdir().expect("folder");
        let stale = Address {
            port: 9,
            token: "t".into(),
            pid: 1,
        };
        write_address(dir.path(), &stale).expect("write");
        std::fs::write(dir.path().join(LOCK_FILE), b"").expect("write");
        assert!(claim(dir.path(), &[], Outside::new().0).is_some());
    }

    #[test]
    fn arguments_become_links_and_existing_task_files() {
        let dir = tempfile::tempdir().expect("folder");
        let torrent = dir.path().join("sample.torrent");
        std::fs::write(&torrent, b"d8:announce0:e").expect("write");
        let url = risuko_http::Url::from_file_path(&torrent).expect("url");
        let open = Command::OpenFile(torrent.to_string_lossy().into_owned());
        assert_eq!(of_arg(url.as_str()), Some(open.clone()));
        assert_eq!(of_url(url.as_str()), Some(open));
        assert_eq!(of_arg("--opened-at-login=1"), None);
        assert_eq!(of_arg("missing.torrent"), None);
        assert_eq!(of_arg("risuko://reset"), None);
    }

    #[test]
    fn a_relative_file_is_sent_with_its_full_path() {
        let sent = with_absolute_files(&args("Cargo.toml"));
        assert!(Path::new(&sent[1]).is_absolute());
        assert_eq!(with_absolute_files(&args(MAGNET)), args(MAGNET));
    }
}
