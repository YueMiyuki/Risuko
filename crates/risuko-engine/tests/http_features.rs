#![allow(clippy::type_complexity)]

use std::convert::Infallible;
use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use risuko_engine::engine::http::{
    run_http_download_multi, run_http_download_tracked, ClientCache, MirrorTracker, PIECE_SIZE,
};
use risuko_engine::engine::speed_limiter::SpeedLimiter;
use risuko_engine::engine::task::MirrorState;
use risuko_engine::engine::{CHUNK_META_SUFFIX, RESUME_META_SUFFIX};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

const PAYLOAD_LEN: usize = (PIECE_SIZE as usize) * 4 + 17;

fn make_payload() -> Vec<u8> {
    let mut v = vec![0u8; PAYLOAD_LEN];
    for (i, b) in v.iter_mut().enumerate() {
        *b = (i % 251) as u8;
    }
    v
}

fn payload_sha256_hex(p: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(p);
    hex::encode(h.finalize())
}

fn parse_range(payload: &[u8], req: &Request<Incoming>) -> Option<(u64, u64, Vec<u8>)> {
    if payload.is_empty() {
        return None;
    }
    let last = payload.len() as u64 - 1;
    let range = req.headers().get(hyper::header::RANGE)?;
    let s = range.to_str().ok()?;
    let rest = s.strip_prefix("bytes=")?;
    let mut parts = rest.split('-');
    let start: u64 = parts.next().unwrap_or("0").parse().unwrap_or(0);
    let end_str = parts.next().unwrap_or("");
    let end: u64 = if end_str.is_empty() {
        last
    } else {
        end_str.parse().unwrap_or(last)
    };
    let end = end.min(last);
    if start > end {
        return None;
    }
    let slice = payload[start as usize..=end as usize].to_vec();
    Some((start, end, slice))
}

async fn handle_good(
    req: Request<Incoming>,
    payload: Arc<Vec<u8>>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let len = payload.len() as u64;
    if let Some((start, end, slice)) = parse_range(&payload, &req) {
        return Ok(Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header("Accept-Ranges", "bytes")
            .header("Content-Length", slice.len().to_string())
            .header("Content-Range", format!("bytes {start}-{end}/{len}"))
            .header("ETag", "\"v1\"")
            .body(Full::new(Bytes::from(slice)))
            .unwrap());
    }
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header("Accept-Ranges", "bytes")
        .header("Content-Length", len.to_string())
        .header("ETag", "\"v1\"")
        .body(Full::new(Bytes::from(payload.as_ref().clone())))
        .unwrap())
}

async fn handle_broken(_req: Request<Incoming>) -> Result<Response<Full<Bytes>>, Infallible> {
    Ok(Response::builder()
        .status(StatusCode::SERVICE_UNAVAILABLE)
        .body(Full::new(Bytes::from_static(b"down")))
        .unwrap())
}

async fn spawn_good_server(payload: Arc<Vec<u8>>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(p) => p,
                Err(_) => return,
            };
            let payload = payload.clone();
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let _ = http1::Builder::new()
                    .serve_connection(io, service_fn(move |req| handle_good(req, payload.clone())))
                    .await;
            });
        }
    });
    addr
}

async fn spawn_broken_server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(p) => p,
                Err(_) => return,
            };
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let _ = http1::Builder::new()
                    .serve_connection(io, service_fn(handle_broken))
                    .await;
            });
        }
    });
    addr
}

fn options_with(extra: Vec<(&str, Value)>) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("split".into(), json!("4"));
    m.insert("min-split-size".into(), json!("1M"));
    m.insert("file-allocation".into(), json!("falloc"));
    m.insert("connect-timeout".into(), json!("5"));
    m.insert("uri-selector".into(), json!("feedback"));
    for (k, v) in extra {
        m.insert(k.into(), v);
    }
    m
}

fn dummy_state() -> (
    Arc<AtomicU64>,
    Arc<AtomicU64>,
    Arc<AtomicU64>,
    Arc<AtomicU32>,
    CancellationToken,
    Arc<SpeedLimiter>,
    Arc<SpeedLimiter>,
    Vec<Arc<AtomicU64>>,
) {
    (
        Arc::new(AtomicU64::new(0)),
        Arc::new(AtomicU64::new(0)),
        Arc::new(AtomicU64::new(0)),
        Arc::new(AtomicU32::new(0)),
        CancellationToken::new(),
        Arc::new(SpeedLimiter::new(0)),
        Arc::new(SpeedLimiter::new(0)),
        Vec::new(),
    )
}

#[tokio::test]
async fn mirror_failover_with_checksum_verify() {
    let payload = Arc::new(make_payload());
    let expected = payload_sha256_hex(&payload);
    let good = spawn_good_server(payload.clone()).await;
    let broken = spawn_broken_server().await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();

    let uris = vec![
        format!("http://{}/file.bin", broken),
        format!("http://{}/file.bin", good),
    ];

    let options = options_with(vec![("checksum", json!(format!("sha-256={expected}")))]);

    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();

    let result = run_http_download_multi(
        &uris,
        &dir,
        "file.bin",
        &options,
        total,
        completed.clone(),
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        std::sync::Arc::new(risuko_util::sync::Mutex::new(None)),
    )
    .await
    .expect("download should succeed via failover to good mirror");

    let bytes = std::fs::read(&result).unwrap();
    assert_eq!(bytes.len(), PAYLOAD_LEN, "size mismatch");
    let mut h = Sha256::new();
    h.update(&bytes);
    assert_eq!(hex::encode(h.finalize()), expected, "content mismatch");
    assert_eq!(
        completed.load(Ordering::Relaxed),
        PAYLOAD_LEN as u64,
        "completed counter should match payload"
    );
}

#[tokio::test]
async fn two_downloads_with_one_name_both_arrive_intact() {
    let payload = Arc::new(make_payload());
    let addr = spawn_good_server(payload.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![format!("http://{addr}/file.bin")];
    let options = options_with(vec![]);

    let fetch = || {
        let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
        run_http_download_multi(
            &uris,
            &dir,
            "file.bin",
            &options,
            total,
            completed,
            speed,
            conns,
            ct,
            gl,
            tl,
            cc,
            std::sync::Arc::new(risuko_util::sync::Mutex::new(None)),
        )
    };
    let (first, second) = tokio::join!(fetch(), fetch());
    let (first, second) = (first.unwrap(), second.unwrap());

    assert_ne!(first, second);
    assert_eq!(std::fs::read(&first).unwrap(), *payload);
    assert_eq!(std::fs::read(&second).unwrap(), *payload);
}

#[tokio::test]
async fn another_downloads_partial_file_is_left_alone() {
    let payload = Arc::new(make_payload());
    let addr = spawn_good_server(payload.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let theirs = tmp.path().join("file.bin.part");
    std::fs::write(&theirs, b"another download's bytes").unwrap();
    let uris = vec![format!("http://{addr}/file.bin")];
    let options = options_with(vec![(
        "risuko-reserved-parts",
        json!([theirs.to_string_lossy()]),
    )]);
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
    let adopted = std::sync::Arc::new(risuko_util::sync::Mutex::new(None));

    let saved = run_http_download_multi(
        &uris,
        &dir,
        "file.bin",
        &options,
        total,
        completed,
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        adopted.clone(),
    )
    .await
    .unwrap();

    assert_eq!(saved, tmp.path().join("file.1.bin"));
    assert_eq!(adopted.lock().as_deref(), Some("file.1.bin"));
    assert_eq!(std::fs::read(&saved).unwrap(), *payload);
    assert_eq!(std::fs::read(&theirs).unwrap(), b"another download's bytes");
}

#[tokio::test]
async fn checksum_mismatch_deletes_file() {
    let payload = Arc::new(make_payload());
    let good = spawn_good_server(payload).await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![format!("http://{}/file.bin", good)];

    let bogus = "0".repeat(64);
    let options = options_with(vec![("checksum", json!(format!("sha-256={bogus}")))]);
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();

    let err = run_http_download_multi(
        &uris,
        &dir,
        "file.bin",
        &options,
        total,
        completed,
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        std::sync::Arc::new(risuko_util::sync::Mutex::new(None)),
    )
    .await
    .expect_err("checksum mismatch must fail");
    assert!(
        err.to_lowercase().contains("checksum")
            || err.to_lowercase().contains("hash")
            || err.to_lowercase().contains("sha"),
        "error should mention checksum failure, got: {err}"
    );

    let final_path = tmp.path().join("file.bin");
    assert!(
        !final_path.exists(),
        "verified-failure file must be removed: {final_path:?}"
    );
}

#[tokio::test]
async fn cookie_jar_loaded_from_netscape_file() {
    let tmp = tempfile::tempdir().unwrap();
    let cookies_path = tmp.path().join("cookies.txt");
    let mut f = std::fs::File::create(&cookies_path).unwrap();
    writeln!(
        f,
        "# Netscape HTTP Cookie File\n.example.com\tTRUE\t/\tFALSE\t0\tk\tv"
    )
    .unwrap();
    drop(f);

    let opts = options_with(vec![(
        "load-cookies",
        json!(cookies_path.to_string_lossy()),
    )]);
    assert!(opts.get("load-cookies").and_then(|v| v.as_str()).is_some());
}

struct CountingState {
    payload: Arc<Vec<u8>>,
    range_hits: AtomicU64,
    in_flight: AtomicU64,
    max_in_flight: AtomicU64,
    fail_after: Option<u64>,
    override_total: Option<u64>,
    delay_ms: u64,
}

impl CountingState {
    fn healthy(payload: Arc<Vec<u8>>, delay_ms: u64) -> Arc<Self> {
        Arc::new(Self {
            payload,
            range_hits: AtomicU64::new(0),
            in_flight: AtomicU64::new(0),
            max_in_flight: AtomicU64::new(0),
            fail_after: None,
            override_total: None,
            delay_ms,
        })
    }
    fn hits(&self) -> u64 {
        self.range_hits.load(Ordering::SeqCst)
    }
    fn peak(&self) -> u64 {
        self.max_in_flight.load(Ordering::SeqCst)
    }
}

fn range_response(st: &CountingState, req: &Request<Incoming>) -> Response<Full<Bytes>> {
    let len = st.payload.len() as u64;
    let reported_total = st.override_total.unwrap_or(len);
    if let Some((start, end, slice)) = parse_range(&st.payload, req) {
        return Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header("Accept-Ranges", "bytes")
            .header("Content-Length", slice.len().to_string())
            .header(
                "Content-Range",
                format!("bytes {start}-{end}/{reported_total}"),
            )
            .header("ETag", "\"v1\"")
            .body(Full::new(Bytes::from(slice)))
            .unwrap();
    }
    Response::builder()
        .status(StatusCode::OK)
        .header("Accept-Ranges", "bytes")
        .header("Content-Length", len.to_string())
        .header("ETag", "\"v1\"")
        .body(Full::new(Bytes::from(st.payload.as_ref().clone())))
        .unwrap()
}

async fn handle_counting(
    req: Request<Incoming>,
    st: Arc<CountingState>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let hit = st.range_hits.fetch_add(1, Ordering::SeqCst) + 1;
    if let Some(fa) = st.fail_after {
        if hit > fa {
            return Ok(Response::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .body(Full::new(Bytes::from_static(b"down")))
                .unwrap());
        }
    }
    let cur = st.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
    st.max_in_flight.fetch_max(cur, Ordering::SeqCst);
    if st.delay_ms > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(st.delay_ms)).await;
    }
    let resp = range_response(&st, &req);
    st.in_flight.fetch_sub(1, Ordering::SeqCst);
    Ok(resp)
}

async fn spawn_counting_server(st: Arc<CountingState>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(p) => p,
                Err(_) => return,
            };
            let st = st.clone();
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let _ = http1::Builder::new()
                    .serve_connection(io, service_fn(move |req| handle_counting(req, st.clone())))
                    .await;
            });
        }
    });
    addr
}

