use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use super::{fetch, SwarmFetch, Tuning, NO_SOURCE, SEGMENT_BYTES};
use crate::engine::gnutella::link::{urn_of, SourceAddr};
use crate::engine::gnutella::sources::CORRUPT;
use crate::engine::job::Job;
use crate::engine::segmented::{blockcheck, map_path_for, part_path_for, read_map};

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
                    let root = crate::engine::adc::proto::base32(&blockcheck::block_hash(&data));
                    let extra = format!(
                        "{}{}{}",
                        match behaviour.tree {
                            Some(TreeReply::Raw) => {
                                format!(
                                    "X-TigerTree-Path: /tigertree/v3?urn:tree:tiger/:{root}\r\n"
                                )
                            }
                            Some(_) => format!("X-Thex-URI: /uri-res/N2X?urn:sha1:ANY;{root}\r\n"),
                            None => String::new(),
                        },
                        behaviour
                            .alt
                            .as_ref()
                            .map(|alt| format!("X-Alt: {alt}\r\n"))
                            .unwrap_or_default(),
                        behaviour
                            .have
                            .map(|(a, b)| format!("X-Available-Ranges: bytes {a}-{}\r\n", b - 1))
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
                        let head =
                            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", data.len());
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

fn job(cancel: CancellationToken) -> Job {
    Job {
        cancel,
        ..Job::new(Vec::new(), "", Default::default())
    }
}

fn request<'a>(
    urn: &'a str,
    sources: Vec<SourceAddr>,
    size: u64,
    out: &'a Path,
    segment: u64,
) -> SwarmFetch<'a> {
    SwarmFetch {
        sources,
        urn,
        file_size: size,
        named_path: out,
        out_path: out,
        auto_rename: true,
        tuning: Tuning {
            segment,
            retry_base: Duration::from_millis(10),
        },
    }
}

async fn run(job: &Job, request: SwarmFetch<'_>) -> Result<PathBuf, String> {
    fetch(job, request, risuko_http::ProxyConnector::direct()).await
}

async fn download(
    sources: Vec<SourceAddr>,
    data: &[u8],
    out: &Path,
    segment: u64,
    cancel: CancellationToken,
) -> Result<PathBuf, String> {
    download_as(&urn_of(data), sources, data, out, segment, cancel).await
}

async fn download_as(
    urn: &str,
    sources: Vec<SourceAddr>,
    data: &[u8],
    out: &Path,
    segment: u64,
    cancel: CancellationToken,
) -> Result<PathBuf, String> {
    let wanted = request(urn, sources, data.len() as u64, out, segment);
    run(&job(cancel), wanted).await
}

async fn serve_once(response: Vec<u8>) -> (u16, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let request = read_request(&mut sock).await.unwrap_or_default();
        sock.write_all(&response).await.unwrap();
        sock.shutdown().await.ok();
        request
    });
    (port, task)
}

fn reply(head: &str, body: &[u8]) -> Vec<u8> {
    [head.as_bytes(), body].concat()
}

async fn download_from(port: u16, data: &[u8], out: &Path) -> Result<PathBuf, String> {
    let urn = urn_of(data);
    let source = vec![SourceAddr::n2r("127.0.0.1".into(), port, &urn)];
    download(source, data, out, 1 << 20, CancellationToken::new()).await
}

fn covered(ranges: &[(u64, u64)]) -> u64 {
    ranges.iter().map(|(a, b)| b - a).sum()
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
    assert_eq!(empty, NO_SOURCE);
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
    let job = job(CancellationToken::new());
    let completed = job.progress.completed.clone();
    let wanted = request(&urn, vec![source(&servent, &urn)], 32, &out, 64);
    run(&job, wanted).await.unwrap();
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
        serde_json::json!({ "size": 16, "urn": "urn:sha1:OTHER", "done": [[0, 16]] }).to_string(),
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
    let job = job(CancellationToken::new());
    let (cancel, completed) = (job.cancel.clone(), job.progress.completed.clone());
    tokio::spawn(async move {
        while completed.load(std::sync::atomic::Ordering::Relaxed) < 8 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        cancel.cancel();
    });
    let wanted = request(&urn, vec![source(&slow, &urn)], 64, &out, 8);
    let err = run(&job, wanted).await.unwrap_err();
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
    std::fs::write(
        map_path_for(&part),
        serde_json::json!({ "size": 8192, "urn": urn, "done": [[0, 4096]] }).to_string(),
    )
    .unwrap();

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

#[tokio::test]
async fn a_reply_with_the_whole_file_is_taken_with_or_without_a_length() {
    let data = b"gnutella payload".to_vec();
    let length = format!("HTTP/1.1 200 OK\nContent-Length: {}\n\n", data.len());
    for head in [length.as_str(), "HTTP/1.1 200 OK\r\n\r\n"] {
        let (port, served) = serve_once(reply(head, &data)).await;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        download_from(port, &data, &out).await.unwrap();
        served.await.unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), data, "{head:?}");
        assert!(!part_path_for(&out).exists());
    }
}

#[tokio::test]
async fn a_wrong_length_or_hash_leaves_no_file() {
    let data = b"0123456789".to_vec();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("f.bin");
    let short = reply("HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n", b"012345678");
    let (port, _served) = serve_once(short).await;
    let err = download_from(port, &data, &out).await.unwrap_err();
    assert!(err.contains("content-length mismatch"), "{err}");
    assert!(!out.exists());

    let wrong = reply(
        "HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n",
        b"9876543210",
    );
    let (port, _served) = serve_once(wrong).await;
    let err = download_from(port, &data, &out).await.unwrap_err();
    assert!(err.contains("sha1 mismatch"), "{err}");
    assert!(!out.exists() && !part_path_for(&out).exists());
}

#[tokio::test]
async fn a_partial_without_a_map_is_continued_and_an_existing_file_is_kept() {
    let data = b"0123456789abcdef".to_vec();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("report.docx");
    std::fs::write(&out, b"mine").unwrap();
    std::fs::write(part_path_for(&out), &data[..6]).unwrap();
    let head = "HTTP/1.1 206 Partial Content\r\nContent-Length: 10\r\nContent-Range: bytes 6-15/16\r\n\r\n";
    let (port, served) = serve_once(reply(head, &data[6..])).await;
    let saved = download_from(port, &data, &out).await.unwrap();
    assert!(served.await.unwrap().contains("Range: bytes=6-"));
    assert_eq!(saved, dir.path().join("report.1.docx"));
    assert_eq!(std::fs::read(&out).unwrap(), b"mine");
    assert_eq!(std::fs::read(saved).unwrap(), data);
}

#[tokio::test]
async fn the_speed_limit_of_the_task_holds_back_the_swarm() {
    use risuko_util::limiter::{RateLimiter, Throttle};

    let data = sample(200_000);
    let servent = serve(data.clone(), Servent::default()).await;
    let urn = urn_of(&data);
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("f.bin");
    let mut job = job(CancellationToken::new());
    job.throttle = Throttle::new(
        Arc::new(RateLimiter::unlimited()),
        Arc::new(RateLimiter::new(150_000)),
    );
    let started = std::time::Instant::now();
    let wanted = request(&urn, vec![source(&servent, &urn)], 200_000, &out, 1 << 20);
    run(&job, wanted).await.unwrap();
    assert!(started.elapsed() >= Duration::from_millis(200));
}
