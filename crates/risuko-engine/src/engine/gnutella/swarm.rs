use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::task::JoinSet;
use tokio::time::{timeout, Instant};
use tokio_util::sync::CancellationToken;

use super::peer::{
    expected_sha1, expected_tree_root, finalize_part, hash_file, parse_content_range, part_path_for,
};
use super::types::{GnutellaError, SourceAddr};
use crate::engine::blockcheck::{self, BlockChecks, PartFile};

const SEGMENT_BYTES: u64 = 4 * 1024 * 1024;
const FIRST_CLAIM: u64 = 512 * 1024;
const MIN_CLAIM: u64 = 256 * 1024;
const CLAIM_SECONDS: u64 = 15;
const MAX_WORKERS: usize = 4;
const MAX_SOURCES: usize = 32;
const MAX_SEEN_SOURCES: usize = 128;
const MAX_FAILURES: u32 = 3;
const MAX_BUSY_REPLIES: u32 = 20;
const MAX_HEAD: usize = 32 * 1024;
const MAX_RETRY_AFTER: u64 = 120;
const DEFAULT_RETRY_AFTER: u64 = 30;
const MAX_TREE_URI: usize = 512;
const CORRUPT: &str = "a source sent data that does not match the file's hash";

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct RangeSet(Vec<(u64, u64)>);

impl RangeSet {
    pub(crate) fn insert(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let mut merged = (start, end);
        let mut placed = false;
        let mut out = Vec::with_capacity(self.0.len() + 1);
        for &(a, b) in &self.0 {
            if b < merged.0 {
                out.push((a, b));
            } else if a > merged.1 {
                if !placed {
                    out.push(merged);
                    placed = true;
                }
                out.push((a, b));
            } else {
                merged = (merged.0.min(a), merged.1.max(b));
            }
        }
        if !placed {
            out.push(merged);
        }
        self.0 = out;
    }

    pub(crate) fn remove(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let mut out = Vec::with_capacity(self.0.len() + 1);
        for &(a, b) in &self.0 {
            if b <= start || a >= end {
                out.push((a, b));
                continue;
            }
            if a < start {
                out.push((a, start));
            }
            if b > end {
                out.push((end, b));
            }
        }
        self.0 = out;
    }

    pub(crate) fn overlaps(&self, start: u64, end: u64) -> bool {
        self.0.iter().any(|&(a, b)| a < end && start < b)
    }

    pub(crate) fn covers(&self, start: u64, end: u64) -> bool {
        start >= end || self.0.iter().any(|&(a, b)| a <= start && end <= b)
    }

    pub(crate) fn total(&self) -> u64 {
        self.0.iter().map(|(a, b)| b - a).sum()
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn gaps(&self, size: u64) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        let mut pos = 0;
        for &(a, b) in &self.0 {
            if pos >= size {
                break;
            }
            if a > pos {
                out.push((pos, a.min(size)));
            }
            pos = pos.max(b);
        }
        if pos < size {
            out.push((pos, size));
        }
        out
    }
}

pub(crate) struct Plan {
    size: u64,
    done: RangeSet,
    busy: Vec<(u64, u64)>,
    grain: u64,
}

impl Plan {
    pub(crate) fn new(size: u64, done: RangeSet) -> Self {
        Self {
            size,
            done,
            busy: Vec::new(),
            grain: 1,
        }
    }

    pub(crate) fn set_grain(&mut self, block: u64) {
        self.grain = block.max(1);
    }

    pub(crate) fn done(&self) -> &RangeSet {
        &self.done
    }

    pub(crate) fn find(
        &self,
        max: u64,
        available: Option<&RangeSet>,
        at: Option<u64>,
    ) -> Option<(u64, u64)> {
        let mut taken = self.done.clone();
        for &(a, b) in &self.busy {
            taken.insert(a, b);
        }
        // ending on a hash block leaves one sender to blame for it
        let cut = |from: u64, limit: u64| {
            let end = limit.min(from + max);
            let aligned = end - end % self.grain;
            if end < limit && aligned > from {
                aligned
            } else {
                end
            }
        };
        for (gap_start, gap_end) in taken.gaps(self.size) {
            let start = match at {
                Some(pos) if pos >= gap_start && pos < gap_end => pos,
                Some(_) => continue,
                None => gap_start,
            };
            let Some(ranges) = available else {
                return Some((start, cut(start, gap_end)));
            };
            for &(a, b) in &ranges.0 {
                let from = start.max(a);
                let to = gap_end.min(b);
                if from >= to {
                    continue;
                }
                if at.is_some() && from != start {
                    break;
                }
                return Some((from, cut(from, to)));
            }
        }
        None
    }

    pub(crate) fn claim(
        &mut self,
        max: u64,
        available: Option<&RangeSet>,
        at: Option<u64>,
    ) -> Option<(u64, u64)> {
        let found = self.find(max, available, at)?;
        self.busy.push(found);
        Some(found)
    }

    pub(crate) fn claim_paced(
        &mut self,
        rate: Option<u64>,
        max: u64,
        available: Option<&RangeSet>,
        at: Option<u64>,
    ) -> Option<(u64, u64)> {
        let want = rate.map_or(FIRST_CLAIM, |rate| {
            rate.saturating_mul(CLAIM_SECONDS).max(MIN_CLAIM)
        });
        let want = (want - want % self.grain).max(self.grain);
        self.claim(want.min(max), available, at)
    }

    pub(crate) fn settle(&mut self, claim: (u64, u64), received: u64) {
        if let Some(index) = self.busy.iter().position(|held| *held == claim) {
            self.busy.swap_remove(index);
        }
        self.done
            .insert(claim.0, claim.0 + received.min(claim.1 - claim.0));
    }

    pub(crate) fn unsettle(&mut self, start: u64, end: u64) {
        self.done.remove(start, end);
    }

    pub(crate) fn complete(&self) -> bool {
        self.done.total() >= self.size
    }

    fn restart_alone(&mut self, claim: (u64, u64), max: u64) -> Option<(u64, u64)> {
        if self.busy.len() != 1 || self.busy[0] != claim {
            return None;
        }
        self.done = RangeSet::default();
        let fresh = (0, self.size.min(max));
        self.busy[0] = fresh;
        Some(fresh)
    }
}

pub(crate) fn rate_since(bytes: u64, since: Instant) -> u64 {
    (bytes as f64 / since.elapsed().as_secs_f64()) as u64
}

#[derive(Clone, Copy)]
pub(crate) struct Tuning {
    pub segment: u64,
    pub retry_base: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            segment: SEGMENT_BYTES,
            retry_base: Duration::from_secs(2),
        }
    }
}

pub(crate) struct SwarmFetch<'a> {
    pub sources: Vec<SourceAddr>,
    pub urn: &'a str,
    pub file_size: u64,
    pub out_path: &'a Path,
    pub auto_rename: bool,
    pub tuning: Tuning,
}

struct Shared {
    plan: Mutex<Plan>,
    checks: BlockChecks,
    tree_root: Option<[u8; 24]>,
    completed: Arc<AtomicU64>,
    cancel: CancellationToken,
    proxy: risuko_http::ProxyConnector,
    part_path: PathBuf,
    urn: String,
    size: u64,
    segment: u64,
}

impl Shared {
    fn plan(&self) -> MutexGuard<'_, Plan> {
        self.plan
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn part_file(&self) -> PartFile<'_> {
        PartFile {
            plan: &self.plan,
            part_path: &self.part_path,
            size: self.size,
            completed: &self.completed,
        }
    }
}

struct Source {
    addr: SourceAddr,
    local: bool,
    failures: u32,
    busy_replies: u32,
    retry_at: Option<Instant>,
    dead: bool,
    active: bool,
    whole_only: bool,
    tree_asked: bool,
    available: Option<RangeSet>,
    rate: Option<u64>,
}

impl Source {
    fn new(addr: SourceAddr) -> Self {
        Self {
            local: is_local_host(&addr.host),
            addr,
            failures: 0,
            busy_replies: 0,
            retry_at: None,
            dead: false,
            active: false,
            whole_only: false,
            tree_asked: false,
            available: None,
            rate: None,
        }
    }

    fn ready(&self, now: Instant) -> bool {
        !self.dead && !self.active && self.retry_at.is_none_or(|at| at <= now)
    }
}

enum Exit {
    Idle,
    Busy(Option<u64>),
    Corrupt,
    Failed(String),
    Gone(String),
    Fatal(String),
    Cancelled,
}

struct Report {
    index: usize,
    exit: Exit,
    served: bool,
    found: Vec<SourceAddr>,
    available: Option<RangeSet>,
    whole_only: bool,
    tree_asked: bool,
    rate: Option<u64>,
}

