use super::*;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const PRIMARY: &str = "https://site.example/a.m3u8";

fn map(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

#[test]
fn credentials_go_only_to_the_hosts_they_belong_to() {
    let options = map(json!({
        "header": ["Authorization: Bearer t", "X-Test: 1"],
        "cookie": "sid=abc",
        (http::COOKIE_HOST_OPTION): "site.example",
        "no-netrc": true,
    }));
    let requests = Requests::new(PRIMARY, &options, true).unwrap();
    let sent = |url: &str, name: &str| {
        requests
            .headers(url)
            .get(name)
            .map(|value| value.to_str().unwrap().to_string())
    };
    let same = "https://site.example/seg1.ts";
    let other = "https://cdn.other.example/seg1.ts";
    assert_eq!(sent(same, "authorization").as_deref(), Some("Bearer t"));
    assert_eq!(sent(same, "cookie").as_deref(), Some("sid=abc"));
    assert_eq!(sent(other, "authorization"), None);
    assert_eq!(sent(other, "cookie"), None);
    assert_eq!(sent(other, "x-test").as_deref(), Some("1"));
}

#[test]
fn a_netrc_file_that_changes_during_a_download_is_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let netrc = dir.path().join("netrc");
    let options = map(json!({ "netrc-path": netrc.to_string_lossy() }));
    let requests = Requests::new(PRIMARY, &options, true).unwrap();
    let sent = || {
        requests
            .headers("https://site.example/1.ts")
            .get(AUTHORIZATION)
            .cloned()
    };
    assert_eq!(sent(), None);
    let write = |password: &str| {
        let line = format!("machine site.example login u password {password}\n");
        std::fs::write(&netrc, line).unwrap();
    };
    write("first");
    let first = sent().unwrap();
    write("second");
    assert_ne!(sent().unwrap(), first);
    std::fs::remove_file(&netrc).unwrap();
    assert_eq!(sent(), None);
}

#[tokio::test]
async fn split_downloads_use_one_connection_per_segment() {
    async fn client_hello(http1_only: bool) -> Vec<u8> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://{}/", listener.local_addr().unwrap());
        let client = client(&Map::new(), http1_only).unwrap();
        let request = tokio::spawn(async move { client.get(&url).send().await.map(drop) });
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut hello = vec![0u8; 5];
        stream.read_exact(&mut hello).await.unwrap();
        let body = u16::from_be_bytes([hello[3], hello[4]]);
        hello.resize(5 + usize::from(body), 0);
        stream.read_exact(&mut hello[5..]).await.unwrap();
        request.abort();
        hello
    }
    let offers_h2 = |hello: Vec<u8>| hello.windows(3).any(|w| w == b"\x02h2");
    assert!(!offers_h2(client_hello(true).await));
    assert!(offers_h2(client_hello(false).await));
}

// Answers one request per accepted connection, with nothing for those before `dropped`
async fn serve(dropped: usize, body: Vec<u8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/a.m3u8", listener.local_addr().unwrap());
    tokio::spawn(async move {
        for _ in 0..dropped {
            drop(listener.accept().await);
        }
        if let Ok((mut stream, _)) = listener.accept().await {
            let _ = stream.read(&mut [0u8; 4096]).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(&body).await;
        }
    });
    url
}

#[tokio::test]
async fn an_oversized_playlist_or_key_is_rejected() {
    let options = Map::new();
    let requests = Requests::new(PRIMARY, &options, true).unwrap();
    let url = serve(0, vec![b'x'; 2 * MAX_KEY_BYTES]).await;
    let error = requests.key(&url).await.unwrap_err();
    assert!(
        matches!(&error, Trouble::Retry(m) if m.contains("decryption key")),
        "{error:?}"
    );

    let url = serve(0, vec![b'x'; MAX_PLAYLIST_BYTES + 1]).await;
    let error = requests.playlist_bytes(&url).await.unwrap_err();
    assert!(
        matches!(&error, Trouble::Retry(m) if m.contains("playlist body")),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_download_that_has_data_waits_longer_for_a_lost_network() {
    let options = Map::new();
    let requests = Requests::new(PRIMARY, &options, true).unwrap();
    let playlist = b"#EXTM3U\n#EXTINF:1,\nseg.ts\n#EXT-X-ENDLIST\n".to_vec();
    let url = serve(1, playlist).await;
    let started = std::time::Instant::now();
    requests.playlist(&url, true).await.unwrap();
    assert!(started.elapsed() >= Duration::from_millis(1900));
}
