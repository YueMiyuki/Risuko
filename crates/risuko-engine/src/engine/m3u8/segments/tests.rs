use std::sync::{Arc, Mutex};

use serde_json::{json, Map};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::engine::m3u8::parser::ByteRange;

type Heads = Arc<Mutex<Vec<String>>>;

// Each request is answered with what `reply` says for its path and how often it came
async fn serve(
    reply: impl Fn(&str, usize) -> Option<(u16, Vec<u8>)> + Send + 'static,
) -> (String, Heads) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let heads = Heads::default();
    let seen = heads.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut head = Vec::new();
            let mut buffer = [0u8; 4096];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => head.extend_from_slice(&buffer[..n]),
                }
            }
            let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
            let path = head.split(' ').nth(1).unwrap_or_default().to_string();
            let nth = {
                let mut seen = seen.lock().unwrap();
                seen.push(head);
                seen.iter()
                    .filter(|head| head.split(' ').nth(1) == Some(&path))
                    .count()
            };
            let Some((status, body)) = reply(&path, nth) else {
                continue;
            };
            let response = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.write_all(&body).await;
        }
    });
    (base, heads)
}

fn asked(heads: &Heads, path: &str) -> usize {
    let start = format!("get {path} ");
    let heads = heads.lock().unwrap();
    heads.iter().filter(|head| head.starts_with(&start)).count()
}

fn segment(url: String) -> Segment {
    Segment {
        url,
        byte_range: None,
        key: None,
    }
}

fn playlist(segments: Vec<Segment>) -> MediaPlaylist {
    MediaPlaylist {
        segments,
        media_sequence: 0,
        is_complete: true,
    }
}

fn encrypted(base: &str, path: &str) -> Segment {
    Segment {
        key: Some(Key {
            url: format!("{base}/key"),
            iv: Some([2; 16]),
        }),
        ..segment(format!("{base}{path}"))
    }
}

fn encrypt(plain: &[u8]) -> Vec<u8> {
    use aes::cipher::{block_padding::Pkcs7, BlockModeEncrypt, KeyIvInit};
    let mut buffer = plain.to_vec();
    buffer.resize(plain.len() + 16, 0);
    cbc::Encryptor::<aes::Aes128>::new(&[1u8; 16].into(), &[2u8; 16].into())
        .encrypt_padded::<Pkcs7>(&mut buffer, plain.len())
        .unwrap()
        .to_vec()
}

async fn fetch_with(
    segments: &[Segment],
    dir: &Path,
    options: Map<String, serde_json::Value>,
    progress: &Progress,
) -> Result<Vec<PathBuf>, String> {
    let primary = segments[0].url.clone();
    let requests = Requests::new(&primary, &options, true).unwrap();
    let throttle = Throttle::unlimited();
    let playlist = playlist(segments.to_vec());
    let parts = parts(&playlist, dir);
    let paths = parts.iter().map(|part| part.path.clone()).collect();
    let download = Download {
        requests: &requests,
        parts,
        throttle: &throttle,
        progress,
        received: &AtomicU64::new(0),
        concurrency: 4,
    };
    download.run().await.map(|()| paths)
}

async fn fetch(segments: &[Segment], dir: &Path) -> Result<Vec<PathBuf>, String> {
    fetch_with(segments, dir, Map::new(), &Progress::default()).await
}

fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn both_tracks_advance_together() {
    let of = |count| playlist(vec![segment(String::new()); count]);
    let (video, audio) = (of(4), of(2));
    let order = mixed(parts(&video, Path::new("v")), parts(&audio, Path::new("a")));
    let order: Vec<String> = order
        .iter()
        .map(|part| part.path.to_string_lossy().replace('\\', "/"))
        .collect();
    assert_eq!(
        order,
        [
            "v/seg_000000.ts",
            "a/seg_000000.ts",
            "v/seg_000001.ts",
            "v/seg_000002.ts",
            "a/seg_000001.ts",
            "v/seg_000003.ts",
        ]
    );
}

async fn fails_at_once(segment: Segment) -> String {
    let dir = tempfile::tempdir().unwrap();
    let error = tokio::time::timeout(Duration::from_secs(5), fetch(&[segment], dir.path()))
        .await
        .expect("a segment that can never succeed must not be retried")
        .unwrap_err();
    assert!(!error.contains("retries"), "{error}");
    assert!(files(dir.path()).is_empty());
    error
}

#[tokio::test]
async fn what_can_never_succeed_fails_at_once() {
    // a server that announces more than may be held for decrypting, and sends nothing
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let huge = format!("http://{}/seg", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = stream.read(&mut [0u8; 4096]).await;
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            MAX_ENCRYPTED_BYTES + 1
        );
        let _ = stream.write_all(head.as_bytes()).await;
        std::future::pending::<()>().await;
    });
    let (base, _) = serve(|path, _| {
        let size = if path == "/key" { 16 } else { 4096 };
        Some((200, vec![1; size]))
    })
    .await;
    let mut segment_with_key = encrypted(&base, "/seg");
    segment_with_key.url = huge;
    assert!(fails_at_once(segment_with_key)
        .await
        .contains("exceeds 512 MiB"));

    let mut ranged = segment(format!("{base}/seg"));
    ranged.byte_range = Some(ByteRange {
        length: 1024,
        offset: 2048,
    });
    assert!(fails_at_once(ranged).await.contains("ignored Range"));
}