struct View {
    sender: u32,
    served: bool,
    found: Vec<SourceAddr>,
    available: Option<RangeSet>,
    whole_only: bool,
    tree_asked: bool,
    tree_uri: Option<String>,
    rate: Option<u64>,
}

struct Held {
    claim: (u64, u64),
    received: u64,
}

struct Conn {
    reader: Box<dyn AsyncBufRead + Send + Unpin>,
    writer: Box<dyn AsyncWrite + Send + Unpin>,
}

struct Head {
    status_line: String,
    code: u16,
    persistent: bool,
    content_length: Option<u64>,
    content_range: Option<(u64, u64, Option<u64>)>,
    chunked: bool,
    retry_after: Option<u64>,
    alternates: Vec<SourceAddr>,
    available: Option<RangeSet>,
    tree_uri: Option<String>,
}

pub(crate) fn map_path_for(part_path: &Path) -> PathBuf {
    let mut name = part_path.as_os_str().to_owned();
    name.push(".map");
    PathBuf::from(name)
}

fn is_local_host(host: &str) -> bool {
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_broadcast()
                || ip.is_multicast()
                || (ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64)
        }
        Ok(IpAddr::V6(ip)) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.segments()[0] & 0xfe00 == 0xfc00
                || ip.segments()[0] & 0xffc0 == 0xfe80
        }
        Err(_) => false,
    }
}

fn split_ip_port(item: &str) -> Option<(String, u16)> {
    let (host, port) = if let Some(inner) = item.strip_prefix('[') {
        let (host, tail) = inner.split_once(']')?;
        let port = match tail {
            "" => super::types::DEFAULT_PORT,
            tail => tail.strip_prefix(':')?.parse().ok()?,
        };
        (host, port)
    } else {
        match item.rsplit_once(':') {
            Some((host, port)) if !host.contains(':') => (host, port.parse().ok()?),
            _ => (item, super::types::DEFAULT_PORT),
        }
    };
    host.parse::<IpAddr>().ok()?;
    (port != 0).then(|| (host.to_string(), port))
}

fn parse_compact_alternates(value: &str, urn: &str) -> Vec<SourceAddr> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty() && !item.contains('='))
        .filter_map(split_ip_port)
        .map(|(host, port)| SourceAddr::n2r(host, port, urn))
        .collect()
}

fn parse_url_alternates(value: &str, urn: &str) -> Vec<SourceAddr> {
    let wanted = urn.to_ascii_lowercase();
    value
        .split(',')
        .filter_map(|item| item.split_whitespace().next())
        .filter_map(|url| {
            let rest = url
                .strip_prefix("http://")
                .or_else(|| url.strip_prefix("HTTP://"))?;
            let (authority, target) = match rest.find('/') {
                Some(index) => rest.split_at(index),
                None => return None,
            };
            if !target.to_ascii_lowercase().contains(&wanted) {
                return None;
            }
            let (host, port) = split_ip_port(authority)?;
            Some(SourceAddr {
                host,
                port,
                target: target.to_string(),
            })
        })
        .collect()
}

fn parse_available_ranges(value: &str) -> Option<RangeSet> {
    let rest = value.trim();
    let rest = rest
        .strip_prefix("bytes")
        .or_else(|| rest.strip_prefix("Bytes"))?
        .trim_start()
        .trim_start_matches('=')
        .trim();
    let mut set = RangeSet::default();
    for item in rest
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        let (first, last) = item.split_once('-')?;
        let first: u64 = first.trim().parse().ok()?;
        let last: u64 = last.trim().parse().ok()?;
        if last < first {
            return None;
        }
        set.insert(first, last.checked_add(1)?);
    }
    Some(set)
}

fn tree_uri(value: &str) -> Option<String> {
    let value = value.trim();
    let usable = value.starts_with('/')
        && value.len() <= MAX_TREE_URI
        && value.bytes().all(|byte| byte.is_ascii_graphic());
    usable.then(|| value.to_string())
}

fn parse_head(text: &str, urn: &str) -> Result<Head, String> {
    let mut lines = text.lines();
    let status_line = lines.next().unwrap_or("").trim().to_string();
    let mut tokens = status_line.split_whitespace();
    let version = tokens.next().unwrap_or("");
    let code = tokens
        .next()
        .and_then(|token| token.parse().ok())
        .ok_or_else(|| format!("HTTP: {status_line}"))?;
    let mut head = Head {
        persistent: version.eq_ignore_ascii_case("HTTP/1.1"),
        status_line,
        code,
        content_length: None,
        content_range: None,
        chunked: false,
        retry_after: None,
        alternates: Vec::new(),
        available: None,
        tree_uri: None,
    };
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => head.content_length = value.parse().ok(),
            "content-range" => head.content_range = parse_content_range(value),
            "transfer-encoding" => {
                head.chunked = value.to_ascii_lowercase().contains("chunked");
            }
            "connection" => {
                let value = value.to_ascii_lowercase();
                if value.contains("close") {
                    head.persistent = false;
                } else if value.contains("keep-alive") {
                    head.persistent = true;
                }
            }
            "retry-after" => head.retry_after = value.parse().ok(),
            "x-alt" => head.alternates.extend(parse_compact_alternates(value, urn)),
            "x-gnutella-alternate-location" | "alternate-location" | "alt-location" => {
                head.alternates.extend(parse_url_alternates(value, urn));
            }
            "x-available-ranges" => head.available = parse_available_ranges(value),
            "x-thex-uri" => {
                head.tree_uri = tree_uri(value.split(';').next().unwrap_or_default());
            }
            "x-tigertree-path" if head.tree_uri.is_none() => head.tree_uri = tree_uri(value),
            _ => {}
        }
    }
    Ok(head)
}

async fn connect(shared: &Shared, addr: &SourceAddr) -> Result<Conn, Exit> {
    let stream = tokio::select! {
        _ = shared.cancel.cancelled() => return Err(Exit::Cancelled),
        connected = timeout(
            Duration::from_secs(15),
            shared.proxy.connect_tcp(&addr.host, addr.port),
        ) => connected
            .map_err(|_| Exit::Failed("peer connect timeout".into()))?
            .map_err(|error| Exit::Failed(format!("peer connect: {error}")))?,
    };
    let (reader, writer) = tokio::io::split(stream);
    Ok(Conn {
        reader: Box::new(BufReader::with_capacity(64 * 1024, reader)),
        writer: Box::new(writer),
    })
}