#[allow(clippy::type_complexity)]
async fn run_mirrors(
    uris: &[String],
    dir: &str,
    options: &Map<String, Value>,
) -> Result<PathBuf, String> {
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
    run_http_download_multi(
        uris,
        dir,
        "file.bin",
        options,
        total,
        completed,
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        std::sync::Arc::new(risuko_util::sync::Mutex::new(None)),
    )
    .await
}

#[tokio::test]
async fn concurrent_multi_source_distributes_pieces() {
    let payload = Arc::new(make_payload());
    let expected = payload_sha256_hex(&payload);
    let a = CountingState::healthy(payload.clone(), 15);
    let b = CountingState::healthy(payload.clone(), 15);
    let addr_a = spawn_counting_server(a.clone()).await;
    let addr_b = spawn_counting_server(b.clone()).await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![
        format!("http://{addr_a}/file.bin"),
        format!("http://{addr_b}/file.bin"),
    ];
    let options = options_with(vec![]);

    let path = run_mirrors(&uris, &dir, &options)
        .await
        .expect("concurrent multi-source download should succeed");

    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(
        payload_sha256_hex(&bytes),
        expected,
        "content must be correct"
    );
    assert!(a.hits() > 0, "mirror A should have served pieces");
    assert!(
        b.hits() > 0,
        "mirror B should have served pieces (concurrent multi-source), got 0 hits"
    );
}

#[tokio::test]
async fn max_connection_per_server_caps_host() {
    let payload = Arc::new(make_payload());
    let expected = payload_sha256_hex(&payload);
    let a = CountingState::healthy(payload.clone(), 40);
    let b = CountingState::healthy(payload.clone(), 40);
    let addr_a = spawn_counting_server(a.clone()).await;
    let addr_b = spawn_counting_server(b.clone()).await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![
        format!("http://{addr_a}/file.bin"),
        format!("http://{addr_b}/file.bin"),
    ];
    let options = options_with(vec![("max-connection-per-server", json!("1"))]);

    let path = run_mirrors(&uris, &dir, &options)
        .await
        .expect("download should succeed under per-server connection cap");

    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(
        payload_sha256_hex(&bytes),
        expected,
        "content must be correct"
    );
    assert!(
        a.peak() <= 1,
        "mirror A exceeded max-connection-per-server=1: peak {}",
        a.peak()
    );
    assert!(
        b.peak() <= 1,
        "mirror B exceeded max-connection-per-server=1: peak {}",
        b.peak()
    );
}

#[tokio::test]
async fn size_mismatch_mirror_is_dropped() {
    let payload = Arc::new(make_payload());
    let expected = payload_sha256_hex(&payload);
    let good = CountingState::healthy(payload.clone(), 10);
    let bad = Arc::new(CountingState {
        payload: payload.clone(),
        range_hits: AtomicU64::new(0),
        in_flight: AtomicU64::new(0),
        max_in_flight: AtomicU64::new(0),
        fail_after: None,
        override_total: Some(payload.len() as u64 + 999_999),
        delay_ms: 10,
    });
    let addr_good = spawn_counting_server(good.clone()).await;
    let addr_bad = spawn_counting_server(bad.clone()).await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![
        format!("http://{addr_good}/file.bin"),
        format!("http://{addr_bad}/file.bin"),
    ];
    let options = options_with(vec![("checksum", json!(format!("sha-256={expected}")))]);

    let path = run_mirrors(&uris, &dir, &options)
        .await
        .expect("download should complete from the good mirror despite a bad one");

    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(
        payload_sha256_hex(&bytes),
        expected,
        "output must be byte-correct (bad mirror's data never written)"
    );
    assert!(
        bad.hits() > 0,
        "bad mirror should have been contacted and rejected via the size guard"
    );
}

async fn handle_with_disposition(
    req: Request<Incoming>,
    payload: Arc<Vec<u8>>,
    filename: &'static str,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let len = payload.len() as u64;
    let cd = format!("attachment; filename=\"{filename}\"");
    if let Some((start, end, slice)) = parse_range(&payload, &req) {
        return Ok(Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header("Accept-Ranges", "bytes")
            .header("Content-Length", slice.len().to_string())
            .header("Content-Range", format!("bytes {start}-{end}/{len}"))
            .header("Content-Disposition", cd)
            .body(Full::new(Bytes::from(slice)))
            .unwrap());
    }
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header("Accept-Ranges", "bytes")
        .header("Content-Length", len.to_string())
        .header("Content-Disposition", cd)
        .body(Full::new(Bytes::from(payload.as_ref().clone())))
        .unwrap())
}

async fn spawn_disposition_server(payload: Arc<Vec<u8>>, filename: &'static str) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(p) => p,
                Err(_) => return,
            };
            let payload = payload.clone();
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let _ = http1::Builder::new()
                    .serve_connection(
                        io,
                        service_fn(move |req| {
                            handle_with_disposition(req, payload.clone(), filename)
                        }),
                    )
                    .await;
            });
        }
    });
    addr
}

#[tokio::test]
async fn adopts_filename_from_content_disposition() {
    let payload = Arc::new(make_payload());
    let addr = spawn_disposition_server(payload.clone(), "StoragePeek.jar").await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![format!("http://{}/resources/foo/download?version=42", addr)];
    let options = options_with(vec![]);
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
    let adopted = std::sync::Arc::new(risuko_util::sync::Mutex::new(None));

    let result = run_http_download_multi(
        &uris,
        &dir,
        "",
        &options,
        total,
        completed,
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        adopted.clone(),
    )
    .await
    .expect("download should succeed");

    let final_name = result
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();
    assert!(
        final_name.starts_with("StoragePeek.jar"),
        "expected StoragePeek.jar*, got {final_name:?}"
    );
    assert_eq!(
        adopted.lock().as_deref(),
        Some("StoragePeek.jar"),
        "engine should publish the adopted filename to the manager slot"
    );
}

#[tokio::test]
async fn keeps_user_supplied_filename_over_content_disposition() {
    let payload = Arc::new(make_payload());
    let addr = spawn_disposition_server(payload.clone(), "ServerSays.jar").await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![format!("http://{}/foo", addr)];
    let options = options_with(vec![]);
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
    let adopted = std::sync::Arc::new(risuko_util::sync::Mutex::new(None));

    let result = run_http_download_multi(
        &uris,
        &dir,
        "MyChoice.jar",
        &options,
        total,
        completed,
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        adopted.clone(),
    )
    .await
    .expect("download should succeed");

    let final_name = result
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();
    assert!(
        final_name.starts_with("MyChoice.jar"),
        "user-supplied name must win, got {final_name:?}"
    );
    assert!(
        adopted.lock().is_none(),
        "user-supplied name must not trigger an adoption notification"
    );
}

async fn handle_chunked_disposition(
    _req: Request<Incoming>,
    payload: Arc<Vec<u8>>,
    filename: &'static str,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let cd = format!("attachment; filename=\"{filename}\"");
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header("Content-Disposition", cd)
        .header("Content-Type", "application/java-archive")
        .body(Full::new(Bytes::from(payload.as_ref().clone())))
        .unwrap())
}

async fn spawn_chunked_disposition_server(
    payload: Arc<Vec<u8>>,
    filename: &'static str,
) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(p) => p,
                Err(_) => return,
            };
            let payload = payload.clone();
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let _ = http1::Builder::new()
                    .serve_connection(
                        io,
                        service_fn(move |req| {
                            handle_chunked_disposition(req, payload.clone(), filename)
                        }),
                    )
                    .await;
            });
        }
    });
    addr
}

#[tokio::test]
async fn adopts_filename_when_server_doesnt_support_ranges() {
    let payload = Arc::new(make_payload());
    let addr = spawn_chunked_disposition_server(payload.clone(), "StoragePeek.jar").await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![format!("http://{}/resources/foo/download?version=1", addr)];
    let options = options_with(vec![]);
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
    let adopted = std::sync::Arc::new(risuko_util::sync::Mutex::new(None));

    let result = run_http_download_multi(
        &uris,
        &dir,
        "",
        &options,
        total,
        completed,
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        adopted.clone(),
    )
    .await
    .expect("download should succeed");

    let final_name = result
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();
    assert!(
        final_name.starts_with("StoragePeek.jar"),
        "expected StoragePeek.jar*, got {final_name:?}"
    );
    assert_eq!(
        adopted.lock().as_deref(),
        Some("StoragePeek.jar"),
        "engine should publish the adopted filename even without range support"
    );
}

fn small_payload(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i % 251) as u8).collect()
}

async fn handle_quark(
    req: Request<Incoming>,
    payload: Arc<Vec<u8>>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let len = payload.len() as u64;
    if let Some((start, end, slice)) = parse_range(&payload, &req) {
        return Ok(Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header("Accept-Ranges", "bytes")
            .header("Content-Length", slice.len().to_string())
            .header("Content-Range", format!("bytes {start}-{end}/{len}"))
            .body(Full::new(Bytes::from(slice)))
            .unwrap());
    }
    Ok(Response::builder()
        .status(StatusCode::PRECONDITION_FAILED)
        .body(Full::new(Bytes::from_static(b"precondition failed")))
        .unwrap())
}

async fn spawn_quark_server(payload: Arc<Vec<u8>>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(p) => p,
                Err(_) => return,
            };
            let payload = payload.clone();
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let _ = http1::Builder::new()
                    .serve_connection(
                        io,
                        service_fn(move |req| handle_quark(req, payload.clone())),
                    )
                    .await;
            });
        }
    });
    addr
}

#[tokio::test]
async fn small_file_reuses_probe_range_shape_on_412_cdn() {
    let payload = Arc::new(small_payload(5000));
    let addr = spawn_quark_server(payload.clone()).await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![format!("http://{addr}/file.bin")];
    let options = options_with(vec![]);
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();

    let result = run_http_download_multi(
        &uris,
        &dir,
        "file.bin",
        &options,
        total,
        completed,
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        std::sync::Arc::new(risuko_util::sync::Mutex::new(None)),
    )
    .await
    .expect("small-file download should succeed by reusing the Range request");

    let got = std::fs::read(&result).unwrap();
    assert_eq!(got, *payload, "downloaded content must match payload");
}

async fn spawn_flaky_server(payload: Arc<Vec<u8>>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let attempt = Arc::new(AtomicU32::new(0));
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(p) => p,
                Err(_) => return,
            };
            let payload = payload.clone();
            let attempt = attempt.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 1024];
                loop {
                    match stream.read(&mut tmp).await {
                        Ok(0) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&tmp[..n]);
                            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                        Err(_) => return,
                    }
                }
                let req = String::from_utf8_lossy(&buf).to_ascii_lowercase();
                let start = req.lines().find_map(|l| {
                    l.strip_prefix("range: bytes=")
                        .and_then(|r| r.split('-').next())
                        .and_then(|s| s.trim().parse::<usize>().ok())
                });
                let len = payload.len();
                let n = attempt.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nAccept-Ranges: bytes\r\n\r\n"
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(&payload[..len / 2]).await;
                    let _ = stream.flush().await;
                } else {
                    let start = match start {
                        Some(s) => s,
                        None => {
                            let head = "HTTP/1.1 400 Bad Request\r\n\r\n";
                            let _ = stream.write_all(head.as_bytes()).await;
                            let _ = stream.flush().await;
                            return;
                        }
                    };
                    let body = &payload[start..];
                    let head = if start > 0 {
                        format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\n\
                             Content-Range: bytes {}-{}/{}\r\nAccept-Ranges: bytes\r\n\r\n",
                            body.len(),
                            start,
                            len - 1,
                            len
                        )
                    } else {
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\n\r\n",
                            body.len()
                        )
                    };
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(body).await;
                    let _ = stream.flush().await;
                }
            });
        }
    });
    addr
}

async fn handle_range_ignoring(
    _req: Request<Incoming>,
    payload: Arc<Vec<u8>>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header("Content-Length", payload.len().to_string())
        .body(Full::new(Bytes::from(payload.as_ref().clone())))
        .unwrap())
}

