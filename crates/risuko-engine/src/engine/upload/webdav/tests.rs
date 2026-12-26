use super::*;

fn cfg(endpoint: &str, base: &str) -> WebdavConfig {
    WebdavConfig {
        endpoint: endpoint.into(),
        base_path: base.into(),
        username: String::new(),
        password: String::new(),
        insecure: false,
    }
}

#[test]
fn a_remote_name_is_joined_to_the_base_and_encoded() {
    let sink = WebdavSink::new(cfg("https://dav.example.com/", "/uploads/")).unwrap();
    let url = sink.resolve("dir/hello world#1.mp4").unwrap();
    assert_eq!(
        url.as_str(),
        "https://dav.example.com/uploads/dir/hello%20world%231.mp4"
    );
    assert!(WebdavSink::new(cfg("not a url", "")).is_err());
}

#[test]
fn a_login_is_sent_as_basic_authorization() {
    let mut config = cfg("https://dav.example.com", "");
    let anonymous = WebdavSink::new(config.clone()).unwrap();
    assert_eq!(anonymous.authorization(), None);
    config.username = "Aladdin".into();
    config.password = "open sesame".into();
    let sink = WebdavSink::new(config).unwrap();
    assert_eq!(
        sink.authorization().unwrap(),
        "Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ=="
    );
}

async fn upload_into_a_new_folder(size: u64) -> Vec<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = std::sync::Arc::new(risuko_util::sync::Mutex::new(Vec::new()));
    let seen = requests.clone();
    let server = tokio::spawn(async move {
        let mut created = false;
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(socket.read_u8().await.unwrap());
            }
            let head = String::from_utf8(head).unwrap().to_ascii_lowercase();
            let body = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map_or(0, |value| value.trim().parse().unwrap());
            tokio::io::copy(&mut (&mut socket).take(body), &mut tokio::io::sink())
                .await
                .unwrap();
            let line = head.lines().next().unwrap();
            created |= line.starts_with("mkcol");
            let status = if created {
                "201 Created"
            } else {
                "409 Conflict"
            };
            seen.lock()
                .push(line.trim_end_matches(" http/1.1").to_string());
            let reply =
                format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let local_path = dir.path().join("file.bin");
    std::fs::File::create(&local_path)
        .unwrap()
        .set_len(size)
        .unwrap();
    let sink = WebdavSink::new(cfg(&format!("http://127.0.0.1:{port}"), "")).unwrap();
    let control = Control::default();
    let source = Source::open(&local_path).await.unwrap();

    sink.upload(&source, "sub/file.bin", &control)
        .await
        .unwrap();
    assert_eq!(
        control.sent.load(std::sync::atomic::Ordering::Relaxed),
        size
    );
    server.abort();
    let requests = requests.lock().clone();
    requests
}

#[tokio::test]
async fn folders_are_made_before_a_large_body_is_sent() {
    assert_eq!(
        upload_into_a_new_folder(PRECREATE_DIRS_MIN_SIZE).await,
        ["mkcol /sub/", "put /sub/file.bin"]
    );
    assert_eq!(
        upload_into_a_new_folder(1).await,
        ["put /sub/file.bin", "mkcol /sub/", "put /sub/file.bin"]
    );
}

#[tokio::test]
async fn precreated_parents_do_not_repeat_large_put_on_conflict_or_drop() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    for drop_put in [false, true] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = std::sync::Arc::new(risuko_util::sync::Mutex::new(Vec::new()));
        let seen = requests.clone();
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(socket.read_u8().await.unwrap());
                }
                let head = String::from_utf8(head).unwrap().to_ascii_lowercase();
                let line = head.lines().next().unwrap().to_string();
                seen.lock()
                    .push(line.trim_end_matches(" http/1.1").to_string());
                if line.starts_with("mkcol") {
                    let reply =
                        "HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    socket.write_all(reply.as_bytes()).await.unwrap();
                } else if drop_put {
                    drop(socket);
                } else {
                    let body = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .map_or(0, |value| value.trim().parse().unwrap());
                    tokio::io::copy(&mut (&mut socket).take(body), &mut tokio::io::sink())
                        .await
                        .unwrap();
                    let reply =
                        "HTTP/1.1 409 Conflict\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    socket.write_all(reply.as_bytes()).await.unwrap();
                }
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let local_path = dir.path().join("large.bin");
        std::fs::File::create(&local_path)
            .unwrap()
            .set_len(PRECREATE_DIRS_MIN_SIZE)
            .unwrap();
        let sink = WebdavSink::new(cfg(&format!("http://127.0.0.1:{port}"), "")).unwrap();
        let control = Control::default();
        let source = Source::open(&local_path).await.unwrap();

        let err = sink
            .upload(&source, "sub/large.bin", &control)
            .await
            .unwrap_err();
        assert_eq!(err.retryable, drop_put, "{err}");
        server.abort();
        assert_eq!(
            requests.lock().as_slice(),
            ["mkcol /sub/", "put /sub/large.bin"]
        );
    }
}