async fn read_head(conn: &mut Conn, cancel: &CancellationToken) -> Result<String, Exit> {
    let mut buf = Vec::new();
    let read = async {
        loop {
            let start = buf.len();
            let room = (MAX_HEAD + 1).saturating_sub(start) as u64;
            let n = (&mut conn.reader)
                .take(room)
                .read_until(b'\n', &mut buf)
                .await
                .map_err(|error| error.to_string())?;
            if buf.len() > MAX_HEAD {
                return Err("header too large".to_string());
            }
            if n == 0 {
                return Err("eof in headers".to_string());
            }
            if start > 0 && matches!(&buf[start..], b"\n" | b"\r\n") {
                return Ok(());
            }
        }
    };
    tokio::select! {
        _ = cancel.cancelled() => return Err(Exit::Cancelled),
        done = timeout(Duration::from_secs(30), read) => done
            .map_err(|_| Exit::Failed("header read timeout".into()))?
            .map_err(Exit::Failed)?,
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn request(addr: &SourceAddr, target: &str, extra: &str) -> String {
    let host = if addr.host.contains(':') {
        format!("[{}]", addr.host)
    } else {
        addr.host.clone()
    };
    format!(
        "GET {target} HTTP/1.1\r\nHost: {host}:{}\r\nUser-Agent: {}\r\n{extra}Accept: */*\r\nConnection: Keep-Alive\r\n\r\n",
        addr.port,
        crate::engine::USER_AGENT,
    )
}

async fn exchange(
    shared: &Shared,
    addr: &SourceAddr,
    conn: &mut Option<Conn>,
    claim: (u64, u64),
) -> Result<Head, Exit> {
    let extra = format!(
        "X-Gnutella-Content-URN: {}\r\nRange: bytes={}-{}\r\n",
        shared.urn,
        claim.0,
        claim.1 - 1,
    );
    round_trip(shared, addr, conn, &request(addr, &addr.target, &extra)).await
}

async fn round_trip(
    shared: &Shared,
    addr: &SourceAddr,
    conn: &mut Option<Conn>,
    request: &str,
) -> Result<Head, Exit> {
    let mut reused = conn.is_some();
    loop {
        if conn.is_none() {
            *conn = Some(connect(shared, addr).await?);
        }
        let link = conn.as_mut().expect("connected above");
        let sent = link.writer.write_all(request.as_bytes()).await;
        let text = match sent {
            Ok(()) => read_head(link, &shared.cancel).await,
            Err(error) => Err(Exit::Failed(error.to_string())),
        };
        match text {
            Ok(text) => return parse_head(&text, &shared.urn).map_err(Exit::Failed),
            // a kept-alive connection the peer closed in the meantime is retried once
            Err(Exit::Failed(_)) if reused => {
                reused = false;
                *conn = None;
            }
            Err(exit) => return Err(exit),
        }
    }
}

async fn copy(
    shared: &Shared,
    conn: &mut Conn,
    file: &mut tokio::io::BufWriter<tokio::fs::File>,
    len: u64,
    held: &mut Held,
) -> Result<(), Exit> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut remaining = len;
    while remaining > 0 {
        let take = buf.len().min(remaining as usize);
        let n = tokio::select! {
            _ = shared.cancel.cancelled() => return Err(Exit::Cancelled),
            read = timeout(Duration::from_secs(30), conn.reader.read(&mut buf[..take])) => match read {
                Ok(Ok(n)) => n,
                Ok(Err(error)) => return Err(Exit::Failed(error.to_string())),
                Err(_) => return Err(Exit::Failed("read timeout".into())),
            },
        };
        if n == 0 {
            return Err(Exit::Failed("unexpected EOF while reading file".into()));
        }
        file.write_all(&buf[..n])
            .await
            .map_err(|error| Exit::Fatal(error.to_string()))?;
        remaining -= n as u64;
        held.received += n as u64;
        shared.completed.fetch_add(n as u64, Ordering::Relaxed);
    }
    Ok(())
}

async fn read_tree(
    shared: &Shared,
    addr: &SourceAddr,
    conn: &mut Option<Conn>,
    uri: &str,
) -> Result<Option<Vec<u8>>, Exit> {
    let head = round_trip(shared, addr, conn, &request(addr, uri, "")).await?;
    let len = match head.content_length {
        Some(len)
            if head.code == 200
                && !head.chunked
                && (1..=blockcheck::MAX_TREE_BYTES).contains(&len) =>
        {
            len as usize
        }
        _ => return Ok(None),
    };
    let link = conn.as_mut().expect("round_trip leaves a connection");
    let mut body = vec![0u8; len];
    let mut filled = 0;
    while filled < len {
        filled += tokio::select! {
            _ = shared.cancel.cancelled() => return Err(Exit::Cancelled),
            read = timeout(Duration::from_secs(30), link.reader.read(&mut body[filled..])) => match read {
                Ok(Ok(n)) if n > 0 => n,
                _ => return Ok(None),
            },
        };
    }
    if !head.persistent {
        *conn = None;
    }
    Ok(Some(body))
}

async fn learn_tree(
    shared: &Shared,
    addr: &SourceAddr,
    conn: &mut Option<Conn>,
    view: &mut View,
) -> Result<(), Exit> {
    let Some(root) = shared.tree_root else {
        return Ok(());
    };
    if view.tree_asked || shared.checks.known() {
        return Ok(());
    }
    let Some(uri) = view.tree_uri.take() else {
        return Ok(());
    };
    view.tree_asked = true;
    let body = match read_tree(shared, addr, conn, &uri).await {
        Ok(Some(body)) => body,
        Err(Exit::Cancelled) => return Err(Exit::Cancelled),
        // an unread or half-read reply leaves the connection unusable
        Ok(None) | Err(_) => {
            *conn = None;
            return Ok(());
        }
    };
    let Some(leaves) = blockcheck::leaves_from_reply(&body, shared.size, &root) else {
        return Ok(());
    };
    let target = shared.part_file();
    if shared.checks.offer(leaves, &target).is_some() {
        shared
            .checks
            .verify(&target, &shared.cancel)
            .await
            .map_err(|error| {
                if shared.cancel.is_cancelled() {
                    Exit::Cancelled
                } else {
                    Exit::Fatal(error)
                }
            })?;
    }
    Ok(())
}

async fn settle(
    shared: &Shared,
    file: &mut tokio::io::BufWriter<tokio::fs::File>,
    held: &Held,
    sender: u32,
) -> Result<(), Exit> {
    let flushed = file.flush().await;
    let received = if flushed.is_ok() { held.received } else { 0 };
    if flushed.is_err() {
        shared.completed.fetch_sub(held.received, Ordering::Relaxed);
    }
    shared.plan().settle(held.claim, received);
    flushed.map_err(|error| Exit::Fatal(error.to_string()))?;
    let (start, _) = held.claim;
    shared.checks.settled(sender, start, start + received);
    if !shared.cancel.is_cancelled() {
        let target = shared.part_file();
        shared
            .checks
            .verify(&target, &shared.cancel)
            .await
            .map_err(|error| {
                if shared.cancel.is_cancelled() {
                    Exit::Cancelled
                } else {
                    Exit::Fatal(error)
                }
            })?;
    }
    if shared.checks.banned(sender) {
        return Err(Exit::Corrupt);
    }
    Ok(())
}

async fn seek(file: &mut tokio::io::BufWriter<tokio::fs::File>, offset: u64) -> Result<(), Exit> {
    file.seek(std::io::SeekFrom::Start(offset))
        .await
        .map(|_| ())
        .map_err(|error| Exit::Fatal(error.to_string()))
}

async fn transfer(
    shared: &Shared,
    addr: &SourceAddr,
    conn: &mut Option<Conn>,
    file: &mut tokio::io::BufWriter<tokio::fs::File>,
    held: &mut Held,
    view: &mut View,
) -> Result<(), Exit> {
    let (start, end) = held.claim;
    let mut head = exchange(shared, addr, conn, held.claim).await?;
    view.found.append(&mut head.alternates);
    if head.available.is_some() {
        view.available = head.available.take();
    }
    if head.tree_uri.is_some() {
        view.tree_uri = head.tree_uri.take();
    }
    if head.chunked && matches!(head.code, 200 | 206) {
        return Err(Exit::Gone(
            "chunked transfer-encoding is not supported".into(),
        ));
    }
    let link = conn.as_mut().expect("exchange leaves a connection");
    match head.code {
        206 => {
            let (first, last, total) = head
                .content_range
                .ok_or_else(|| Exit::Failed("206 without content-range".into()))?;
            if first != start || last < first || last >= end {
                return Err(Exit::Failed(format!(
                    "unexpected content-range: {first}-{last}"
                )));
            }
            if total.is_some_and(|total| total != shared.size) {
                return Err(Exit::Gone(format!(
                    "content-range mismatch: expected size {}, got {first}-{last}/{total:?}",
                    shared.size
                )));
            }
            let len = last - first + 1;
            if head.content_length.is_some_and(|length| length != len) {
                return Err(Exit::Failed(format!(
                    "content-length mismatch: expected {len}, got {} ({})",
                    head.content_length.unwrap_or(0),
                    head.status_line
                )));
            }
            seek(file, start).await?;
            copy(shared, link, file, len, held).await?;
            if !head.persistent {
                *conn = None;
            }
            Ok(())
        }
        200 => {
            if head
                .content_length
                .is_some_and(|length| length != shared.size)
            {
                return Err(Exit::Gone(format!(
                    "content-length mismatch: expected {}, got {} ({})",
                    shared.size,
                    head.content_length.unwrap_or(0),
                    head.status_line
                )));
            }
            if (start, end) != (0, shared.size) {
                view.whole_only = true;
            }
            if start != 0 {
                let Some(fresh) = shared.plan().restart_alone(held.claim, shared.segment) else {
                    *conn = None;
                    return Ok(());
                };
                shared.checks.forget();
                shared.completed.store(0, Ordering::Relaxed);
                *held = Held {
                    claim: fresh,
                    received: 0,
                };
            }
            seek(file, 0).await?;
            let close_delimited = head.content_length.is_none();
            let streamed = stream_whole(shared, link, file, held, close_delimited, view.sender);
            let result = streamed.await;
            *conn = None;
            result
        }
        503 => Err(Exit::Busy(head.retry_after)),
        400 | 401 | 403 | 404 | 410 => Err(Exit::Gone(format!("HTTP: {}", head.status_line))),
        _ => Err(Exit::Failed(format!("HTTP: {}", head.status_line))),
    }
}

async fn stream_whole(
    shared: &Shared,
    link: &mut Conn,
    file: &mut tokio::io::BufWriter<tokio::fs::File>,
    held: &mut Held,
    close_delimited: bool,
    sender: u32,
) -> Result<(), Exit> {
    loop {
        let (start, end) = held.claim;
        copy(shared, link, file, end - start - held.received, held).await?;
        if end >= shared.size {
            if close_delimited {
                let mut probe = [0u8; 1];
                let extra = timeout(Duration::from_secs(30), link.reader.read(&mut probe))
                    .await
                    .map_err(|_| Exit::Failed("final read timeout".into()))?
                    .map_err(|error| Exit::Failed(error.to_string()))?;
                if extra > 0 {
                    return Err(Exit::Failed(
                        "unexpected extra bytes after expected content length".into(),
                    ));
                }
            }
            return Ok(());
        }
        settle(shared, file, held, sender).await?;
        let next = shared.plan().claim(shared.segment, None, Some(end));
        *held = Held {
            claim: next.unwrap_or((end, end)),
            received: 0,
        };
        if next.is_none() {
            return Ok(());
        }
    }
}

async fn run_worker(
    shared: Arc<Shared>,
    index: usize,
    addr: SourceAddr,
    available: Option<RangeSet>,
    whole_only: bool,
    tree_asked: bool,
    rate: Option<u64>,
) -> Report {
    let mut view = View {
        sender: index as u32,
        served: false,
        found: Vec::new(),
        available,
        whole_only,
        tree_asked,
        tree_uri: None,
        rate,
    };
    let exit = work(&shared, &addr, &mut view).await;
    Report {
        index,
        exit,
        served: view.served,
        found: view.found,
        available: view.available,
        whole_only: view.whole_only,
        tree_asked: view.tree_asked,
        rate: view.rate,
    }
}

async fn work(shared: &Shared, addr: &SourceAddr, view: &mut View) -> Exit {
    let opened = tokio::fs::OpenOptions::new()
        .write(true)
        .open(&shared.part_path)
        .await;
    let mut file = match opened {
        Ok(file) => tokio::io::BufWriter::with_capacity(256 * 1024, file),
        Err(error) => return Exit::Fatal(error.to_string()),
    };
    let mut conn: Option<Conn> = None;
    loop {
        if shared.cancel.is_cancelled() {
            return Exit::Cancelled;
        }
        if let Err(exit) = learn_tree(shared, addr, &mut conn, view).await {
            return exit;
        }
        let at = view.whole_only.then_some(0);
        let claimed =
            shared
                .plan()
                .claim_paced(view.rate, shared.segment, view.available.as_ref(), at);
        let Some(claim) = claimed else {
            return Exit::Idle;
        };
        let mut held = Held { claim, received: 0 };
        let started = Instant::now();
        let result = transfer(shared, addr, &mut conn, &mut file, &mut held, view).await;
        if held.received > 0 {
            view.rate = Some(rate_since(held.received, started));
        }
        let settled = settle(shared, &mut file, &held, view.sender).await;
        match (result, settled) {
            (Err(Exit::Cancelled), _) => return Exit::Cancelled,
            (_, Err(exit)) | (Err(exit), Ok(())) => return exit,
            (Ok(()), Ok(())) => view.served = true,
        }
    }
}

pub(crate) async fn prepare(part: &Path, size: u64, urn: &str) -> Result<RangeSet, GnutellaError> {
    if let Some(parent) = part.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let existing = match tokio::fs::metadata(part).await {
        Ok(meta) if meta.is_file() => Some(meta.len()),
        _ => None,
    };
    let saved = match tokio::fs::read(map_path_for(part)).await {
        Ok(bytes) => Some(read_map(&bytes, size, urn)),
        Err(_) => None,
    };
    let mut done = RangeSet::default();
    match (existing, saved) {
        (Some(len), Some(Some(saved))) if len == size => done = saved,
        (Some(len), None) if len > 0 && len < size => done.insert(0, len),
        _ => {}
    }
    let file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(done.is_empty())
        .open(part)
        .await?;
    file.set_len(size).await?;
    Ok(done)
}

pub(crate) fn read_map(bytes: &[u8], size: u64, urn: &str) -> Option<RangeSet> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    if value.get("size")?.as_u64()? != size
        || !value.get("urn")?.as_str()?.eq_ignore_ascii_case(urn)
    {
        return None;
    }
    let mut set = RangeSet::default();
    for range in value.get("done")?.as_array()? {
        let start = range.get(0)?.as_u64()?;
        let end = range.get(1)?.as_u64()?;
        if start >= end || end > size {
            return None;
        }
        set.insert(start, end);
    }
    Some(set)
}