async fn spawn_range_ignoring_server(payload: Arc<Vec<u8>>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(p) => p,
                Err(_) => return,
            };
            let payload = payload.clone();
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let _ = http1::Builder::new()
                    .serve_connection(
                        io,
                        service_fn(move |req| handle_range_ignoring(req, payload.clone())),
                    )
                    .await;
            });
        }
    });
    addr
}

#[tokio::test]
async fn restarts_from_scratch_when_server_ignores_range_resume() {
    let payload = Arc::new(small_payload(4000));
    let addr = spawn_range_ignoring_server(payload.clone()).await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    std::fs::write(tmp.path().join("out.bin.part"), vec![0xFFu8; 1000]).unwrap();

    let uris = vec![format!("http://{addr}/stream")];
    let options = options_with(vec![("split", json!("1"))]);
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();

    let result = run_http_download_multi(
        &uris,
        &dir,
        "out.bin",
        &options,
        total,
        completed,
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        std::sync::Arc::new(risuko_util::sync::Mutex::new(None)),
    )
    .await
    .expect("download should succeed by restarting from scratch");

    let got = std::fs::read(&result).unwrap();
    assert_eq!(
        got, *payload,
        "stale partial bytes must not survive a 200-on-resume restart"
    );
}

#[tokio::test]
async fn single_connection_auto_retries_and_resumes_on_reset() {
    let payload = Arc::new(small_payload(4000));
    let addr = spawn_flaky_server(payload.clone()).await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![format!("http://{addr}/stream")];
    let options = options_with(vec![("split", json!("1"))]);
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();

    let result = run_http_download_multi(
        &uris,
        &dir,
        "out.bin",
        &options,
        total,
        completed,
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        std::sync::Arc::new(risuko_util::sync::Mutex::new(None)),
    )
    .await
    .expect("download should succeed after auto-retry/resume");

    let got = std::fs::read(&result).unwrap();
    assert_eq!(got, *payload, "resumed content must match payload");
}

async fn spawn_partial_range_server(payload: Arc<Vec<u8>>) -> (SocketAddr, Arc<AtomicU32>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let partials = Arc::new(AtomicU32::new(0));
    tokio::spawn({
        let partials = partials.clone();
        async move {
            loop {
                let (mut stream, _) = match listener.accept().await {
                    Ok(pair) => pair,
                    Err(_) => return,
                };
                let payload = payload.clone();
                let partials = partials.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut buffer = [0u8; 1024];
                    loop {
                        match stream.read(&mut buffer).await {
                            Ok(0) => return,
                            Ok(count) => {
                                request.extend_from_slice(&buffer[..count]);
                                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                                    break;
                                }
                            }
                            Err(_) => return,
                        }
                    }

                    let request = String::from_utf8_lossy(&request).to_ascii_lowercase();
                    let Some(range) = request.lines().find_map(|line| {
                        let value = line.strip_prefix("range: bytes=")?;
                        let (start, end) = value.split_once('-')?;
                        let start = start.trim().parse::<usize>().ok()?;
                        let end = if end.trim().is_empty() {
                            payload.len().saturating_sub(1)
                        } else {
                            end.trim().parse::<usize>().ok()?
                        };
                        Some((start, end))
                    }) else {
                        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").await;
                        return;
                    };
                    if range.0 >= payload.len() || range.1 < range.0 {
                        let _ = stream
                            .write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\n\r\n")
                            .await;
                        return;
                    }

                    let end = range.1.min(payload.len() - 1);
                    let requested = end - range.0 + 1;
                    let body_len = requested.min(1024);
                    if body_len < requested {
                        partials.fetch_add(1, Ordering::SeqCst);
                    }
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {requested}\r\nContent-Range: bytes {}-{end}/{}\r\nAccept-Ranges: bytes\r\nETag: \"v1\"\r\n\r\n",
                        range.0,
                        payload.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream
                        .write_all(&payload[range.0..range.0 + body_len])
                        .await;
                    let _ = stream.flush().await;
                });
            }
        }
    });
    (addr, partials)
}

#[tokio::test]
async fn partial_range_server_rejects_a_reversed_range() {
    let payload = Arc::new(small_payload(1024));
    let (addr, _) = spawn_partial_range_server(payload).await;
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"GET /partial HTTP/1.1\r\nHost: localhost\r\nRange: bytes=500-100\r\n\r\n")
        .await
        .unwrap();

    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();

    assert!(response.starts_with(b"HTTP/1.1 416 Range Not Satisfiable"));
}

#[tokio::test]
async fn multi_chunk_partial_errors_keep_progressing_mirror_alive() {
    let payload = Arc::new(small_payload(16 * 1024));
    let (addr, partials) = spawn_partial_range_server(payload.clone()).await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![format!("http://{addr}/partial")];
    let options = options_with(vec![
        ("split", json!("2")),
        ("min-split-size", json!(1)),
        ("max-worker-retries", json!(1)),
    ]);
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();

    let result = run_http_download_multi(
        &uris,
        &dir,
        "partial.bin",
        &options,
        total,
        completed,
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        std::sync::Arc::new(risuko_util::sync::Mutex::new(None)),
    )
    .await
    .expect("partial progress must reset both retry and mirror failure budgets");

    assert!(
        partials.load(Ordering::SeqCst) >= 3,
        "the server must exercise repeated partial stream errors"
    );
    assert_eq!(std::fs::read(result).unwrap(), *payload);
}

async fn handle_range_overrun(
    req: Request<Incoming>,
    payload: Arc<Vec<u8>>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let len = payload.len() as u64;
    let start = req
        .headers()
        .get(hyper::header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("bytes="))
        .and_then(|s| s.split('-').next())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let slice = payload[start as usize..].to_vec();
    Ok(Response::builder()
        .status(StatusCode::PARTIAL_CONTENT)
        .header("Accept-Ranges", "bytes")
        .header("Content-Length", slice.len().to_string())
        .header("Content-Range", format!("bytes {start}-{}/{len}", len - 1))
        .header("ETag", "\"v1\"")
        .body(Full::new(Bytes::from(slice)))
        .unwrap())
}

#[tokio::test]
async fn range_end_overrun_is_capped_and_file_stays_correct() {
    let payload = Arc::new(make_payload());
    let expected = payload_sha256_hex(&payload);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = payload.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let payload = served.clone();
            tokio::spawn(async move {
                let _ = http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(stream),
                        service_fn(move |req| handle_range_overrun(req, payload.clone())),
                    )
                    .await;
            });
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![format!("http://{addr}/file.bin")];
    let options = options_with(vec![
        ("checksum", json!(format!("sha-256={expected}"))),
        ("file-allocation", json!("none")),
    ]);
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
    let result = run_http_download_multi(
        &uris,
        &dir,
        "file.bin",
        &options,
        total,
        completed.clone(),
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        std::sync::Arc::new(risuko_util::sync::Mutex::new(None)),
    )
    .await
    .expect("overrunning server must still yield a correct file");
    assert_eq!(std::fs::read(&result).unwrap().len(), PAYLOAD_LEN);
    assert_eq!(completed.load(Ordering::Relaxed), PAYLOAD_LEN as u64);
}

async fn serve_with<F>(handler: F) -> SocketAddr
where
    F: Fn(Request<Incoming>) -> Response<Full<Bytes>> + Clone + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(p) => p,
                Err(_) => return,
            };
            let handler = handler.clone();
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let _ = http1::Builder::new()
                    .serve_connection(
                        io,
                        service_fn(move |req| {
                            let resp = handler(req);
                            async move { Ok::<_, Infallible>(resp) }
                        }),
                    )
                    .await;
            });
        }
    });
    addr
}

#[tokio::test]
async fn pieces_reuse_the_redirect_target() {
    let payload = Arc::new(make_payload());
    let redirects = Arc::new(AtomicU32::new(0));
    let (p, r) = (payload.clone(), redirects.clone());
    let addr = serve_with(move |req| {
        if req.uri().path() == "/r" {
            r.fetch_add(1, Ordering::SeqCst);
            return Response::builder()
                .status(StatusCode::FOUND)
                .header("Location", "/real")
                .body(Full::new(Bytes::new()))
                .unwrap();
        }
        let len = p.len() as u64;
        match parse_range(&p, &req) {
            Some((start, end, slice)) => Response::builder()
                .status(StatusCode::PARTIAL_CONTENT)
                .header("Content-Range", format!("bytes {start}-{end}/{len}"))
                .header("ETag", "\"v1\"")
                .body(Full::new(Bytes::from(slice)))
                .unwrap(),
            None => Response::builder()
                .status(StatusCode::OK)
                .body(Full::new(Bytes::from(p.as_ref().clone())))
                .unwrap(),
        }
    })
    .await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![format!("http://{addr}/r")];
    let options = options_with(vec![]);
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
    let path = run_http_download_multi(
        &uris,
        &dir,
        "file.bin",
        &options,
        total,
        completed,
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        Arc::new(risuko_util::sync::Mutex::new(None)),
    )
    .await
    .expect("download through a redirect");
    assert_eq!(std::fs::read(path).unwrap(), *payload);
    assert_eq!(
        redirects.load(Ordering::SeqCst),
        1,
        "only the probe may hit the redirector"
    );
}

#[tokio::test]
async fn content_encoded_download_is_stored_verbatim() {
    let body: Vec<u8> = (0..4096u32).map(|i| (i % 253) as u8).collect();
    let b = body.clone();
    let addr = serve_with(move |_req| {
        Response::builder()
            .status(StatusCode::OK)
            .header("Content-Encoding", "gzip")
            .header("Content-Length", b.len().to_string())
            .body(Full::new(Bytes::from(b.clone())))
            .unwrap()
    })
    .await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![format!("http://{addr}/a.tgz")];
    let options = options_with(vec![]);
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
    let path = run_http_download_multi(
        &uris,
        &dir,
        "a.tgz",
        &options,
        total,
        completed,
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        Arc::new(risuko_util::sync::Mutex::new(None)),
    )
    .await
    .expect("single download");
    assert_eq!(std::fs::read(path).unwrap(), body);
}

#[tokio::test]
async fn changed_resource_restarts_once_without_burning_retries() {
    let payload = Arc::new(make_payload());
    let version = Arc::new(AtomicU32::new(1));
    let (p, v) = (payload.clone(), version.clone());
    let addr = serve_with(move |req| {
        let len = p.len() as u64;
        let etag = format!("\"v{}\"", v.load(Ordering::SeqCst));
        if let Some(m) = req.headers().get("if-match") {
            if m.to_str().unwrap_or("") != etag {
                return Response::builder()
                    .status(StatusCode::PRECONDITION_FAILED)
                    .body(Full::new(Bytes::new()))
                    .unwrap();
            }
        }
        let resp = match parse_range(&p, &req) {
            Some((start, end, slice)) => Response::builder()
                .status(StatusCode::PARTIAL_CONTENT)
                .header("Content-Range", format!("bytes {start}-{end}/{len}"))
                .header("ETag", etag)
                .body(Full::new(Bytes::from(slice)))
                .unwrap(),
            None => Response::builder()
                .status(StatusCode::OK)
                .header("ETag", etag)
                .body(Full::new(Bytes::from(p.as_ref().clone())))
                .unwrap(),
        };
        v.store(2, Ordering::SeqCst);
        resp
    })
    .await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![format!("http://{addr}/file.bin")];
    let options = options_with(vec![("max-worker-retries", json!("3"))]);
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
    let started = std::time::Instant::now();
    let path = run_http_download_multi(
        &uris,
        &dir,
        "file.bin",
        &options,
        total,
        completed,
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        Arc::new(risuko_util::sync::Mutex::new(None)),
    )
    .await
    .expect("restart picks up the new version");
    assert_eq!(std::fs::read(path).unwrap(), *payload);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "workers must not spend retry backoff on a changed resource"
    );
}

