use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use super::*;

#[test]
fn concurrency_respects_the_per_server_limit() {
    let of = |options: Value| concurrency(options.as_object().unwrap());
    assert_eq!(of(json!({})), 5);
    assert_eq!(of(json!({ "split": "16" })), 16);
    assert_eq!(
        of(json!({ "split": 16, "max-connection-per-server": "3" })),
        3
    );
    assert_eq!(
        of(json!({ "split": 16, "max-connection-per-server": 32 })),
        16
    );
    assert_eq!(of(json!({ "max-connection-per-server": 0 })), 1);
}

#[test]
fn a_chosen_variant_with_a_new_token_is_still_chosen() {
    let variant = |url: &str, bandwidth| Variant {
        bandwidth,
        url: url.to_string(),
        has_separate_audio: false,
    };
    let chosen = |variants: &[Variant], url: &str| {
        let options = Map::from_iter([("m3u8-variant-url".to_string(), json!(url))]);
        select_variant(variants, &options).unwrap().bandwidth
    };
    let by_path = [
        variant("https://e.com/low.m3u8?t=2", 1),
        variant("https://e.com/high.m3u8?t=2", 2),
    ];
    assert_eq!(chosen(&by_path, "https://e.com/low.m3u8?t=1"), 1);
    let by_query = [
        variant("https://e.com/v.m3u8?q=low", 1),
        variant("https://e.com/v.m3u8?q=high", 2),
    ];
    assert_eq!(chosen(&by_query, "https://e.com/v.m3u8?q=gone"), 2);
}

async fn download(uri: &str, dir: &Path, cancel: CancellationToken) -> Result<PathBuf, String> {
    let mut options = Map::new();
    options.insert("split".into(), 1.into());
    options.insert("no-netrc".into(), true.into());
    let job = Job {
        gid: "g1".into(),
        out: "v.ts".into(),
        cancel,
        ..Job::new(vec![uri.into()], dir.to_str().unwrap(), options)
    };
    run_m3u8_download(&job).await
}

#[tokio::test]
async fn a_resume_with_new_tokens_keeps_the_finished_segments() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uri = format!("http://{}/p.m3u8", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = requests.clone();
    tokio::spawn(async move {
        let mut fetches = 0;
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut head = [0u8; 4096];
            let n = stream.read(&mut head).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&head[..n]);
            let path = head.split(' ').nth(1).unwrap_or_default().to_string();
            seen.lock().unwrap().push(path.clone());
            let body = if path == "/p.m3u8" {
                fetches += 1;
                format!(
                    "#EXTM3U\n#EXTINF:1,\nseg0.ts?t={fetches}\n#EXTINF:1,\nseg1.ts?t={fetches}\n#EXT-X-ENDLIST\n"
                )
            } else if path == "/seg1.ts?t=1" {
                tokio::spawn(async move {
                    let _stream = stream;
                    std::future::pending::<()>().await;
                });
                continue;
            } else {
                path[1..5].to_string()
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let pause = async {
        while !requests.lock().unwrap().iter().any(|p| p == "/seg1.ts?t=1") {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        cancel.cancel();
    };
    let (paused, ()) = tokio::join!(download(&uri, dir.path(), cancel.clone()), pause);
    assert_eq!(paused, Err("cancelled".to_string()));

    let output = download(&uri, dir.path(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(std::fs::read(output).unwrap(), b"seg0seg1");
    let first_segment = requests
        .lock()
        .unwrap()
        .iter()
        .filter(|p| p.starts_with("/seg0"))
        .count();
    assert_eq!(first_segment, 1);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn a_pause_ends_the_wait_for_an_unreachable_playlist() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uri = format!("http://{}/a.m3u8", listener.local_addr().unwrap());
    drop(listener);
    let dir = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let pause = async {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        cancel.cancel();
    };
    let both = async { tokio::join!(download(&uri, dir.path(), cancel.clone()), pause).0 };
    let ended = tokio::time::timeout(std::time::Duration::from_secs(1), both)
        .await
        .expect("a paused task must not sit out the retry wait");
    assert_eq!(ended, Err("cancelled".to_string()));
}