pub(crate) async fn write_map(part: &Path, size: u64, urn: &str, done: &RangeSet) {
    let path = map_path_for(part);
    let body = serde_json::json!({ "size": size, "urn": urn, "done": done.0 }).to_string();
    let mut temp = path.as_os_str().to_owned();
    temp.push(".tmp");
    let temp = PathBuf::from(temp);
    let written = async {
        tokio::fs::write(&temp, body).await?;
        tokio::fs::rename(&temp, &path).await
    };
    if let Err(error) = written.await {
        tracing::warn!("could not save {}: {error}", path.display());
        let _ = tokio::fs::remove_file(&temp).await;
    }
}

fn admit(sources: &mut Vec<Source>, from_local: bool, found: Vec<SourceAddr>) {
    let mut live = sources.iter().filter(|source| !source.dead).count();
    for addr in found {
        if live >= MAX_SOURCES || sources.len() >= MAX_SEEN_SOURCES {
            return;
        }
        if !addr.wire_safe() || (is_local_host(&addr.host) && !from_local) {
            continue;
        }
        let known = sources
            .iter()
            .any(|source| source.addr.host == addr.host && source.addr.port == addr.port);
        if !known {
            sources.push(Source::new(addr));
            live += 1;
        }
    }
}

pub(crate) async fn fetch(
    req: SwarmFetch<'_>,
    completed: Arc<AtomicU64>,
    connections: Arc<AtomicU32>,
    cancel: CancellationToken,
    proxy: risuko_http::ProxyConnector,
) -> Result<PathBuf, GnutellaError> {
    let part_path = part_path_for(req.out_path);
    let done = prepare(&part_path, req.file_size, req.urn).await?;
    write_map(&part_path, req.file_size, req.urn, &done).await;
    completed.store(done.total(), Ordering::Relaxed);
    let mut saved_total = done.total();
    let shared = Arc::new(Shared {
        plan: Mutex::new(Plan::new(req.file_size, done)),
        checks: BlockChecks::default(),
        tree_root: expected_tree_root(req.urn),
        completed,
        cancel: cancel.clone(),
        proxy,
        part_path: part_path.clone(),
        urn: req.urn.to_string(),
        size: req.file_size,
        segment: req.tuning.segment.max(1),
    });
    let mut sources: Vec<Source> = Vec::new();
    for addr in req.sources {
        // a link may name several addresses on one host; peers name each host and port once
        let fresh = !sources.iter().any(|source| source.addr == addr);
        if fresh && addr.wire_safe() && sources.len() < MAX_SOURCES {
            sources.push(Source::new(addr));
        }
    }
    let mut running: JoinSet<Report> = JoinSet::new();
    let mut last_error: Option<String> = None;
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let outcome: Result<(), GnutellaError> = loop {
        if shared.plan().complete() {
            if !shared.checks.known() {
                break Ok(());
            }
            if running.is_empty() {
                if let Err(error) = shared
                    .checks
                    .verify(&shared.part_file(), &shared.cancel)
                    .await
                {
                    break Err(GnutellaError::Network(error));
                }
                if shared.checks.all_verified() {
                    break Ok(());
                }
                continue;
            }
        }
        let now = Instant::now();
        for (index, source) in sources.iter_mut().enumerate() {
            if running.len() >= MAX_WORKERS {
                break;
            }
            if !source.dead && shared.checks.banned(index as u32) {
                source.dead = true;
                last_error = Some(CORRUPT.into());
            }
            if !source.ready(now) {
                continue;
            }
            let at = source.whole_only.then_some(0);
            let has_work = shared
                .plan()
                .find(shared.segment, source.available.as_ref(), at)
                .is_some();
            if !has_work {
                continue;
            }
            source.active = true;
            source.retry_at = None;
            running.spawn(run_worker(
                shared.clone(),
                index,
                source.addr.clone(),
                source.available.clone(),
                source.whole_only,
                source.tree_asked,
                source.rate,
            ));
        }
        connections.store(running.len() as u32, Ordering::Relaxed);

        if running.is_empty() {
            let live: Vec<&Source> = sources.iter().filter(|source| !source.dead).collect();
            let wake = live
                .iter()
                .filter_map(|source| source.retry_at)
                .filter(|at| *at > now)
                .min();
            if let Some(wake) = wake {
                tokio::select! {
                    _ = cancel.cancelled() => break Err(GnutellaError::Network("cancelled".into())),
                    _ = tokio::time::sleep_until(wake) => continue,
                }
            }
            let restartable = !live.is_empty()
                && live.iter().all(|source| source.whole_only)
                && !shared.plan().done.is_empty();
            if restartable {
                shared.plan().done = RangeSet::default();
                shared.checks.forget();
                shared.completed.store(0, Ordering::Relaxed);
                continue;
            }
            break Err(match last_error.take() {
                Some(message) => GnutellaError::Network(message),
                None => GnutellaError::NoSource,
            });
        }

        tokio::select! {
            _ = cancel.cancelled() => break Err(GnutellaError::Network("cancelled".into())),
            _ = tick.tick() => {
                let snapshot = shared.plan().done.clone();
                if snapshot.total() != saved_total {
                    saved_total = snapshot.total();
                    write_map(&part_path, shared.size, &shared.urn, &snapshot).await;
                }
            }
            joined = running.join_next() => {
                let report = match joined {
                    Some(Ok(report)) => report,
                    Some(Err(error)) => break Err(GnutellaError::Network(format!("worker stopped: {error}"))),
                    None => continue,
                };
                let from_local = {
                    let source = &mut sources[report.index];
                    source.active = false;
                    source.available = report.available;
                    source.whole_only = report.whole_only;
                    source.tree_asked = report.tree_asked;
                    source.rate = report.rate;
                    if report.served {
                        source.failures = 0;
                        source.busy_replies = 0;
                    }
                    match report.exit {
                        Exit::Idle | Exit::Cancelled => {}
                        Exit::Busy(after) => {
                            source.busy_replies += 1;
                            if source.busy_replies > MAX_BUSY_REPLIES {
                                source.dead = true;
                                last_error = Some("the source stayed busy".into());
                            } else {
                                let wait = match after.unwrap_or(DEFAULT_RETRY_AFTER).min(MAX_RETRY_AFTER) {
                                    0 => req.tuning.retry_base,
                                    seconds => Duration::from_secs(seconds),
                                };
                                source.retry_at = Some(Instant::now() + wait);
                            }
                        }
                        Exit::Failed(message) => {
                            source.failures += 1;
                            last_error = Some(message);
                            if source.failures >= MAX_FAILURES {
                                source.dead = true;
                            } else {
                                let wait = req.tuning.retry_base * 2u32.pow(source.failures - 1);
                                source.retry_at = Some(Instant::now() + wait);
                            }
                        }
                        Exit::Gone(message) => {
                            source.dead = true;
                            last_error = Some(message);
                        }
                        Exit::Corrupt => {
                            source.dead = true;
                            last_error = Some(CORRUPT.into());
                        }
                        Exit::Fatal(message) => break Err(GnutellaError::Network(message)),
                    }
                    source.local
                };
                admit(&mut sources, from_local, report.found);
            }
        }
    };

    stop_workers(&mut running, cancel.is_cancelled()).await;
    connections.store(0, Ordering::Relaxed);
    if let Err(error) = outcome {
        let snapshot = shared.plan().done.clone();
        write_map(&part_path, shared.size, &shared.urn, &snapshot).await;
        return Err(error);
    }

    if let Some(expected) = expected_sha1(req.urn) {
        if hash_file(&part_path, &cancel).await?.as_slice() != expected {
            let _ = tokio::fs::remove_file(&part_path).await;
            let _ = tokio::fs::remove_file(map_path_for(&part_path)).await;
            return Err(GnutellaError::Network("sha1 mismatch".into()));
        }
    }
    let path = finalize_part(&part_path, req.out_path, req.auto_rename).await?;
    let _ = tokio::fs::remove_file(map_path_for(&part_path)).await;
    Ok(path)
}