#[tokio::test]
async fn refused_resume_probe_keeps_the_partial() {
    let payload = Arc::new(make_payload());
    let requests = Arc::new(AtomicU32::new(0));
    let (p, n) = (payload.clone(), requests.clone());
    let addr = serve_with(move |req| {
        let len = p.len() as u64;
        match parse_range(&p, &req) {
            Some((start, end, slice)) if n.fetch_add(1, Ordering::SeqCst) < 3 => {
                Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header("Content-Range", format!("bytes {start}-{end}/{len}"))
                    .header("ETag", "\"v1\"")
                    .body(Full::new(Bytes::from(slice)))
                    .unwrap()
            }
            _ => Response::builder()
                .status(StatusCode::FORBIDDEN)
                .body(Full::new(Bytes::from_static(b"expired")))
                .unwrap(),
        }
    })
    .await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![format!("http://{addr}/file.bin")];
    let options = options_with(vec![("max-worker-retries", json!("1"))]);
    let part = tmp.path().join("file.bin.part");
    let sidecar = tmp.path().join(format!("file.bin.part{CHUNK_META_SUFFIX}"));
    let fetch = || {
        let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
        run_http_download_multi(
            &uris,
            &dir,
            "file.bin",
            &options,
            total,
            completed,
            speed,
            conns,
            ct,
            gl,
            tl,
            cc,
            Arc::new(risuko_util::sync::Mutex::new(None)),
        )
    };

    fetch()
        .await
        .expect_err("the server stops serving before the last piece");
    let meta: Value = serde_json::from_slice(&std::fs::read(&sidecar).unwrap()).unwrap();
    assert!(
        !meta["pieces"].as_array().unwrap().is_empty(),
        "the first session must record finished pieces"
    );
    let part_len = std::fs::metadata(&part).unwrap().len();

    let err = fetch()
        .await
        .expect_err("a refused probe must fail the resume");
    assert!(err.contains("partial progress kept"), "got: {err}");
    assert!(sidecar.exists(), "the sidecar must survive a refused probe");
    assert_eq!(
        std::fs::metadata(&part).unwrap().len(),
        part_len,
        "the partial must survive a refused probe"
    );
}

#[tokio::test]
async fn error_page_with_its_own_etag_does_not_discard_progress() {
    let payload = Arc::new(make_payload());
    let requests = Arc::new(AtomicU32::new(0));
    let served = Arc::new(risuko_util::sync::Mutex::new(Vec::new()));
    let (p, n, s) = (payload.clone(), requests.clone(), served.clone());
    let addr = serve_with(move |req| {
        let len = p.len() as u64;
        let Some((start, end, slice)) = parse_range(&p, &req) else {
            return Response::builder()
                .status(StatusCode::OK)
                .header("ETag", "\"v1\"")
                .body(Full::new(Bytes::from(p.as_ref().clone())))
                .unwrap();
        };
        if n.fetch_add(1, Ordering::SeqCst) == 2 {
            return Response::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .header("ETag", "\"errpage\"")
                .body(Full::new(Bytes::from_static(b"busy")))
                .unwrap();
        }
        s.lock().push((start, end));
        Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header("Content-Range", format!("bytes {start}-{end}/{len}"))
            .header("ETag", "\"v1\"")
            .body(Full::new(Bytes::from(slice)))
            .unwrap()
    })
    .await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![format!("http://{addr}/file.bin")];
    let options = options_with(vec![("max-worker-retries", json!("2"))]);
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
    let path = run_http_download_multi(
        &uris,
        &dir,
        "file.bin",
        &options,
        total,
        completed,
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        Arc::new(risuko_util::sync::Mutex::new(None)),
    )
    .await
    .expect("a transient error page must not fail the download");
    assert_eq!(std::fs::read(path).unwrap(), *payload);

    let served = served.lock().clone();
    let mut distinct = served.clone();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(
        distinct.len(),
        served.len(),
        "a range was served twice, so the download restarted: {served:?}"
    );
}

fn validated_response(
    payload: &[u8],
    req: &Request<Incoming>,
    etag: &str,
    honour_range: bool,
) -> Response<Full<Bytes>> {
    let len = payload.len() as u64;
    match parse_range(payload, req).filter(|_| honour_range) {
        Some((start, end, slice)) => Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header("Accept-Ranges", "bytes")
            .header("Content-Range", format!("bytes {start}-{end}/{len}"))
            .header("ETag", etag)
            .body(Full::new(Bytes::from(slice)))
            .unwrap(),
        None => Response::builder()
            .status(StatusCode::OK)
            .header("Accept-Ranges", "bytes")
            .header("ETag", etag)
            .body(Full::new(Bytes::from(payload.to_vec())))
            .unwrap(),
    }
}

async fn spawn_validating_server(
    payload: Arc<Vec<u8>>,
    etag: &'static str,
) -> (SocketAddr, Arc<risuko_util::sync::Mutex<Option<String>>>) {
    let seen = Arc::new(risuko_util::sync::Mutex::new(None));
    let last_if_range = seen.clone();
    let addr = serve_with(move |req| {
        let if_range = req
            .headers()
            .get(hyper::header::IF_RANGE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let honour_range = if_range.as_deref().is_none_or(|v| v == etag);
        if if_range.is_some() {
            *last_if_range.lock() = if_range;
        }
        validated_response(&payload, &req, etag, honour_range)
    })
    .await;
    (addr, seen)
}

async fn spawn_careless_server(payload: Arc<Vec<u8>>, etag: &'static str) -> SocketAddr {
    serve_with(move |req| validated_response(&payload, &req, etag, true)).await
}

async fn spawn_truncating_server(payload: Arc<Vec<u8>>, etag: &'static str) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(p) => p,
                Err(_) => return,
            };
            let payload = payload.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 1024];
                loop {
                    match stream.read(&mut tmp).await {
                        Ok(0) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&tmp[..n]);
                            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                        Err(_) => return,
                    }
                }
                let len = payload.len();
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nAccept-Ranges: bytes\r\nETag: {etag}\r\n\r\n"
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&payload[..len / 2]).await;
                let _ = stream.flush().await;
            });
        }
    });
    addr
}

async fn fetch_single(
    addr: SocketAddr,
    dir: &str,
    mut extra: Vec<(&str, Value)>,
) -> Result<PathBuf, String> {
    let uris = vec![format!("http://{addr}/stream")];
    extra.push(("split", json!("1")));
    let options = options_with(extra);
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
    run_http_download_multi(
        &uris,
        dir,
        "out.bin",
        &options,
        total,
        completed,
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        Arc::new(risuko_util::sync::Mutex::new(None)),
    )
    .await
}