#[tokio::test]
async fn a_range_is_cut_from_a_whole_file_and_a_short_one_is_asked_again() {
    let (base, heads) = serve(|path, nth| match (path, nth) {
        ("/whole", _) => Some((200, b"0123456789".to_vec())),
        ("/part", 1) => Some((206, b"45".to_vec())),
        _ => Some((206, b"4567".to_vec())),
    })
    .await;
    let ranged = |path: &str, offset| Segment {
        byte_range: Some(ByteRange { length: 4, offset }),
        ..segment(format!("{base}{path}"))
    };
    let dir = tempfile::tempdir().unwrap();
    let paths = fetch(&[ranged("/whole", 0), ranged("/part", 4)], dir.path())
        .await
        .unwrap();
    assert_eq!(std::fs::read(&paths[0]).unwrap(), b"0123");
    assert_eq!(std::fs::read(&paths[1]).unwrap(), b"4567");
    assert_eq!(asked(&heads, "/part"), 2);
}

#[tokio::test]
async fn credentials_and_one_key_request_serve_every_segment() {
    let plain = b"segment".to_vec();
    let ciphertext = encrypt(&plain);
    let (key_base, key_heads) = serve(|_, _| Some((200, vec![1; 16]))).await;
    let (base, heads) = serve(move |_, _| Some((200, ciphertext.clone()))).await;
    let key_base = key_base.replace("127.0.0.1", "localhost");
    let segments: Vec<Segment> = ["/a", "/b", "/c"]
        .iter()
        .map(|path| {
            let mut segment = encrypted(&key_base, path);
            segment.url = format!("{base}{path}");
            segment
        })
        .collect();
    let options = json!({
        "header": ["Authorization: Bearer t"],
        "no-netrc": true,
    });
    let dir = tempfile::tempdir().unwrap();
    let progress = Progress::default();
    let paths = fetch_with(
        &segments,
        dir.path(),
        options.as_object().unwrap().clone(),
        &progress,
    )
    .await
    .unwrap();
    for path in paths {
        assert_eq!(std::fs::read(path).unwrap(), plain);
    }
    assert_eq!(key_heads.lock().unwrap().len(), 1);
    assert!(!key_heads.lock().unwrap()[0].contains("authorization:"));
    assert!(heads.lock().unwrap()[0].contains("authorization: bearer t"));
    assert_eq!(progress.completed.load(Ordering::Relaxed), 21);
    assert_eq!(progress.total.load(Ordering::Relaxed), 21);
}

#[tokio::test]
async fn encrypted_segments_are_decrypted_while_they_download() {
    let plain: Vec<u8> = (0..1_000_000u32).map(|i| (i % 251) as u8).collect();
    let ciphertext = encrypt(&plain);
    let (key_base, _) = serve(|_, _| Some((200, vec![1; 16]))).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/seg", listener.local_addr().unwrap());
    let (finish_body, rest_wanted) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = stream.read(&mut [0u8; 4096]).await;
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            ciphertext.len()
        );
        let _ = stream.write_all(head.as_bytes()).await;
        let _ = stream.write_all(&ciphertext[..600_000]).await;
        let _ = rest_wanted.await;
        let _ = stream.write_all(&ciphertext[600_000..]).await;
    });
    let mut segment = encrypted(&key_base, "");
    segment.url = url;

    let dir = tempfile::tempdir().unwrap();
    let into = dir.path().to_path_buf();
    let download = tokio::spawn(async move { fetch(&[segment], &into).await });
    let part = dir.path().join("seg_000000.ts.tmp");
    tokio::time::timeout(Duration::from_secs(5), async {
        // On Windows the folder listing tells the size of an open file too late
        while !std::fs::metadata(&part).is_ok_and(|file| file.len() >= 256 * 1024) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("plaintext must reach the disk before the body has ended");
    finish_body.send(()).unwrap();

    let paths = download.await.unwrap().unwrap();
    assert_eq!(std::fs::read(&paths[0]).unwrap(), plain);
    assert_eq!(files(dir.path()), ["seg_000000.ts"]);
}

#[tokio::test]
async fn a_damaged_encrypted_segment_leaves_no_file_behind() {
    let (base, _) = serve(|path, _| {
        let size = if path == "/key" { 16 } else { 200_001 };
        Some((200, vec![1; size]))
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let segments = [encrypted(&base, "/seg")];
    let download = fetch(&segments, dir.path());
    let early = tokio::time::timeout(Duration::from_millis(400), download).await;
    assert!(early.is_err(), "the first attempt is retried");
    assert!(files(dir.path()).is_empty());
}

#[tokio::test]
async fn a_failed_key_request_does_not_cost_a_segment_download() {
    let ciphertext = encrypt(b"segment");
    let (base, heads) = serve(move |path, nth| match (path, nth) {
        ("/key", 1) => Some((503, Vec::new())),
        ("/key", _) => Some((200, vec![1; 16])),
        _ => Some((200, ciphertext.clone())),
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    fetch(&[encrypted(&base, "/seg")], dir.path())
        .await
        .unwrap();
    assert_eq!((asked(&heads, "/key"), asked(&heads, "/seg")), (2, 1));
}

#[tokio::test]
async fn an_error_status_is_retried_sooner_than_a_dropped_connection() {
    for (dropped, at_least, at_most) in [(false, 400, 1900), (true, 1900, 20_000)] {
        let (base, _) = serve(move |_, nth| match nth {
            1 => (!dropped).then(|| (500, Vec::new())),
            _ => Some((200, b"data".to_vec())),
        })
        .await;
        let dir = tempfile::tempdir().unwrap();
        let started = std::time::Instant::now();
        fetch(&[segment(format!("{base}/seg"))], dir.path())
            .await
            .unwrap();
        let waited = started.elapsed().as_millis();
        assert!(
            waited >= at_least && waited < at_most,
            "{dropped}: {waited}"
        );
    }
}