async fn stop_workers(running: &mut JoinSet<Report>, cancelled: bool) {
    if cancelled {
        let stop = timeout(Duration::from_secs(5), async {
            while running.join_next().await.is_some() {}
        });
        if stop.await.is_ok() {
            return;
        }
    }
    running.shutdown().await;
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use tokio::net::TcpListener;

    use super::super::peer::testing::urn_of;
    use super::*;

    #[derive(Clone, Copy)]
    enum TreeReply {
        Dime,
        Raw,
        Wrong,
    }

    #[derive(Clone, Default)]
    struct Servent {
        tree: Option<TreeReply>,
        corrupt: bool,
        have: Option<(u64, u64)>,
        alt: Option<String>,
        busy: usize,
        busy_at: Option<usize>,
        cut_after: Option<usize>,
        ignore_range: bool,
        gone: bool,
        delay: Duration,
    }

    struct Running {
        port: u16,
        hits: Arc<AtomicUsize>,
        trees: Arc<AtomicUsize>,
        ranges: Arc<Mutex<Vec<(u64, u64)>>>,
    }

    impl Running {
        fn trees(&self) -> usize {
            self.trees.load(Ordering::Relaxed)
        }

        fn hits(&self) -> usize {
            self.hits.load(Ordering::Relaxed)
        }

        fn ranges(&self) -> Vec<(u64, u64)> {
            self.ranges.lock().unwrap().clone()
        }
    }

    fn sample(len: usize) -> Arc<Vec<u8>> {
        Arc::new((0..len).map(|i| (i * 7 + 3) as u8).collect())
    }

    async fn read_request(sock: &mut tokio::net::TcpStream) -> Option<String> {
        let mut req = Vec::new();
        let mut byte = [0u8; 1];
        while !req.ends_with(b"\r\n\r\n") {
            if sock.read(&mut byte).await.ok()? == 0 {
                return None;
            }
            req.push(byte[0]);
        }
        Some(String::from_utf8_lossy(&req).into_owned())
    }

    fn requested_range(request: &str) -> Option<(u64, u64)> {
        let line = request
            .lines()
            .find(|line| line.starts_with("Range: bytes="))?;
        let (first, last) = line["Range: bytes=".len()..].trim().split_once('-')?;
        Some((first.parse().ok()?, last.parse::<u64>().ok()? + 1))
    }

    async fn serve(data: Arc<Vec<u8>>, behaviour: Servent) -> Running {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let running = Running {
            port: listener.local_addr().unwrap().port(),
            hits: Arc::new(AtomicUsize::new(0)),
            trees: Arc::new(AtomicUsize::new(0)),
            ranges: Arc::new(Mutex::new(Vec::new())),
        };
        let (hits, ranges) = (running.hits.clone(), running.ranges.clone());
        let trees = running.trees.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let (data, behaviour) = (data.clone(), behaviour.clone());
                let (hits, ranges) = (hits.clone(), ranges.clone());
                let trees = trees.clone();
                tokio::spawn(async move {
                    while let Some(request) = read_request(&mut sock).await {
                        let target = request.split_whitespace().nth(1).unwrap_or_default();
                        if target.starts_with("/uri-res/N2X") || target.starts_with("/tigertree/") {
                            trees.fetch_add(1, Ordering::Relaxed);
                            let tree = blockcheck::tree_of(&data, 1024);
                            let body = match behaviour.tree {
                                Some(TreeReply::Dime) => blockcheck::dime_of(&tree),
                                Some(TreeReply::Raw) => tree,
                                Some(TreeReply::Wrong) => blockcheck::tree_of(&data[1..], 1024),
                                None => Vec::new(),
                            };
                            let head = format!(
                                "HTTP/1.1 {}\r\nContent-Length: {}\r\n\r\n",
                                if body.is_empty() {
                                    "404 Not Found"
                                } else {
                                    "200 OK"
                                },
                                body.len()
                            );
                            let _ = sock.write_all(head.as_bytes()).await;
                            let _ = sock.write_all(&body).await;
                            continue;
                        }
                        let hit = hits.fetch_add(1, Ordering::Relaxed);
                        tokio::time::sleep(behaviour.delay).await;
                        let root =
                            crate::engine::adc::proto::base32(&blockcheck::block_hash(&data));
                        let extra = format!(
                            "{}{}{}",
                            match behaviour.tree {
                                Some(TreeReply::Raw) => {
                                    format!("X-TigerTree-Path: /tigertree/v3?urn:tree:tiger/:{root}\r\n")
                                }
                                Some(_) =>
                                    format!("X-Thex-URI: /uri-res/N2X?urn:sha1:ANY;{root}\r\n"),
                                None => String::new(),
                            },
                            behaviour
                                .alt
                                .as_ref()
                                .map(|alt| format!("X-Alt: {alt}\r\n"))
                                .unwrap_or_default(),
                            behaviour
                                .have
                                .map(|(a, b)| format!(
                                    "X-Available-Ranges: bytes {a}-{}\r\n",
                                    b - 1
                                ))
                                .unwrap_or_default(),
                        );
                        if behaviour.gone {
                            let _ = sock
                                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                                .await;
                            continue;
                        }
                        if hit < behaviour.busy || behaviour.busy_at == Some(hit) {
                            let _ = sock
                                .write_all(
                                    b"HTTP/1.1 503 Busy\r\nRetry-After: 0\r\nContent-Length: 0\r\n\r\n",
                                )
                                .await;
                            continue;
                        }
                        if behaviour.ignore_range {
                            let head = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                                data.len()
                            );
                            let _ = sock.write_all(head.as_bytes()).await;
                            let _ = sock.write_all(&data).await;
                            return;
                        }
                        let (first, end) = requested_range(&request).unwrap();
                        ranges.lock().unwrap().push((first, end));
                        let outside = behaviour.have.is_some_and(|(a, b)| first < a || end > b);
                        if outside {
                            let head = format!(
                                "HTTP/1.1 416 Requested Range Not Satisfiable\r\n{extra}Content-Length: 0\r\n\r\n"
                            );
                            let _ = sock.write_all(head.as_bytes()).await;
                            continue;
                        }
                        let mut body = data[first as usize..end as usize].to_vec();
                        if behaviour.corrupt {
                            body.iter_mut().for_each(|byte| *byte ^= 0xff);
                        }
                        let body = &body[..];
                        let head = format!(
                            "HTTP/1.1 206 Partial Content\r\n{extra}Content-Range: bytes {first}-{}/{}\r\nContent-Length: {}\r\n\r\n",
                            end - 1,
                            data.len(),
                            body.len()
                        );
                        let _ = sock.write_all(head.as_bytes()).await;
                        match behaviour.cut_after {
                            Some(keep) if hit == behaviour.busy => {
                                let _ = sock.write_all(&body[..keep.min(body.len())]).await;
                                return;
                            }
                            _ => {
                                let _ = sock.write_all(body).await;
                            }
                        }
                    }
                });
            }
        });
        running
    }

    fn source(servent: &Running, urn: &str) -> SourceAddr {
        SourceAddr::n2r("127.0.0.1".into(), servent.port, urn)
    }

    fn bitprint_of(data: &[u8]) -> String {
        format!(
            "urn:bitprint:{}.{}",
            urn_of(data).trim_start_matches("urn:sha1:"),
            crate::engine::adc::proto::base32(&blockcheck::block_hash(data))
        )
    }

    async fn download(
        sources: Vec<SourceAddr>,
        data: &[u8],
        out: &Path,
        segment: u64,
        cancel: CancellationToken,
    ) -> Result<PathBuf, GnutellaError> {
        download_as(&urn_of(data), sources, data, out, segment, cancel).await
    }

    async fn download_as(
        urn: &str,
        sources: Vec<SourceAddr>,
        data: &[u8],
        out: &Path,
        segment: u64,
        cancel: CancellationToken,
    ) -> Result<PathBuf, GnutellaError> {
        fetch(
            SwarmFetch {
                sources,
                urn,
                file_size: data.len() as u64,
                out_path: out,
                auto_rename: true,
                tuning: Tuning {
                    segment,
                    retry_base: Duration::from_millis(10),
                },
            },
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU32::new(0)),
            cancel,
            risuko_http::ProxyConnector::direct(),
        )
        .await
    }

    fn covered(ranges: &[(u64, u64)]) -> u64 {
        ranges.iter().map(|(a, b)| b - a).sum()
    }

    #[test]
    fn ranges_merge_and_report_their_gaps() {
        let mut set = RangeSet::default();
        set.insert(10, 20);
        set.insert(30, 40);
        set.insert(20, 30);
        set.insert(5, 5);
        assert_eq!(set.0, vec![(10, 40)]);
        set.insert(0, 4);
        assert_eq!(set.0, vec![(0, 4), (10, 40)]);
        assert_eq!(set.total(), 34);
        assert_eq!(set.gaps(50), vec![(4, 10), (40, 50)]);
        assert_eq!(RangeSet::default().gaps(8), vec![(0, 8)]);
        assert_eq!(set.gaps(40), vec![(4, 10)]);
    }

    #[test]
    fn ranges_can_be_taken_back_and_asked_about() {
        let mut set = RangeSet::default();
        set.insert(0, 100);
        set.remove(20, 30);
        set.remove(90, 200);
        set.remove(50, 50);
        assert_eq!(set.0, vec![(0, 20), (30, 90)]);
        assert!(set.covers(30, 90) && set.covers(5, 5) && set.covers(0, 20));
        assert!(!set.covers(10, 40) && !set.covers(89, 91));
        set.remove(0, 1000);
        assert!(set.is_empty());

        let mut plan = Plan::new(100, RangeSet::default());
        let claim = plan.claim(100, None, None).unwrap();
        plan.settle(claim, 100);
        assert!(plan.complete());
        plan.unsettle(40, 60);
        assert!(!plan.complete());
        assert_eq!(plan.claim(100, None, None), Some((40, 60)));
    }

    #[test]
    fn claims_skip_finished_and_held_bytes_and_respect_what_a_source_has() {
        let mut plan = Plan::new(100, RangeSet::default());
        plan.done.insert(0, 10);
        assert_eq!(plan.claim(20, None, None), Some((10, 30)));
        assert_eq!(plan.claim(20, None, None), Some((30, 50)));
        let mut partial = RangeSet::default();
        partial.insert(60, 70);
        assert_eq!(plan.claim(20, Some(&partial), None), Some((60, 70)));
        assert_eq!(plan.claim(20, Some(&partial), None), None);
        assert_eq!(plan.claim(20, None, Some(0)), None);
        assert_eq!(plan.claim(20, None, Some(50)), Some((50, 60)));
        plan.settle((10, 30), 5);
        assert_eq!(plan.done.0, vec![(0, 15)]);
        assert_eq!(plan.claim(100, None, None), Some((15, 30)));
        assert!(!plan.complete());
    }

    #[test]
    fn a_whole_file_reply_restarts_only_when_nothing_else_is_in_flight() {
        let mut plan = Plan::new(100, RangeSet::default());
        plan.done.insert(0, 40);
        let mine = plan.claim(20, None, None).unwrap();
        let other = plan.claim(20, None, None).unwrap();
        assert_eq!(plan.restart_alone(mine, 20), None);
        plan.settle(other, 20);
        assert_eq!(plan.restart_alone(mine, 20), Some((0, 20)));
        assert!(plan.done.is_empty());
    }

    #[test]
    fn peers_can_name_other_sources_in_both_header_forms() {
        let urn = "urn:sha1:PLSTQHKO5F2F5OJG6DNCKEXNV6YLQ47A";
        let compact = parse_compact_alternates(
            "tls=F, 1.2.3.4:5000 ,5.6.7.8,[2001:db8::1]:7000,host.example:1,9.9.9.9:0",
            urn,
        );
        assert_eq!(
            compact,
            vec![
                SourceAddr::n2r("1.2.3.4".into(), 5000, urn),
                SourceAddr::n2r("5.6.7.8".into(), 6346, urn),
                SourceAddr::n2r("2001:db8::1".into(), 7000, urn),
            ]
        );
        let urls = parse_url_alternates(
            "http://1.2.3.4:6346/uri-res/N2R?urn:sha1:plstqhko5f2f5ojg6dnckexnv6ylq47a 2002-04-30T08:30Z, http://5.6.7.8:6346/uri-res/N2R?urn:sha1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA, http://host.example/uri-res/N2R?urn:sha1:PLSTQHKO5F2F5OJG6DNCKEXNV6YLQ47A, ftp://1.2.3.4/x",
            urn,
        );
        assert_eq!(urls.len(), 1);
        assert_eq!((urls[0].host.as_str(), urls[0].port), ("1.2.3.4", 6346));
        assert!(urls[0].target.starts_with("/uri-res/N2R?urn:sha1:"));
    }

    #[test]
    fn available_ranges_are_read_as_inclusive_byte_ranges() {
        assert_eq!(
            parse_available_ranges("bytes 0-9, 20-29").unwrap().0,
            vec![(0, 10), (20, 30)]
        );
        assert_eq!(parse_available_ranges("bytes=5-5").unwrap().0, vec![(5, 6)]);
        assert!(parse_available_ranges("bytes").unwrap().is_empty());
        assert_eq!(parse_available_ranges("bytes 9-1"), None);
        assert_eq!(parse_available_ranges("items 0-9"), None);
    }

    #[test]
    fn a_public_peer_cannot_point_the_download_at_private_addresses() {
        let urn = "urn:sha1:PLSTQHKO5F2F5OJG6DNCKEXNV6YLQ47A";
        let named = || {
            vec![
                SourceAddr::n2r("192.168.1.10".into(), 6346, urn),
                SourceAddr::n2r("127.0.0.1".into(), 80, urn),
                SourceAddr::n2r("100.64.0.1".into(), 6346, urn),
                SourceAddr::n2r("fe80::1".into(), 6346, urn),
                SourceAddr::n2r("8.8.8.8".into(), 6346, urn),
                SourceAddr::n2r("8.8.8.8".into(), 6346, urn),
            ]
        };
        let mut sources = Vec::new();
        admit(&mut sources, false, named());
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].addr.host, "8.8.8.8");
        let mut lan = Vec::new();
        admit(&mut lan, true, named());
        assert_eq!(lan.len(), 5);
        assert!(lan[0].local && !lan[4].local);
        let mut full = Vec::new();
        let many = (0..100)
            .map(|i| SourceAddr::n2r(format!("9.9.{}.{}", i / 250, i % 250 + 1), 6346, urn));
        admit(&mut full, false, many.collect());
        assert_eq!(full.len(), MAX_SOURCES);
    }

    #[test]
    fn a_claim_is_sized_to_what_the_source_delivers() {
        const MIB: u64 = 1 << 20;
        let first = |rate, grain| {
            let mut plan = Plan::new(64 * MIB, RangeSet::default());
            plan.set_grain(grain);
            plan.claim_paced(rate, 4 * MIB, None, None).unwrap().1
        };
        assert_eq!(first(None, 1), MIB / 2);
        assert_eq!(first(Some(5_000), 1), MIB / 4);
        assert_eq!(first(Some(100_000), 1), 1_500_000);
        assert_eq!(first(Some(u64::MAX), 1), 4 * MIB);
        assert_eq!(first(Some(5_000), MIB), MIB);
        assert_eq!(first(Some(100_000), MIB), MIB);
        assert_eq!(first(None, 8 * MIB), 4 * MIB);
    }

    #[test]
    fn a_claim_ends_on_a_hash_block_where_it_can() {
        let mut plan = Plan::new(100, RangeSet::default());
        plan.done.insert(0, 5);
        plan.set_grain(16);
        assert_eq!(plan.claim(40, None, None), Some((5, 32)));
        assert_eq!(plan.claim(40, None, None), Some((32, 64)));
        assert_eq!(plan.claim(8, None, None), Some((64, 72)));
        assert_eq!(plan.claim(40, None, None), Some((72, 100)));
    }

    #[tokio::test]
    async fn a_source_starts_with_a_small_piece_and_keeps_its_pace_when_asked_again() {
        const HALF: u64 = 512 * 1024;
        let data = sample(6 * 1024 * 1024);
        let servent = serve(
            data.clone(),
            Servent {
                busy_at: Some(1),
                ..Servent::default()
            },
        )
        .await;
        let urn = urn_of(&data);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        download(
            vec![source(&servent, &urn)],
            &data,
            &out,
            SEGMENT_BYTES,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), *data);
        assert_eq!(
            servent.ranges(),
            vec![(0, HALF), (HALF, 9 * HALF), (9 * HALF, 12 * HALF)]
        );
    }

    #[test]
    fn dead_sources_make_room_for_new_ones_up_to_a_limit() {
        let urn = "urn:sha1:PLSTQHKO5F2F5OJG6DNCKEXNV6YLQ47A";
        let named = |from: usize, count: usize| {
            (from..from + count)
                .map(|i| SourceAddr::n2r(format!("9.9.{}.{}", i / 250, i % 250 + 1), 6346, urn))
                .collect::<Vec<_>>()
        };
        let mut sources = Vec::new();
        admit(&mut sources, false, named(0, MAX_SOURCES));
        sources.iter_mut().take(2).for_each(|s| s.dead = true);
        admit(&mut sources, false, named(0, MAX_SOURCES + 10));
        assert_eq!(sources.len(), MAX_SOURCES + 2);
        for round in 1..8 {
            sources.iter_mut().for_each(|s| s.dead = true);
            admit(&mut sources, false, named(round * 100, MAX_SOURCES));
        }
        assert_eq!(sources.len(), MAX_SEEN_SOURCES);
    }

    #[tokio::test]
    async fn a_shorter_partial_of_another_file_is_not_taken_as_a_start() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("f.bin.part");
        std::fs::write(&part, [9u8; 8]).unwrap();
        assert_eq!(prepare(&part, 16, "urn:mine").await.unwrap().total(), 8);

        std::fs::write(&part, [9u8; 8]).unwrap();
        write_map(&part, 8, "urn:theirs", &RangeSet::default()).await;
        assert!(prepare(&part, 16, "urn:mine").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn two_sources_share_the_file() {
        let data = sample(64);
        let slow = Servent {
            delay: Duration::from_millis(15),
            ..Servent::default()
        };
        let (a, b) = (
            serve(data.clone(), slow.clone()).await,
            serve(data.clone(), slow).await,
        );
        let urn = urn_of(&data);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let saved = download(
            vec![source(&a, &urn), source(&b, &urn)],
            &data,
            &out,
            8,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(saved).unwrap(), *data);
        assert!(a.hits() > 0 && b.hits() > 0, "{} {}", a.hits(), b.hits());
        assert_eq!(covered(&a.ranges()) + covered(&b.ranges()), 64);
        assert!(!part_path_for(&out).exists());
        assert!(!map_path_for(&part_path_for(&out)).exists());
    }

    #[tokio::test]
    async fn a_source_named_by_a_peer_finishes_what_the_first_one_lacks() {
        let data = sample(48);
        let full = serve(data.clone(), Servent::default()).await;
        let partial = serve(
            data.clone(),
            Servent {
                have: Some((0, 16)),
                alt: Some(format!("127.0.0.1:{}", full.port)),
                ..Servent::default()
            },
        )
        .await;
        let urn = urn_of(&data);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        download(
            vec![source(&partial, &urn)],
            &data,
            &out,
            8,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), *data);
        assert!(full.hits() > 0);
        assert!(covered(&full.ranges()) >= 32);
    }

    #[tokio::test]
    async fn a_busy_source_is_asked_again() {
        let data = sample(24);
        let servent = serve(
            data.clone(),
            Servent {
                busy: 2,
                ..Servent::default()
            },
        )
        .await;
        let urn = urn_of(&data);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        download(
            vec![source(&servent, &urn)],
            &data,
            &out,
            64,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), *data);
        assert_eq!(servent.hits(), 3);
    }

    #[tokio::test]
    async fn bytes_from_a_dropped_connection_are_kept_and_not_asked_for_again() {
        let data = sample(32);
        let servent = serve(
            data.clone(),
            Servent {
                cut_after: Some(5),
                ..Servent::default()
            },
        )
        .await;
        let urn = urn_of(&data);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        download(
            vec![source(&servent, &urn)],
            &data,
            &out,
            16,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), *data);
        let ranges = servent.ranges();
        assert_eq!(ranges[0], (0, 16));
        assert_eq!(ranges[1].0, 5);
        assert_eq!(covered(&ranges), 16 + 27);
    }

    #[tokio::test]
    async fn a_source_without_the_file_does_not_stop_the_others() {
        let data = sample(24);
        let gone = serve(
            data.clone(),
            Servent {
                gone: true,
                ..Servent::default()
            },
        )
        .await;
        let good = serve(data.clone(), Servent::default()).await;
        let urn = urn_of(&data);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        download(
            vec![source(&gone, &urn), source(&good, &urn)],
            &data,
            &out,
            8,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), *data);
        assert_eq!(gone.hits(), 1);

        let other = dir.path().join("g.bin");
        let err = download(
            vec![source(&gone, &urn)],
            &data,
            &other,
            8,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("404"), "{err}");
        let empty = download(Vec::new(), &data, &other, 8, CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(empty, GnutellaError::NoSource), "{empty}");
    }

    #[tokio::test]
    async fn a_peer_that_ignores_ranges_serves_the_whole_file_in_one_reply() {
        let data = sample(40);
        let servent = serve(
            data.clone(),
            Servent {
                ignore_range: true,
                ..Servent::default()
            },
        )
        .await;
        let urn = urn_of(&data);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        download(
            vec![source(&servent, &urn)],
            &data,
            &out,
            8,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), *data);
        assert_eq!(servent.hits(), 1);
    }

    #[tokio::test]
    async fn a_saved_map_limits_the_next_run_to_the_missing_bytes() {
        let data = sample(32);
        let urn = urn_of(&data);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let part = part_path_for(&out);
        let mut partial = vec![0u8; 32];
        partial[8..24].copy_from_slice(&data[8..24]);
        std::fs::write(&part, &partial).unwrap();
        std::fs::write(
            map_path_for(&part),
            serde_json::json!({ "size": 32, "urn": urn, "done": [[8, 24]] }).to_string(),
        )
        .unwrap();
        let servent = serve(data.clone(), Servent::default()).await;
        let completed = Arc::new(AtomicU64::new(0));
        fetch(
            SwarmFetch {
                sources: vec![source(&servent, &urn)],
                urn: &urn,
                file_size: 32,
                out_path: &out,
                auto_rename: true,
                tuning: Tuning {
                    segment: 64,
                    retry_base: Duration::from_millis(10),
                },
            },
            completed.clone(),
            Arc::new(AtomicU32::new(0)),
            CancellationToken::new(),
            risuko_http::ProxyConnector::direct(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), *data);
        assert_eq!(servent.ranges(), vec![(0, 8), (24, 32)]);
        assert_eq!(completed.load(Ordering::Relaxed), 32);
        assert!(!map_path_for(&part).exists());
    }

    #[tokio::test]
    async fn a_map_for_another_file_or_size_is_ignored() {
        let data = sample(16);
        let urn = urn_of(&data);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let part = part_path_for(&out);
        std::fs::write(&part, vec![9u8; 16]).unwrap();
        std::fs::write(
            map_path_for(&part),
            serde_json::json!({ "size": 16, "urn": "urn:sha1:OTHER", "done": [[0, 16]] })
                .to_string(),
        )
        .unwrap();
        let servent = serve(data.clone(), Servent::default()).await;
        download(
            vec![source(&servent, &urn)],
            &data,
            &out,
            64,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), *data);
        assert_eq!(servent.ranges(), vec![(0, 16)]);
        assert_eq!(
            read_map(br#"{"size":16,"urn":"u","done":[[4,2]]}"#, 16, "u"),
            None
        );
        assert_eq!(
            read_map(br#"{"size":16,"urn":"u","done":[[0,17]]}"#, 16, "u"),
            None
        );
        assert_eq!(
            read_map(br#"{"size":8,"urn":"u","done":[]}"#, 16, "u"),
            None
        );
    }

    #[tokio::test]
    async fn stopping_saves_what_arrived_and_the_next_run_fetches_only_the_rest() {
        let data = sample(64);
        let urn = urn_of(&data);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let part = part_path_for(&out);
        let slow = serve(
            data.clone(),
            Servent {
                delay: Duration::from_millis(40),
                ..Servent::default()
            },
        )
        .await;
        let cancel = CancellationToken::new();
        let stopper = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            stopper.cancel();
        });
        let err = download(vec![source(&slow, &urn)], &data, &out, 8, cancel)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("cancelled"), "{err}");
        let saved = read_map(&std::fs::read(map_path_for(&part)).unwrap(), 64, &urn).unwrap();
        assert!(saved.total() >= 8 && saved.total() < 64, "{saved:?}");
        assert_eq!(std::fs::metadata(&part).unwrap().len(), 64);

        let fast = serve(data.clone(), Servent::default()).await;
        download(
            vec![source(&fast, &urn)],
            &data,
            &out,
            8,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), *data);
        assert_eq!(covered(&fast.ranges()), 64 - saved.total());
    }

    #[test]
    fn a_peer_can_say_where_its_hash_tree_is() {
        let urn = "urn:sha1:ABC";
        let thex = parse_head(
            "HTTP/1.1 206 Partial Content\r\nX-Thex-URI: /uri-res/N2X?urn:sha1:ABC;ROOTHASH\r\n\r\n",
            urn,
        )
        .unwrap();
        assert_eq!(thex.tree_uri.as_deref(), Some("/uri-res/N2X?urn:sha1:ABC"));
        let path = parse_head(
            "HTTP/1.1 206 Partial Content\r\nX-TigerTree-Path: /gnutella/tigertree/v3?urn:tree:tiger/:R\r\n\r\n",
            urn,
        )
        .unwrap();
        assert_eq!(
            path.tree_uri.as_deref(),
            Some("/gnutella/tigertree/v3?urn:tree:tiger/:R")
        );
        for elsewhere in [
            "X-Thex-URI: http://other.example/tree;R",
            "X-Thex-URI: /a b;R",
            "X-TigerTree-Path: tree",
        ] {
            let head = parse_head(&format!("HTTP/1.1 200 OK\r\n{elsewhere}\r\n\r\n"), urn).unwrap();
            assert_eq!(head.tree_uri, None, "{elsewhere}");
        }
    }

    #[tokio::test]
    async fn with_a_hash_tree_a_bad_sender_is_dropped_and_the_good_data_is_kept() {
        let data = sample(8192);
        let urn = bitprint_of(&data);
        let good = serve(
            data.clone(),
            Servent {
                tree: Some(TreeReply::Dime),
                ..Servent::default()
            },
        )
        .await;
        let bad = serve(
            data.clone(),
            Servent {
                corrupt: true,
                ..Servent::default()
            },
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let saved = download_as(
            &urn,
            vec![source(&good, &urn), source(&bad, &urn)],
            &data,
            &out,
            2048,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(saved).unwrap(), *data);
        assert_eq!(good.trees(), 1);
        assert_eq!(covered(&good.ranges()), 8192, "{:?}", good.ranges());
    }

    #[tokio::test]
    async fn a_lone_bad_sender_is_stopped_after_a_few_blocks_and_not_at_the_end() {
        let data = sample(64 * 1024);
        let urn = bitprint_of(&data);
        let bad = serve(
            data.clone(),
            Servent {
                tree: Some(TreeReply::Raw),
                corrupt: true,
                ..Servent::default()
            },
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let err = download_as(
            &urn,
            vec![source(&bad, &urn)],
            &data,
            &out,
            2048,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains(CORRUPT), "{err}");
        assert_eq!(covered(&bad.ranges()), 4096, "{:?}", bad.ranges());
        let part = part_path_for(&out);
        let kept = read_map(&std::fs::read(map_path_for(&part)).unwrap(), 65536, &urn).unwrap();
        assert_eq!(kept.total(), 0);
    }

    #[tokio::test]
    async fn a_damaged_partial_file_loses_only_its_bad_block() {
        let data = sample(8192);
        let urn = bitprint_of(&data);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let part = part_path_for(&out);
        let mut on_disk = vec![0u8; 8192];
        on_disk[..4096].copy_from_slice(&data[..4096]);
        on_disk[1500] ^= 1;
        std::fs::write(&part, &on_disk).unwrap();
        let mut done = RangeSet::default();
        done.insert(0, 4096);
        write_map(&part, 8192, &urn, &done).await;

        let peer = serve(
            data.clone(),
            Servent {
                tree: Some(TreeReply::Raw),
                ..Servent::default()
            },
        )
        .await;
        let saved = download_as(
            &urn,
            vec![source(&peer, &urn)],
            &data,
            &out,
            2048,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(saved).unwrap(), *data);
        let mut asked = peer.ranges();
        asked.sort_unstable();
        assert_eq!(asked, vec![(1024, 2048), (4096, 6144), (6144, 8192)]);
    }

    #[tokio::test]
    async fn a_tree_is_asked_for_only_when_the_link_can_check_it_and_once_per_peer() {
        let data = sample(8192);
        let dir = tempfile::tempdir().unwrap();
        let offers = |tree| Servent {
            tree: Some(tree),
            ..Servent::default()
        };

        let plain = serve(data.clone(), offers(TreeReply::Dime)).await;
        let sha1 = urn_of(&data);
        let out = dir.path().join("sha1.bin");
        download(
            vec![source(&plain, &sha1)],
            &data,
            &out,
            2048,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(plain.trees(), 0);

        let liar = serve(data.clone(), offers(TreeReply::Wrong)).await;
        let urn = bitprint_of(&data);
        let out = dir.path().join("bitprint.bin");
        let saved = download_as(
            &urn,
            vec![source(&liar, &urn)],
            &data,
            &out,
            2048,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(saved).unwrap(), *data);
        assert_eq!(liar.trees(), 1);
        assert_eq!(covered(&liar.ranges()), 8192);
    }
}