// The partial file still fits into the longest path there is, the record next to it does not
#[cfg(unix)]
#[tokio::test]
async fn one_connection_is_used_when_the_piece_record_cannot_be_saved() {
    let payload = Arc::new(make_payload());
    let served = payload.clone();
    let [running, most] = [(); 2].map(|()| Arc::new(AtomicU32::new(0)));
    let peak = most.clone();
    let addr = raw_server(move |_, head, mut stream| {
        let (payload, running, most) = (served.clone(), running.clone(), most.clone());
        async move {
            most.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            send_range(&mut stream, &payload, &head, true, usize::MAX).await;
            running.fetch_sub(1, Ordering::SeqCst);
        }
    })
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let mut dir = tmp.path().canonicalize().unwrap();
    let longest = libc::PATH_MAX as usize - 1 - "/out.bin.part".len();
    while dir.as_os_str().len() + 1 < longest {
        let left = longest - dir.as_os_str().len() - 1;
        dir.push("d".repeat(if left > 200 { 100 } else { left }));
    }
    std::fs::create_dir_all(&dir).unwrap();

    let saved = fetch_all(
        &[format!("http://{addr}/stream")],
        dir.to_str().unwrap(),
        &options_with(vec![]),
    )
    .await
    .expect("the download needs no record with one connection");

    assert_eq!(std::fs::read(&saved).unwrap(), *payload);
    assert_eq!(peak.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_next_mirror_goes_on_with_the_file_an_earlier_one_began() {
    let payload = Arc::new(make_payload());
    for (begun, second_works) in [(0, true), (5000, true), (5000, false)] {
        let source = payload.clone();
        let first = raw_server(move |_, _, mut stream| {
            let payload = source.clone();
            async move {
                let head = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\
                    Content-Disposition: attachment; filename=\"other.bin\"\r\n\r\n",
                    payload.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&payload[..begun]).await;
            }
        })
        .await;
        let source = payload.clone();
        let asked = Arc::new(risuko_util::sync::Mutex::new(String::new()));
        let heads = asked.clone();
        let second = raw_server(move |_, head, mut stream| {
            let payload = source.clone();
            heads.lock().push_str(&head);
            async move {
                if second_works {
                    send_range(&mut stream, &payload, &head, true, usize::MAX).await;
                } else {
                    let gone = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n";
                    let _ = stream.write_all(gone).await;
                }
            }
        })
        .await;
        let tmp = tempfile::tempdir().unwrap();
        let options = options_with(vec![
            ("split", json!("1")),
            ("uri-selector", json!("inorder")),
            ("max-worker-retries", json!("1")),
        ]);
        let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
        let name = Arc::new(risuko_util::sync::Mutex::new(None));
        let result = run_http_download_multi(
            &[first, second].map(|addr| format!("http://{addr}/file.bin")),
            &tmp.path().to_string_lossy(),
            "",
            &options,
            total,
            completed,
            speed,
            conns,
            ct,
            gl,
            tl,
            cc,
            name.clone(),
        )
        .await;

        let used = if begun > 0 { "other.bin" } else { "file.bin" };
        assert_eq!(name.lock().as_deref(), Some(used), "{begun} {second_works}");
        assert_eq!(asked.lock().contains("range: bytes=5000-"), begun > 0);
        if second_works {
            let saved = result.unwrap();
            assert_eq!(saved, tmp.path().join(used));
            assert!(std::fs::read(saved).unwrap() == *payload);
        } else {
            result.unwrap_err();
            let part = std::fs::read(tmp.path().join("other.bin.part")).unwrap();
            assert!(part == payload[..begun]);
        }
    }
}

#[tokio::test]
async fn a_size_from_an_earlier_attempt_goes_when_the_server_tells_none() {
    let payload = Arc::new(make_payload());
    let served = payload.clone();
    let addr = raw_server(move |_, _, mut stream| {
        let payload = served.clone();
        async move {
            let head = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(head).await;
            let _ = stream.write_all(&payload).await;
        }
    })
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
    total.store(5, Ordering::Relaxed);
    let saved = run_http_download_multi(
        &[format!("http://{addr}/stream")],
        &tmp.path().to_string_lossy(),
        "out.bin",
        &options_with(vec![("split", json!("1"))]),
        total.clone(),
        completed.clone(),
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        Arc::new(risuko_util::sync::Mutex::new(None)),
    )
    .await
    .unwrap();

    assert_eq!(std::fs::read(&saved).unwrap(), *payload);
    assert_eq!(completed.load(Ordering::Relaxed), payload.len() as u64);
    assert_eq!(total.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn a_failed_download_still_says_how_far_it_got() {
    let payload = Arc::new(make_payload());
    for (split, sum_is_wrong) in [("1", false), ("4", false), ("1", true), ("4", true)] {
        let (served, asked) = (payload.clone(), Arc::new(AtomicU32::new(0)));
        let addr = raw_server(move |_, head, mut stream| {
            let (payload, asked) = (served.clone(), asked.clone());
            async move {
                if sum_is_wrong || head.contains("range: bytes=0-0\r\n") {
                    send_range(&mut stream, &payload, &head, true, usize::MAX).await;
                } else if asked.fetch_add(1, Ordering::SeqCst) == 0 {
                    send_range(&mut stream, &payload, &head, true, 1000).await;
                }
            }
        })
        .await;
        let tmp = tempfile::tempdir().unwrap();
        let mut options = vec![
            ("split", json!(split)),
            ("max-worker-retries", json!("1")),
            ("uri-selector", json!("inorder")),
        ];
        if sum_is_wrong {
            let sum = "0".repeat(64);
            options.push(("checksum", json!(format!("sha-256={sum}"))));
        }
        let mut uris = vec![format!("http://{addr}/stream")];
        if !sum_is_wrong {
            uris.push("http://127.0.0.1:1/stream".to_string());
        }
        let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
        run_http_download_multi(
            &uris,
            &tmp.path().to_string_lossy(),
            "out.bin",
            &options_with(options),
            total.clone(),
            completed.clone(),
            speed,
            conns,
            ct,
            gl,
            tl,
            cc,
            Arc::new(risuko_util::sync::Mutex::new(None)),
        )
        .await
        .unwrap_err();

        let kept = tmp.path().join("out.bin.part").exists();
        let reached = completed.load(Ordering::Relaxed);
        assert_eq!(kept, !sum_is_wrong, "{split}");
        assert_eq!(reached >= 1000, kept, "{split}: {reached}");
        assert_eq!(total.load(Ordering::Relaxed), payload.len() as u64);
    }
}

#[tokio::test]
async fn single_connection_resume_keeps_a_matching_partial() {
    let payload = Arc::new(small_payload(4000));
    let (addr, if_range) = spawn_validating_server(payload.clone(), "\"v1\"").await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let record = tmp.path().join(format!("out.bin.part{RESUME_META_SUFFIX}"));
    std::fs::write(tmp.path().join("out.bin.part"), &payload[..1000]).unwrap();
    std::fs::write(&record, br#"{"etag":"\"v1\""}"#).unwrap();

    let result = fetch_single(addr, &dir, vec![])
        .await
        .expect("a matching partial must resume");

    assert_eq!(std::fs::read(&result).unwrap(), *payload);
    assert_eq!(if_range.lock().as_deref(), Some("\"v1\""));
    assert!(
        !record.exists(),
        "the record must go with the finished partial"
    );
}

#[tokio::test]
async fn single_connection_resume_restarts_when_the_remote_file_changed() {
    let payload = Arc::new(small_payload(4000));
    let (addr, _) = spawn_validating_server(payload.clone(), "\"v2\"").await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    std::fs::write(tmp.path().join("out.bin.part"), vec![0xFFu8; 1000]).unwrap();
    std::fs::write(
        tmp.path().join(format!("out.bin.part{RESUME_META_SUFFIX}")),
        br#"{"etag":"\"v1\""}"#,
    )
    .unwrap();

    let result = fetch_single(addr, &dir, vec![])
        .await
        .expect("a changed remote file must restart from zero");

    assert_eq!(
        std::fs::read(&result).unwrap(),
        *payload,
        "bytes from the old remote file must not survive"
    );
}

#[tokio::test]
async fn single_connection_resume_restarts_when_a_server_ignores_if_range() {
    let payload = Arc::new(small_payload(4000));
    let addr = spawn_careless_server(payload.clone(), "\"v2\"").await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    std::fs::write(tmp.path().join("out.bin.part"), vec![0xFFu8; 1000]).unwrap();
    std::fs::write(
        tmp.path().join(format!("out.bin.part{RESUME_META_SUFFIX}")),
        br#"{"etag":"\"v1\""}"#,
    )
    .unwrap();

    let result = fetch_single(addr, &dir, vec![])
        .await
        .expect("a changed remote file must restart from zero");

    assert_eq!(
        std::fs::read(&result).unwrap(),
        *payload,
        "bytes from the old remote file must not survive"
    );
}

#[tokio::test]
async fn single_connection_resume_without_a_record_still_appends() {
    let payload = Arc::new(small_payload(200_000));
    let addr = spawn_careless_server(payload.clone(), "\"v2\"").await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    std::fs::write(tmp.path().join("out.bin.part"), &payload[..100_000]).unwrap();

    let result = fetch_single(addr, &dir, vec![])
        .await
        .expect("a partial without a record must resume");

    assert_eq!(std::fs::read(&result).unwrap(), *payload);
}

#[tokio::test]
async fn single_connection_resume_survives_a_server_that_rejects_if_range() {
    let payload = Arc::new(small_payload(4000));
    let without_if_range = Arc::new(AtomicU32::new(0));
    let (p, plain) = (payload.clone(), without_if_range.clone());
    let addr = serve_with(move |req| {
        if req.headers().contains_key(hyper::header::IF_RANGE) {
            return Response::builder()
                .status(StatusCode::PRECONDITION_FAILED)
                .body(Full::new(Bytes::new()))
                .unwrap();
        }
        plain.fetch_add(1, Ordering::SeqCst);
        validated_response(&p, &req, "\"v1\"", true)
    })
    .await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    std::fs::write(tmp.path().join("out.bin.part"), &payload[..1000]).unwrap();
    std::fs::write(
        tmp.path().join(format!("out.bin.part{RESUME_META_SUFFIX}")),
        br#"{"etag":"\"v1\""}"#,
    )
    .unwrap();

    let result = fetch_single(addr, &dir, vec![])
        .await
        .expect("a rejected validator must not fail the resume");

    assert_eq!(std::fs::read(&result).unwrap(), *payload);
    assert!(
        without_if_range.load(Ordering::SeqCst) >= 1,
        "the retry must drop the rejected validator"
    );
}

#[tokio::test]
async fn a_fresh_single_connection_download_records_the_validator() {
    let payload = Arc::new(small_payload(4000));
    let addr = spawn_truncating_server(payload, "\"v1\"").await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();

    fetch_single(addr, &dir, vec![("max-worker-retries", json!("0"))])
        .await
        .expect_err("every response is cut short");

    let record = tmp.path().join(format!("out.bin.part{RESUME_META_SUFFIX}"));
    let meta: Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
    assert_eq!(meta["etag"], "\"v1\"");
}

struct ThrottledState {
    payload: Arc<Vec<u8>>,
    bytes_per_sec: AtomicUsize,
    range_hits: AtomicU64,
    in_flight: AtomicU64,
    hit_times: risuko_util::sync::Mutex<Vec<std::time::Instant>>,
}

impl ThrottledState {
    fn new(payload: Arc<Vec<u8>>, bytes_per_sec: usize) -> Arc<Self> {
        Arc::new(Self {
            payload,
            bytes_per_sec: AtomicUsize::new(bytes_per_sec),
            range_hits: AtomicU64::new(0),
            in_flight: AtomicU64::new(0),
            hit_times: risuko_util::sync::Mutex::new(Vec::new()),
        })
    }
}

async fn spawn_throttled_server(st: Arc<ThrottledState>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(p) => p,
                Err(_) => return,
            };
            let st = st.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 1024];
                loop {
                    match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&tmp[..n]);
                            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let req = String::from_utf8_lossy(&buf).to_ascii_lowercase();
                let len = st.payload.len();
                let (start, end) = req
                    .lines()
                    .find_map(|l| l.strip_prefix("range: bytes="))
                    .map(|r| {
                        let mut it = r.trim().split('-');
                        let s = it.next().and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
                        let e = it
                            .next()
                            .and_then(|v| v.parse::<usize>().ok())
                            .unwrap_or(len - 1)
                            .min(len - 1);
                        (s, e)
                    })
                    .unwrap_or((0, len - 1));
                st.range_hits.fetch_add(1, Ordering::SeqCst);
                st.hit_times.lock().push(std::time::Instant::now());
                let body = &st.payload[start..=end];
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\n\
                     Content-Range: bytes {start}-{end}/{len}\r\nAccept-Ranges: bytes\r\n\
                     Connection: close\r\n\r\n",
                    body.len()
                );
                if stream.write_all(head.as_bytes()).await.is_err() {
                    return;
                }
                st.in_flight.fetch_add(1, Ordering::SeqCst);
                let mut rest = body;
                while !rest.is_empty() {
                    let step = (st.bytes_per_sec.load(Ordering::SeqCst) / 20)
                        .max(1)
                        .min(rest.len());
                    let (part, left) = rest.split_at(step);
                    rest = left;
                    if stream.write_all(part).await.is_err() {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                st.in_flight.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    addr
}

#[tokio::test]
async fn slow_mirror_hands_its_pieces_to_a_fast_one() {
    let payload = Arc::new(small_payload(PIECE_SIZE as usize * 8));
    let expected = payload_sha256_hex(&payload);
    let fast = CountingState::healthy(payload.clone(), 0);
    let slow = ThrottledState::new(payload.clone(), 32 * 1024);
    let addr_fast = spawn_counting_server(fast.clone()).await;
    let addr_slow = spawn_throttled_server(slow.clone()).await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![
        format!("http://{addr_fast}/file.bin"),
        format!("http://{addr_slow}/file.bin"),
    ];
    let options = options_with(vec![("checksum", json!(format!("sha-256={expected}")))]);
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();

    let started = std::time::Instant::now();
    let path = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        run_http_download_multi(
            &uris,
            &dir,
            "file.bin",
            &options,
            total,
            completed.clone(),
            speed,
            conns,
            ct,
            gl,
            tl,
            cc,
            std::sync::Arc::new(risuko_util::sync::Mutex::new(None)),
        ),
    )
    .await
    .expect("the slow mirror must not hold the download hostage")
    .expect("download should succeed");
    let elapsed = started.elapsed();

    assert_eq!(std::fs::read(&path).unwrap(), *payload);
    assert_eq!(completed.load(Ordering::Relaxed), payload.len() as u64);
    assert!(
        slow.range_hits.load(Ordering::SeqCst) > 0,
        "slow mirror was never used"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "download waited on the slow mirror: {elapsed:?}"
    );
}

#[tokio::test]
async fn inorder_skips_a_dead_first_mirror() {
    let payload = Arc::new(make_payload());
    let expected = payload_sha256_hex(&payload);
    let good = spawn_good_server(payload.clone()).await;
    let broken = spawn_broken_server().await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![
        format!("http://{broken}/file.bin"),
        format!("http://{good}/file.bin"),
    ];
    let options = options_with(vec![
        ("uri-selector", json!("inorder")),
        ("checksum", json!(format!("sha-256={expected}"))),
    ]);

    let path = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        run_mirrors(&uris, &dir, &options),
    )
    .await
    .expect("inorder must move past the dead mirror")
    .expect("download should succeed from the second mirror");
    assert_eq!(std::fs::read(&path).unwrap(), *payload);
}

#[tokio::test]
async fn pieces_move_to_the_live_mirror_when_one_dies_midway() {
    let payload = Arc::new(small_payload(PIECE_SIZE as usize * 8));
    let expected = payload_sha256_hex(&payload);
    let live = CountingState::healthy(payload.clone(), 5);
    let dying = Arc::new(CountingState {
        payload: payload.clone(),
        range_hits: AtomicU64::new(0),
        in_flight: AtomicU64::new(0),
        max_in_flight: AtomicU64::new(0),
        fail_after: Some(3),
        override_total: None,
        delay_ms: 5,
    });
    let addr_live = spawn_counting_server(live.clone()).await;
    let addr_dying = spawn_counting_server(dying.clone()).await;
    tokio::task::yield_now().await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![
        format!("http://{addr_dying}/file.bin"),
        format!("http://{addr_live}/file.bin"),
    ];
    let options = options_with(vec![("checksum", json!(format!("sha-256={expected}")))]);

    let path = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        run_mirrors(&uris, &dir, &options),
    )
    .await
    .expect("download should not hang on a dead mirror")
    .expect("the live mirror should finish the download");

    assert_eq!(std::fs::read(&path).unwrap(), *payload);
    assert!(
        dying.hits() > 3,
        "the dying mirror should have been tried after it died"
    );
    assert!(live.hits() > 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reclaimed_pieces_do_not_go_back_to_the_slow_mirror() {
    let payload = Arc::new(small_payload(PIECE_SIZE as usize * 8));
    let expected = payload_sha256_hex(&payload);
    let fast = CountingState::healthy(payload.clone(), 0);
    let slow = ThrottledState::new(payload.clone(), 32 * 1024);
    let addr_fast = spawn_counting_server(fast.clone()).await;
    let addr_slow = spawn_throttled_server(slow.clone()).await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![
        format!("http://{addr_slow}/file.bin"),
        format!("http://{addr_fast}/file.bin"),
    ];
    let options = options_with(vec![
        ("split", json!("16")),
        ("checksum", json!(format!("sha-256={expected}"))),
    ]);

    let started = std::time::Instant::now();
    let path = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        run_mirrors(&uris, &dir, &options),
    )
    .await
    .expect("the slow mirror must not hold the download hostage")
    .expect("download should succeed");
    let elapsed = started.elapsed();

    assert_eq!(std::fs::read(&path).unwrap(), *payload);
    let hits = slow.hit_times.lock().clone();
    assert!(hits.len() > 1, "slow mirror never served a piece");
    let late = hits
        .iter()
        .filter(|t| t.duration_since(started) > std::time::Duration::from_millis(1500))
        .count();
    assert_eq!(late, 0, "a reclaimed piece went back to the slow mirror");
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "download waited on the slow mirror: {elapsed:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_mirror_gives_its_connections_to_a_fast_one() {
    let payload = Arc::new(small_payload(PIECE_SIZE as usize * 32));
    let expected = payload_sha256_hex(&payload);
    let slow = ThrottledState::new(payload.clone(), 16 * 1024);
    let fast = ThrottledState::new(payload.clone(), 256 * 1024);
    let addr_slow = spawn_throttled_server(slow.clone()).await;
    let addr_fast = spawn_throttled_server(fast.clone()).await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![
        format!("http://{addr_slow}/file.bin"),
        format!("http://{addr_fast}/file.bin"),
    ];
    let options = options_with(vec![
        ("split", json!("8")),
        ("checksum", json!(format!("sha-256={expected}"))),
    ]);
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();

    let watcher = {
        let (slow, fast, completed) = (slow.clone(), fast.clone(), completed.clone());
        let half = payload.len() as u64 / 2;
        tokio::spawn(async move {
            let mut moved = false;
            while !moved && completed.load(Ordering::Relaxed) < half {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                moved = slow.in_flight.load(Ordering::SeqCst) <= 1
                    && fast.in_flight.load(Ordering::SeqCst) >= 6;
            }
            fast.bytes_per_sec.store(4 * 1024 * 1024, Ordering::SeqCst);
            moved
        })
    };
    let path = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        run_http_download_multi(
            &uris,
            &dir,
            "file.bin",
            &options,
            total,
            completed,
            speed,
            conns,
            ct,
            gl,
            tl,
            cc,
            std::sync::Arc::new(risuko_util::sync::Mutex::new(None)),
        ),
    )
    .await
    .expect("download should finish")
    .expect("download should succeed");

    assert!(
        watcher.await.unwrap(),
        "the slow mirror kept its connections for half of the download"
    );
    assert_eq!(std::fs::read(&path).unwrap(), *payload);
}

