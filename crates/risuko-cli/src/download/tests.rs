use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;
use crate::args::RpcArgs;
use crate::test_support::start_server;

fn args(urls: &[&str], port: u16) -> DownloadArgs {
    DownloadArgs {
        urls: urls.iter().map(|url| url.to_string()).collect(),
        threads: None,
        dir: None,
        out: None,
        headers: Vec::new(),
        user_agent: None,
        proxy: None,
        doh_url: None,
        doh_bootstrap: None,
        referer: None,
        cookie: None,
        media_format: None,
        force_ytdlp: false,
        seed_ratio: None,
        seed_time: None,
        rpc: RpcArgs {
            rpc_port: port,
            rpc_secret: Some("secret".into()),
        },
        json: true,
    }
}

async fn serve_file(body: Vec<u8>) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let body = body.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buf = [0u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                if !request.starts_with(b"HEAD ") {
                    let _ = stream.write_all(&body).await;
                }
                let _ = stream.shutdown().await;
            });
        }
    });
    port
}

#[tokio::test]
async fn a_download_through_a_running_engine_saves_the_file() {
    let (mut server, port, temp) = start_server("secret").await;
    let body: Vec<u8> = (0..64 * 1024).map(|i| (i % 251) as u8).collect();
    let url = format!(
        "http://127.0.0.1:{}/file.bin",
        serve_file(body.clone()).await
    );
    let host = EngineHost {
        config_dir: temp.path().to_path_buf(),
        needs_download_dir: false,
    };

    let result = tokio::time::timeout(
        Duration::from_secs(30),
        download(&host, args(&[&url], port)),
    )
    .await
    .expect("the download did not finish within 30 seconds");

    assert!(result.is_ok(), "{result:?}");
    let saved = std::fs::read(temp.path().join("dl").join("file.bin")).unwrap();
    assert!(
        saved == body,
        "saved {} bytes that differ from the served ones",
        saved.len()
    );
    server.stop().await;
}

#[tokio::test]
async fn an_own_engine_outlasts_a_download_another_command_added() {
    let temp = tempfile::TempDir::new().unwrap();
    let config = json!({
        "dir": temp.path(),
        "bt-enable-upnp": false,
        "bt-enable-lsd": false,
        "enable-dht": false,
        "ed2k-enable-kad": false,
    });
    std::fs::write(temp.path().join("system.json"), config.to_string()).unwrap();
    let host = EngineHost {
        config_dir: temp.path().to_path_buf(),
        needs_download_dir: false,
    };
    let rpc_port = {
        let free = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        free.local_addr().unwrap().port()
    };
    let engine = host.start(rpc_port).await.unwrap();
    let silent = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/never", silent.local_addr().unwrap());
    let gid = engine
        .manager
        .add_http_task(vec![url], Map::new())
        .await
        .unwrap();

    let before = HashSet::new();
    let mut waiting = Box::pin(finish_others(&engine, &before));
    let early = tokio::time::timeout(Duration::from_millis(300), &mut waiting).await;
    assert!(early.is_err(), "the engine would have been stopped");
    engine.manager.remove(&gid).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), waiting)
        .await
        .expect("still waiting after the download was removed");
    engine.stop().await;
}

#[test]
fn a_cookie_flag_gives_way_to_a_cookie_header() {
    let mut given = args(&["u"], 1);
    given.cookie = Some("a=1".into());
    given.headers = vec!["X: y".into()];
    assert_eq!(
        task_options(&given)["header"],
        json!(["Cookie: a=1", "X: y"])
    );
    given.headers = vec!["cookie: b=2".into()];
    assert_eq!(task_options(&given)["header"], json!(["cookie: b=2"]));
}

#[test]
fn doh_overrides_follow_the_flags() {
    assert!(doh_overrides(None, None).is_empty());
    let url = "https://dns.example/q";
    assert_eq!(
        Value::Object(doh_overrides(Some(url), None)),
        json!({"doh-enable": true, "doh-url": url, "doh-bootstrap": ""})
    );
    assert_eq!(
        Value::Object(doh_overrides(Some(url), Some("1.1.1.1"))),
        json!({"doh-enable": true, "doh-url": url, "doh-bootstrap": "1.1.1.1"})
    );
    assert_eq!(
        Value::Object(doh_overrides(None, Some("1.1.1.1"))),
        json!({"doh-bootstrap": "1.1.1.1"})
    );
}

#[test]
fn doh_restore_keeps_only_the_doh_options() {
    let current = json!({"doh-url": "https://dns.example/q", "dir": "/d"});
    assert_eq!(
        Value::Object(doh_restore(current.as_object().unwrap())),
        json!({"doh-enable": false, "doh-url": "https://dns.example/q"})
    );
}