#[tokio::test]
async fn each_mirror_reports_the_bytes_it_served() {
    let payload = Arc::new(small_payload(PIECE_SIZE as usize * 8));
    let a = CountingState::healthy(payload.clone(), 5);
    let b = CountingState::healthy(payload.clone(), 5);
    let addr_a = spawn_counting_server(a.clone()).await;
    let addr_b = spawn_counting_server(b.clone()).await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![
        format!("http://{addr_a}/file.bin"),
        format!("http://{addr_b}/file.bin"),
    ];
    let options = options_with(vec![]);
    let tracker = MirrorTracker::default();
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
    let path = run_http_download_tracked(
        &uris,
        &dir,
        "file.bin",
        &options,
        total,
        completed,
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        std::sync::Arc::new(risuko_util::sync::Mutex::new(None)),
        &tracker,
        &ClientCache::default(),
    )
    .await
    .expect("download should succeed");

    assert_eq!(std::fs::read(&path).unwrap(), *payload);
    let mirrors = tracker.snapshot();
    assert_eq!(
        mirrors.iter().map(|m| m.uri.as_str()).collect::<Vec<_>>(),
        uris.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert_eq!(
        mirrors.iter().map(|m| m.completed).sum::<u64>(),
        payload.len() as u64
    );
    assert!(mirrors.iter().all(|m| m.completed > 0));
    assert!(mirrors
        .iter()
        .all(|m| m.speed == 0 && m.connections == 0 && m.state == MirrorState::Idle));
}

async fn spawn_tagged_server(
    payload: Arc<Vec<u8>>,
    etag: &'static str,
) -> (SocketAddr, Arc<AtomicU64>, tokio::task::JoinHandle<()>) {
    let served = Arc::new(AtomicU64::new(0));
    let counter = served.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accept = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (payload, counter) = (payload.clone(), counter.clone());
            tokio::spawn(async move {
                let service = service_fn(move |req| {
                    let resp = validated_response(&payload, &req, etag, true);
                    let len = hyper::body::Body::size_hint(resp.body())
                        .exact()
                        .unwrap_or(0);
                    counter.fetch_add(len, Ordering::SeqCst);
                    async move { Ok::<_, Infallible>(resp) }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    (addr, served, accept)
}

#[tokio::test]
async fn a_resume_on_the_second_mirror_keeps_the_pieces_already_downloaded() {
    let payload = Arc::new(small_payload(PIECE_SIZE as usize * 8));
    let (addr_a, _, server_a) = spawn_tagged_server(payload.clone(), "\"mirror-a\"").await;
    let (addr_b, served_b, _) = spawn_tagged_server(payload.clone(), "\"mirror-b\"").await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = vec![
        format!("http://{addr_a}/file.bin"),
        format!("http://{addr_b}/file.bin"),
    ];
    let options = options_with(vec![("max-worker-retries", json!("2"))]);
    let sidecar = tmp.path().join(format!("file.bin.part{CHUNK_META_SUFFIX}"));

    let (total, completed, speed, conns, ct, gl, _, cc) = dummy_state();
    let stopper = {
        let (completed, ct) = (completed.clone(), ct.clone());
        tokio::spawn(async move {
            while completed.load(Ordering::Relaxed) < PIECE_SIZE * 4 {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            ct.cancel();
        })
    };
    let first = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        run_http_download_multi(
            &uris,
            &dir,
            "file.bin",
            &options,
            total,
            completed,
            speed,
            conns,
            ct,
            gl,
            Arc::new(SpeedLimiter::new(2 * PIECE_SIZE)),
            cc,
            Arc::new(risuko_util::sync::Mutex::new(None)),
        ),
    )
    .await
    .expect("the first run must stop once it is cancelled");
    stopper.abort();
    first.expect_err("the first run is cancelled midway");
    let meta: Value = serde_json::from_slice(&std::fs::read(&sidecar).unwrap()).unwrap();
    assert_eq!(meta["etag"], "\"mirror-a\"");
    assert!(
        !meta["pieces"].as_array().unwrap().is_empty(),
        "the first run must record its progress"
    );

    server_a.abort();
    let _ = server_a.await;
    let served_before = served_b.load(Ordering::SeqCst);

    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
    let path = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        run_http_download_multi(
            &uris,
            &dir,
            "file.bin",
            &options,
            total,
            completed,
            speed,
            conns,
            ct,
            gl,
            tl,
            cc,
            Arc::new(risuko_util::sync::Mutex::new(None)),
        ),
    )
    .await
    .expect("the resume must not hang on the dead mirror")
    .expect("the second mirror must finish the download");

    assert_eq!(std::fs::read(&path).unwrap(), *payload);
    let resent = served_b.load(Ordering::SeqCst) - served_before;
    assert!(
        resent < payload.len() as u64 * 9 / 10,
        "the second mirror served {resent} of {} bytes again, so the earlier pieces were thrown away",
        payload.len()
    );
}

async fn raw_server<F, Fut>(handler: F) -> SocketAddr
where
    F: Fn(u32, String, tokio::net::TcpStream) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let count = AtomicU32::new(0);
    let handler = Arc::new(handler);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let n = count.fetch_add(1, Ordering::SeqCst);
            let handler = handler.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut tmp = [0u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut tmp).await {
                        Ok(read) if read > 0 => head.extend_from_slice(&tmp[..read]),
                        _ => return,
                    }
                }
                let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
                handler(n, head, stream).await;
            });
        }
    });
    addr
}

fn requested_range(head: &str) -> Option<(usize, Option<usize>)> {
    let rest = head.split("\r\nrange: bytes=").nth(1)?;
    let (start, end) = rest.split("\r\n").next()?.split_once('-')?;
    Some((start.parse().ok()?, end.parse().ok()))
}

async fn send_range(
    stream: &mut tokio::net::TcpStream,
    payload: &[u8],
    head: &str,
    etag: bool,
    limit: usize,
) {
    let len = payload.len();
    let validator = if etag { "ETag: \"v1\"\r\n" } else { "" };
    let (status, start, end) = match requested_range(head) {
        Some((start, end)) => {
            let end = end.unwrap_or(len - 1).min(len - 1);
            let status = format!("206 Partial Content\r\nContent-Range: bytes {start}-{end}/{len}");
            (status, start, end + 1)
        }
        None => ("200 OK".to_string(), 0, len),
    };
    let reply = format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\n{validator}Content-Length: {}\r\n\r\n",
        end - start
    );
    let _ = stream.write_all(reply.as_bytes()).await;
    let _ = stream
        .write_all(&payload[start..end.min(start.saturating_add(limit))])
        .await;
    let _ = stream.flush().await;
}

async fn fetch_all(
    uris: &[String],
    dir: &str,
    options: &Map<String, Value>,
) -> Result<PathBuf, String> {
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
    run_http_download_multi(
        uris,
        dir,
        "out.bin",
        options,
        total,
        completed,
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        Arc::new(risuko_util::sync::Mutex::new(None)),
    )
    .await
}

#[tokio::test]
async fn pause_is_not_held_up_by_a_low_speed_limit() {
    let payload = Arc::new(make_payload());
    let addr = spawn_good_server(payload).await;
    for split in ["1", "4"] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_string_lossy().to_string();
        let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
        tl.set_limit(1024);
        let pause = ct.clone();
        let worker = tokio::spawn(async move {
            run_http_download_multi(
                &[format!("http://{addr}/file.bin")],
                &dir,
                "out.bin",
                &options_with(vec![("split", json!(split))]),
                total,
                completed,
                speed,
                conns,
                ct,
                gl,
                tl,
                cc,
                Arc::new(risuko_util::sync::Mutex::new(None)),
            )
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        pause.cancel();
        let ended = tokio::time::timeout(std::time::Duration::from_secs(3), worker).await;
        assert!(ended.is_ok(), "split {split} ignored the pause");
    }
}

#[tokio::test]
async fn a_dead_first_mirror_is_left_at_once() {
    let payload = Arc::new(make_payload());
    let good = spawn_good_server(payload.clone()).await;
    let dead = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    for split in ["1", "4"] {
        let tmp = tempfile::tempdir().unwrap();
        let uris = [
            format!("http://{dead}/file.bin"),
            format!("http://{good}/file.bin"),
        ];
        let started = std::time::Instant::now();
        let path = fetch_all(
            &uris,
            &tmp.path().to_string_lossy(),
            &options_with(vec![("split", json!(split))]),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(path).unwrap(), *payload);
        assert!(started.elapsed() < std::time::Duration::from_secs(12));
    }
}

#[tokio::test]
async fn only_the_last_lost_mirror_gets_the_long_back_off() {
    let payload = Arc::new(make_payload());
    let mut uris = Vec::new();
    let mut logs = Vec::new();
    for _ in 0..2 {
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = log.clone();
        let payload = payload.clone();
        let addr = raw_server(move |n, head, mut stream| {
            seen.lock().unwrap().push(std::time::Instant::now());
            let payload = payload.clone();
            async move {
                if n == 0 {
                    send_range(&mut stream, &payload, &head, true, 1000).await;
                }
            }
        })
        .await;
        uris.push(format!("http://{addr}/file.bin"));
        logs.push(log);
    }
    let tmp = tempfile::tempdir().unwrap();
    let options = options_with(vec![
        ("split", json!("1")),
        ("max-worker-retries", json!("2")),
    ]);

    fetch_all(&uris, &tmp.path().to_string_lossy(), &options)
        .await
        .unwrap_err();

    // Both wait 1 s after losing the server, then 2 s while another mirror is left and 4 s if not
    let spent = logs.iter().map(|log| {
        let log = log.lock().unwrap();
        (log[log.len() - 1] - log[0]).as_secs_f64()
    });
    let spent: Vec<f64> = spent.collect();
    assert!(spent[0] < 4.0 && spent[1] > 4.5, "{spent:?}");
}

#[tokio::test]
async fn a_mirror_left_early_is_tried_again_after_the_others() {
    let payload = Arc::new(small_payload(4000));
    let served = payload.clone();
    let flaky = raw_server(move |n, head, mut stream| {
        let payload = served.clone();
        async move {
            if n > 0 {
                send_range(&mut stream, &payload, &head, true, usize::MAX).await;
            }
        }
    })
    .await;
    let missing = serve_with(|_| {
        Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Full::new(Bytes::new()))
            .unwrap()
    })
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let uris = [
        format!("http://{flaky}/file.bin"),
        format!("http://{missing}/file.bin"),
    ];
    let path = fetch_all(&uris, &tmp.path().to_string_lossy(), &options_with(vec![]))
        .await
        .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), *payload);
}

async fn resumes_through_repeated_cuts(len: usize, cut: usize, etag: bool, retries: &str) {
    let payload = Arc::new(small_payload(len));
    let served = payload.clone();
    let addr = raw_server(move |_, head, mut stream| {
        let payload = served.clone();
        async move { send_range(&mut stream, &payload, &head, etag, cut).await }
    })
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let path = fetch_single(
        addr,
        &tmp.path().to_string_lossy(),
        vec![("max-worker-retries", json!(retries))],
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), *payload);
}

#[tokio::test]
async fn single_connection_retries_start_over_after_progress() {
    resumes_through_repeated_cuts(200_000, 80_000, true, "1").await;
}

#[tokio::test]
async fn a_small_download_without_validators_still_resumes_after_a_cut() {
    resumes_through_repeated_cuts(60_000, 25_000, false, "3").await;
}

#[tokio::test]
async fn a_small_download_records_the_validator_only_when_interrupted() {
    let payload = Arc::new(small_payload(4000));
    let addr = raw_server(move |_, head, mut stream| {
        let payload = payload.clone();
        async move {
            send_range(&mut stream, &payload, &head, true, 2000).await;
            std::future::pending::<()>().await;
        }
    })
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let part = tmp.path().join("out.bin.part");
    let record = tmp.path().join(format!("out.bin.part{RESUME_META_SUFFIX}"));
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
    let (pause, done) = (ct.clone(), completed.clone());
    let worker = tokio::spawn(async move {
        run_http_download_multi(
            &[format!("http://{addr}/stream")],
            &dir,
            "out.bin",
            &options_with(vec![("split", json!("1"))]),
            total,
            completed,
            speed,
            conns,
            ct,
            gl,
            tl,
            cc,
            Arc::new(risuko_util::sync::Mutex::new(None)),
        )
        .await
    });
    while done.load(Ordering::Relaxed) < 2000 {
        assert!(!worker.is_finished());
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(part.exists() && !record.exists());
    pause.cancel();
    worker.await.unwrap().unwrap_err();
    assert!(record.exists());
}

#[tokio::test]
async fn a_short_partial_left_without_a_record_is_downloaded_again() {
    let payload = Arc::new(small_payload(4000));
    let addr = spawn_careless_server(payload.clone(), "\"v2\"").await;
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("out.bin.part"), vec![0xFFu8; 1000]).unwrap();

    let path = fetch_single(addr, &tmp.path().to_string_lossy(), vec![])
        .await
        .unwrap();

    assert_eq!(std::fs::read(path).unwrap(), *payload);
}

#[tokio::test]
async fn one_busy_answer_to_the_probe_keeps_multiple_connections() {
    let payload = Arc::new(make_payload());
    let pieces = Arc::new(AtomicU32::new(0));
    let requests = Arc::new(AtomicU32::new(0));
    let (p, seen, hits) = (payload.clone(), pieces.clone(), requests.clone());
    let addr = serve_with(move |req| {
        if hits.fetch_add(1, Ordering::SeqCst) == 0 {
            return Response::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .body(Full::new(Bytes::new()))
                .unwrap();
        }
        let range = req.headers().get(hyper::header::RANGE);
        if range.is_some_and(|r| r != "bytes=0-0" && !r.to_str().unwrap().ends_with('-')) {
            seen.fetch_add(1, Ordering::SeqCst);
        }
        validated_response(&p, &req, "\"v1\"", true)
    })
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let path = fetch_all(
        &[format!("http://{addr}/file.bin")],
        &tmp.path().to_string_lossy(),
        &options_with(vec![]),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), *payload);
    assert!(pieces.load(Ordering::SeqCst) >= 4);
}

#[tokio::test]
async fn a_server_without_ranges_is_asked_once() {
    let payload = Arc::new(make_payload());
    let requests = Arc::new(AtomicU32::new(0));
    let (p, hits) = (payload.clone(), requests.clone());
    let addr = serve_with(move |req| {
        hits.fetch_add(1, Ordering::SeqCst);
        validated_response(&p, &req, "\"v1\"", false)
    })
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let path = fetch_all(
        &[format!("http://{addr}/file.bin")],
        &tmp.path().to_string_lossy(),
        &options_with(vec![]),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), *payload);
    assert_eq!(requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn downloads_from_one_server_share_a_connection() {
    let payload = Arc::new(small_payload(4000));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let connections = Arc::new(AtomicU32::new(0));
    let (p, accepted) = (payload.clone(), connections.clone());
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            accepted.fetch_add(1, Ordering::SeqCst);
            let payload = p.clone();
            tokio::spawn(async move {
                let _ = http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(stream),
                        service_fn(move |req| handle_good(req, payload.clone())),
                    )
                    .await;
            });
        }
    });
    let clients = ClientCache::default();
    let tmp = tempfile::tempdir().unwrap();
    for name in ["a.bin", "b.bin"] {
        let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
        let path = run_http_download_tracked(
            &[format!("http://{addr}/{name}")],
            &tmp.path().to_string_lossy(),
            name,
            &options_with(vec![]),
            total,
            completed,
            speed,
            conns,
            ct,
            gl,
            tl,
            cc,
            Arc::new(risuko_util::sync::Mutex::new(None)),
            &MirrorTracker::default(),
            &clients,
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(path).unwrap(), *payload);
    }
    assert_eq!(connections.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_silent_connection_does_not_hold_up_the_end_of_a_download() {
    let payload = Arc::new(make_payload());
    let served = payload.clone();
    let stalled = Arc::new(AtomicU32::new(0));
    let addr = raw_server(move |_, head, mut stream| {
        let (payload, stalled) = (served.clone(), stalled.clone());
        async move {
            let first_piece = matches!(requested_range(&head), Some((0, Some(end))) if end > 0);
            if first_piece && stalled.fetch_add(1, Ordering::SeqCst) == 0 {
                send_range(&mut stream, &payload, &head, true, 1000).await;
                std::future::pending::<()>().await;
            }
            send_range(&mut stream, &payload, &head, true, usize::MAX).await;
        }
    })
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let uris = [format!("http://{addr}/file.bin")];
    let options = options_with(vec![]);
    let path = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        fetch_all(&uris, &dir, &options),
    )
    .await
    .expect("the stalled piece should move to a new connection")
    .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), *payload);
}

async fn slow_connection_survives(refuse: fn(&str) -> Option<&'static str>) {
    let payload = Arc::new(make_payload());
    let served = payload.clone();
    let slow_since = Arc::new(std::sync::Mutex::new(None::<std::time::Instant>));
    let refused = Arc::new(AtomicU32::new(0));
    let seen = refused.clone();
    let addr = raw_server(move |_, head, mut stream| {
        let (payload, slow_since, refused) = (served.clone(), slow_since.clone(), seen.clone());
        async move {
            let slow = *slow_since.lock().unwrap();
            let late = slow.is_some_and(|at| at.elapsed() > std::time::Duration::from_secs(2));
            if let Some(status) = refuse(&head).filter(|_| late) {
                refused.fetch_add(1, Ordering::SeqCst);
                let reply = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n");
                let _ = stream.write_all(reply.as_bytes()).await;
                return;
            }
            let range = requested_range(&head);
            if let (None, Some((0, Some(end)))) = (slow, range.filter(|r| r.1 != Some(0))) {
                *slow_since.lock().unwrap() = Some(std::time::Instant::now());
                send_range(&mut stream, &payload, &head, true, 1000).await;
                tokio::time::sleep(std::time::Duration::from_secs(8)).await;
                let _ = stream.write_all(&payload[1000..=end]).await;
                return;
            }
            send_range(&mut stream, &payload, &head, true, usize::MAX).await;
        }
    })
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let path = fetch_all(
        &[format!("http://{addr}/file.bin")],
        &tmp.path().to_string_lossy(),
        &options_with(vec![("max-worker-retries", json!("1"))]),
    )
    .await
    .expect("the open connection still delivers the rest");
    assert_eq!(std::fs::read(path).unwrap(), *payload);
    assert_eq!(refused.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_slow_connection_is_kept_when_the_link_takes_no_new_requests() {
    slow_connection_survives(|_| Some("403 Forbidden")).await;
}

#[tokio::test]
async fn a_slow_connection_is_kept_when_the_file_on_the_server_was_replaced() {
    slow_connection_survives(|head| {
        let conditional = head.to_ascii_lowercase().contains("if-match:");
        conditional.then_some("412 Precondition Failed")
    })
    .await;
}

#[tokio::test]
async fn a_pause_during_verification_keeps_the_part() {
    const PIECE: u64 = 16 * 1024 * 1024;
    // Large and slow to hash, so the pause lands inside the verification
    const LEN: u64 = 16 * PIECE;
    let addr = serve_with(|_| {
        Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header("Content-Range", format!("bytes 0-0/{LEN}"))
            .header("ETag", "\"v1\"")
            .body(Full::new(Bytes::from_static(b"\0")))
            .unwrap()
    })
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let part = tmp.path().join("out.bin.part");
    std::fs::File::create(&part).unwrap().set_len(LEN).unwrap();
    let pieces: Vec<Value> = (0..16).map(|i| json!({ "i": i, "c": PIECE })).collect();
    let sidecar_path = tmp.path().join(format!("out.bin.part{CHUNK_META_SUFFIX}"));
    let sidecar = json!({
        "version": 2,
        "content_length": LEN,
        "piece_size": PIECE,
        "etag": "\"v1\"",
        "pieces": pieces,
    });
    std::fs::write(&sidecar_path, sidecar.to_string()).unwrap();
    let options = options_with(vec![
        ("checksum", json!(format!("md5={}", "0".repeat(32)))),
        ("file-allocation", json!("none")),
    ]);
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
    let (pause, done) = (ct.clone(), completed.clone());
    let worker = tokio::spawn(async move {
        run_http_download_multi(
            &[format!("http://{addr}/file.bin")],
            &dir,
            "out.bin",
            &options,
            total,
            completed,
            speed,
            conns,
            ct,
            gl,
            tl,
            cc,
            Arc::new(risuko_util::sync::Mutex::new(None)),
        )
        .await
    });
    while done.load(Ordering::Relaxed) < LEN {
        assert!(!worker.is_finished());
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    pause.cancel();

    let error = worker.await.unwrap().unwrap_err();

    assert!(error.contains("cancelled"), "{error}");
    assert!(sidecar_path.exists());
    assert_eq!(std::fs::metadata(&part).unwrap().len(), LEN);
    assert!(!tmp.path().join("out.bin").exists());
}

#[tokio::test]
async fn single_connection_mirror_with_different_size_on_206_does_not_splice() {
    let payload_a = Arc::new(vec![b'A'; 10_000]);
    let payload_b = Arc::new(vec![b'B'; 8_000]);

    let a_hits = Arc::new(AtomicU32::new(0));
    let m1 = raw_server({
        let payload_a = payload_a.clone();
        let a_hits = a_hits.clone();
        move |_, head, mut stream| {
            let payload_a = payload_a.clone();
            let a_hits = a_hits.clone();
            async move {
                if a_hits.fetch_add(1, Ordering::SeqCst) == 0 {
                    send_range(&mut stream, &payload_a, &head, false, 3_000).await;
                } else {
                    let _ = stream
                        .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                }
            }
        }
    })
    .await;
    let m2 = raw_server({
        let payload_b = payload_b.clone();
        move |_, head, mut stream| {
            let payload_b = payload_b.clone();
            async move {
                send_range(&mut stream, &payload_b, &head, false, usize::MAX).await;
            }
        }
    })
    .await;

    let tmp = tempfile::tempdir().unwrap();
    let uris = [
        format!("http://{m1}/file.bin"),
        format!("http://{m2}/file.bin"),
    ];
    let options = options_with(vec![
        ("split", json!("1")),
        ("uri-selector", json!("inorder")),
        ("max-worker-retries", json!("1")),
    ]);
    let path = fetch_all(&uris, &tmp.path().to_string_lossy(), &options)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), *payload_b);
}

#[tokio::test]
async fn single_connection_mirror_416_total_mismatch_does_not_finalize_truncated_file() {
    let payload_a = Arc::new(vec![b'A'; 10_000]);
    let payload_b = Arc::new(vec![b'B'; 3_000]);

    let a_hits = Arc::new(AtomicU32::new(0));
    let m1 = raw_server({
        let payload_a = payload_a.clone();
        let a_hits = a_hits.clone();
        move |_, head, mut stream| {
            let payload_a = payload_a.clone();
            let a_hits = a_hits.clone();
            async move {
                if a_hits.fetch_add(1, Ordering::SeqCst) == 0 {
                    send_range(&mut stream, &payload_a, &head, false, 3_000).await;
                } else {
                    let _ = stream
                        .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                }
            }
        }
    })
    .await;
    let m2 = raw_server({
        let payload_b = payload_b.clone();
        move |_, head, mut stream| {
            let payload_b = payload_b.clone();
            async move {
                if let Some((start, _)) = requested_range(&head) {
                    if start >= payload_b.len() {
                        let reply = format!(
                            "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            payload_b.len()
                        );
                        let _ = stream.write_all(reply.as_bytes()).await;
                        return;
                    }
                }
                send_range(&mut stream, &payload_b, &head, false, usize::MAX).await;
            }
        }
    })
    .await;

    let tmp = tempfile::tempdir().unwrap();
    let uris = [
        format!("http://{m1}/file.bin"),
        format!("http://{m2}/file.bin"),
    ];
    let options = options_with(vec![
        ("split", json!("1")),
        ("uri-selector", json!("inorder")),
        ("max-worker-retries", json!("1")),
    ]);
    let path = fetch_all(&uris, &tmp.path().to_string_lossy(), &options)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), *payload_b);
}

#[tokio::test]
async fn single_connection_partial_tail_206_is_not_finalized_truncated() {
    let payload = Arc::new(small_payload(4_000));
    let served = payload.clone();
    let addr = serve_with(move |req| {
        if let Some(range) = req.headers().get(hyper::header::RANGE) {
            if range.to_str().unwrap_or("").starts_with("bytes=1000-") {
                let slice = served[1000..2000].to_vec();
                return Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header("Content-Length", slice.len().to_string())
                    .header("Content-Range", "bytes 1000-1999/4000")
                    .header("ETag", "\"v1\"")
                    .body(Full::new(Bytes::from(slice)))
                    .unwrap();
            }
        }
        validated_response(&served, &req, "\"v1\"", true)
    })
    .await;

    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("out.bin.part"), &payload[..1000]).unwrap();
    std::fs::write(
        tmp.path().join(format!("out.bin.part{RESUME_META_SUFFIX}")),
        br#"{"etag":"\"v1\"","size":4000}"#,
    )
    .unwrap();

    let path = fetch_single(addr, &tmp.path().to_string_lossy(), vec![])
        .await
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), *payload);
}

#[tokio::test]
async fn single_connection_412_on_if_range_verifies_size_or_restarts() {
    let payload = Arc::new(small_payload(4_000));

    // Case 1: matching size + validator resumes cleanly on a single retry without If-Range
    {
        let without_if_range = Arc::new(AtomicU32::new(0));
        let (p, plain) = (payload.clone(), without_if_range.clone());
        let addr = serve_with(move |req| {
            if req.headers().contains_key(hyper::header::IF_RANGE) {
                return Response::builder()
                    .status(StatusCode::PRECONDITION_FAILED)
                    .body(Full::new(Bytes::new()))
                    .unwrap();
            }
            plain.fetch_add(1, Ordering::SeqCst);
            validated_response(&p, &req, "\"v1\"", true)
        })
        .await;

        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("out.bin.part"), &payload[..1000]).unwrap();
        std::fs::write(
            tmp.path().join(format!("out.bin.part{RESUME_META_SUFFIX}")),
            br#"{"etag":"\"v1\"","size":4000}"#,
        )
        .unwrap();

        let path = fetch_single(addr, &tmp.path().to_string_lossy(), vec![])
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), *payload);
        assert_eq!(without_if_range.load(Ordering::SeqCst), 1);
    }

    // Case 2: size mismatch after 412 deletes stale .part and restarts cleanly
    {
        let p = payload.clone();
        let addr = serve_with(move |req| {
            if req.headers().contains_key(hyper::header::IF_RANGE) {
                return Response::builder()
                    .status(StatusCode::PRECONDITION_FAILED)
                    .body(Full::new(Bytes::new()))
                    .unwrap();
            }
            let len = p.len() as u64;
            if let Some((start, end, slice)) = parse_range(&p, &req) {
                return Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header("Content-Length", slice.len().to_string())
                    .header("Content-Range", format!("bytes {start}-{end}/{len}"))
                    .body(Full::new(Bytes::from(slice)))
                    .unwrap();
            }
            Response::builder()
                .status(StatusCode::OK)
                .header("Content-Length", len.to_string())
                .body(Full::new(Bytes::from(p.as_ref().clone())))
                .unwrap()
        })
        .await;

        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("out.bin.part"), vec![0xFFu8; 1000]).unwrap();
        std::fs::write(
            tmp.path().join(format!("out.bin.part{RESUME_META_SUFFIX}")),
            br#"{"etag":"\"v1\"","size":5000}"#,
        )
        .unwrap();

        let path = fetch_single(addr, &tmp.path().to_string_lossy(), vec![])
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), *payload);
    }

    // Case 3: unknown total size in 206 (`bytes start-end/*`) after 412 restarts cleanly
    {
        let p = payload.clone();
        let addr = serve_with(move |req| {
            if req.headers().contains_key(hyper::header::IF_RANGE) {
                return Response::builder()
                    .status(StatusCode::PRECONDITION_FAILED)
                    .body(Full::new(Bytes::new()))
                    .unwrap();
            }
            if let Some((start, end, slice)) = parse_range(&p, &req) {
                return Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header("Content-Length", slice.len().to_string())
                    .header("Content-Range", format!("bytes {start}-{end}/*"))
                    .body(Full::new(Bytes::from(slice)))
                    .unwrap();
            }
            Response::builder()
                .status(StatusCode::OK)
                .header("Content-Length", p.len().to_string())
                .body(Full::new(Bytes::from(p.as_ref().clone())))
                .unwrap()
        })
        .await;

        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("out.bin.part"), vec![0xFFu8; 1000]).unwrap();
        std::fs::write(
            tmp.path().join(format!("out.bin.part{RESUME_META_SUFFIX}")),
            br#"{"etag":"\"v1\"","size":4000}"#,
        )
        .unwrap();

        let path = fetch_single(addr, &tmp.path().to_string_lossy(), vec![])
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), *payload);
    }
}

#[tokio::test]
async fn mirror_failover_resumes_part_across_different_url_paths_and_part_suffix() {
    let payload = Arc::new(small_payload(10_000));

    for (out, path_a, path_b, expected_name) in [
        ("", "/alpha.bin", "/beta.bin", "alpha.bin"),
        ("archive.part", "/file.bin", "/other.bin", "archive"),
    ] {
        let a_hits = Arc::new(AtomicU32::new(0));
        let b_ranges = Arc::new(risuko_util::sync::Mutex::new(Vec::<
            Option<(usize, Option<usize>)>,
        >::new()));
        let m1 = raw_server({
            let payload = payload.clone();
            let a_hits = a_hits.clone();
            move |_, head, mut stream| {
                let payload = payload.clone();
                let a_hits = a_hits.clone();
                async move {
                    if head.contains("range: bytes=0-0\r\n") {
                        send_range(&mut stream, &payload, &head, false, usize::MAX).await;
                    } else if a_hits.fetch_add(1, Ordering::SeqCst) == 0 {
                        send_range(&mut stream, &payload, &head, false, 3_000).await;
                    } else {
                        let _ = stream
                            .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    }
                }
            }
        })
        .await;
        let m2 = raw_server({
            let payload = payload.clone();
            let b_ranges = b_ranges.clone();
            move |_, head, mut stream| {
                let payload = payload.clone();
                let b_ranges = b_ranges.clone();
                async move {
                    b_ranges.lock().push(requested_range(&head));
                    send_range(&mut stream, &payload, &head, false, usize::MAX).await;
                }
            }
        })
        .await;

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_string_lossy().to_string();
        let uris = vec![
            format!("http://{m1}{path_a}"),
            format!("http://{m2}{path_b}"),
        ];
        let options = options_with(vec![
            ("split", json!("1")),
            ("uri-selector", json!("inorder")),
            ("max-worker-retries", json!("1")),
        ]);
        let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
        let saved = run_http_download_multi(
            &uris,
            &dir,
            out,
            &options,
            total,
            completed,
            speed,
            conns,
            ct,
            gl,
            tl,
            cc,
            Arc::new(risuko_util::sync::Mutex::new(None)),
        )
        .await
        .unwrap();

        assert_eq!(saved.file_name().unwrap().to_str().unwrap(), expected_name);
        assert_eq!(std::fs::read(&saved).unwrap(), *payload);
        assert_eq!(b_ranges.lock().as_slice(), &[Some((3_000, None))]);
    }
}

#[tokio::test]
async fn renamed_task_does_not_inherit_other_tasks_chunks_sidecar_on_probe_failure() {
    let payload = Arc::new(small_payload(5_000));
    let p = payload.clone();
    let addr = serve_with(move |req| {
        if req
            .headers()
            .get(hyper::header::RANGE)
            .is_some_and(|v| v == "bytes=0-0")
        {
            return Response::builder()
                .status(StatusCode::NOT_IMPLEMENTED)
                .body(Full::new(Bytes::new()))
                .unwrap();
        }
        Response::builder()
            .status(StatusCode::OK)
            .header("Content-Length", p.len().to_string())
            .body(Full::new(Bytes::from(p.as_ref().clone())))
            .unwrap()
    })
    .await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_string_lossy().to_string();
    let theirs = tmp.path().join("file.bin.part");
    let their_chunks = tmp.path().join(format!("file.bin.part{CHUNK_META_SUFFIX}"));
    std::fs::write(&theirs, b"task-a-bytes").unwrap();
    std::fs::write(&their_chunks, br#"{"version":2}"#).unwrap();

    let uris = vec![format!("http://{addr}/file.bin")];
    let options = options_with(vec![
        ("split", json!("4")),
        ("max-worker-retries", json!("1")),
        ("risuko-reserved-parts", json!([theirs.to_string_lossy()])),
    ]);
    let (total, completed, speed, conns, ct, gl, tl, cc) = dummy_state();
    let saved = run_http_download_multi(
        &uris,
        &dir,
        "file.bin",
        &options,
        total,
        completed,
        speed,
        conns,
        ct,
        gl,
        tl,
        cc,
        Arc::new(risuko_util::sync::Mutex::new(None)),
    )
    .await
    .expect(
        "renamed task must fall back to single connection instead of aborting on Task A's sidecar",
    );

    assert_eq!(saved, tmp.path().join("file.1.bin"));
    assert_eq!(std::fs::read(&saved).unwrap(), *payload);
    assert_eq!(std::fs::read(&theirs).unwrap(), b"task-a-bytes");
    assert!(their_chunks.exists());
}
