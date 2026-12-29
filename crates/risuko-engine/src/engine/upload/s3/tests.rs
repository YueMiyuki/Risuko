use std::sync::Arc;

use super::*;

fn cfg(endpoint: &str, bucket: &str, prefix: &str, path_style: bool) -> S3Config {
    S3Config {
        endpoint: endpoint.into(),
        region: "us-east-1".into(),
        bucket: bucket.into(),
        access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
        secret_access_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
        prefix: prefix.into(),
        force_path_style: path_style,
    }
}

#[test]
fn an_incomplete_or_escaping_configuration_is_refused() {
    let complete = cfg("https://s3.amazonaws.com", "b", "", false);
    assert!(S3Sink::new(complete.clone()).is_ok());
    for endpoint in ["", "not a url"] {
        assert!(S3Sink::new(cfg(endpoint, "b", "", false)).is_err());
    }
    assert!(S3Sink::new(cfg("https://s3.amazonaws.com", "", "", false)).is_err());
    for bad in ["..", "../escape", "uploads/../secret", "a/b/.."] {
        let config = cfg("https://s3.amazonaws.com", "b", bad, true);
        assert!(S3Sink::new(config).is_err(), "{bad}");
    }
    let keyless = S3Config {
        secret_access_key: String::new(),
        ..complete
    };
    assert!(S3Sink::new(keyless).is_err());
}

#[test]
fn the_bucket_goes_into_the_path_or_the_host() {
    let url = |endpoint: &str, path_style| {
        let sink = S3Sink::new(cfg(endpoint, "bkt", "/pre/", path_style)).unwrap();
        sink.object_url("a b.bin").unwrap().to_string()
    };
    assert_eq!(
        url("http://minio.local:9000", true),
        "http://minio.local:9000/bkt/pre/a%20b.bin"
    );
    assert_eq!(
        url("https://s3.amazonaws.com/", false),
        "https://bkt.s3.amazonaws.com/pre/a%20b.bin"
    );
}

#[test]
fn a_blank_region_signs_for_us_east_1() {
    let mut config = cfg("https://s3.amazonaws.com", "bkt", "", true);
    config.region = "   ".into();
    let url = Url::parse("https://s3.amazonaws.com/bkt/file.bin").unwrap();
    let header = authorization(&config, &Method::PUT, &url, UNSIGNED, "20240101T000000Z");
    assert!(header.starts_with(
        "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20240101/us-east-1/s3/aws4_request,SignedHeaders=host;x-amz-content-sha256;x-amz-date,Signature="
    ));
}

#[test]
fn a_request_timeout_answer_is_retried() {
    let retried = |status: StatusCode, body: &str| {
        let error = UploadError::http(status.as_u16(), body);
        retry_timeouts(status, error).retryable
    };
    let timeout = "<Error><Code>RequestTimeout</Code></Error>";
    assert!(retried(StatusCode::BAD_REQUEST, timeout));
    assert!(!retried(
        StatusCode::BAD_REQUEST,
        "<Code>InvalidArgument</Code>"
    ));
    assert!(!retried(StatusCode::FORBIDDEN, timeout));
    for status in [500, 503, 429, 408] {
        assert!(
            retried(StatusCode::from_u16(status).unwrap(), ""),
            "{status}"
        );
    }
}

#[test]
fn credential_error_codes_are_told_apart_from_access_denied() {
    for code in [
        "SignatureDoesNotMatch",
        "InvalidAccessKeyId",
        "ExpiredToken",
    ] {
        let body = format!("<Error><Code>{code}</Code><Message>m</Message></Error>");
        assert!(is_credential_failure(&body), "{code}");
    }
    assert!(!is_credential_failure(
        "<Error><Code>AccessDenied</Code></Error>"
    ));
    assert!(!is_credential_failure(""));
}

#[tokio::test]
async fn a_put_goes_to_the_encoded_key_and_follows_no_redirect() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("payload.bin");
    std::fs::write(&file_path, b"hello").unwrap();

    async fn read_put_request(sock: &mut tokio::net::TcpStream, expected_body: usize) -> String {
        let mut req = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = sock.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            req.extend_from_slice(&buf[..n]);
            if let Some(hdr_end) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                if req.len() >= hdr_end + 4 + expected_body {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&req).into_owned()
    }

    let ok_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ok_port = ok_listener.local_addr().unwrap().port();
    let captured_req = Arc::new(risuko_util::sync::Mutex::new(String::new()));
    let captured_clone = Arc::clone(&captured_req);
    let ok_server = tokio::spawn(async move {
        let (mut sock, _) = ok_listener.accept().await.unwrap();
        *captured_clone.lock() = read_put_request(&mut sock, 5).await;
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let _ = sock.shutdown().await;
    });

    let sink = S3Sink::new(cfg(
        &format!("http://127.0.0.1:{ok_port}"),
        "bkt",
        "/pre/",
        true,
    ))
    .unwrap();
    let control = Control::default();
    let source = Source::open(&file_path).await.unwrap();
    sink.upload(&source, "dir/ sub/file.bin ", &control)
        .await
        .unwrap();
    ok_server.await.unwrap();
    let req_line = captured_req
        .lock()
        .lines()
        .next()
        .unwrap_or_default()
        .to_string();
    assert!(
        req_line.starts_with("PUT /bkt/pre/dir/%20sub/file.bin%20 HTTP/1.1"),
        "{req_line}"
    );

    let redirect_target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_port = redirect_target.local_addr().unwrap().port();
    let redir_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redir_port = redir_listener.local_addr().unwrap().port();
    let redir_server = tokio::spawn(async move {
        let (mut sock, _) = redir_listener.accept().await.unwrap();
        let _ = read_put_request(&mut sock, 5).await;
        let resp = format!(
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{target_port}/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        sock.write_all(resp.as_bytes()).await.unwrap();
        let _ = sock.shutdown().await;
    });

    let redir_sink = S3Sink::new(cfg(
        &format!("http://127.0.0.1:{redir_port}"),
        "bkt",
        "",
        true,
    ))
    .unwrap();
    let err = redir_sink
        .upload(&source, "file.bin", &control)
        .await
        .unwrap_err();
    redir_server.await.unwrap();
    assert!(!err.retryable, "{err:?}");
    assert!(err.message.contains("307"), "{err}");
    assert!(err.message.contains("Location:"), "{err}");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), redirect_target.accept())
            .await
            .is_err(),
        "redirect target must not be contacted"
    );
}

async fn upload_with_complete_and_head(
    answers: &'static [(&'static str, &'static str)],
    head_reply: Option<&'static str>,
) -> (Result<(), UploadError>, Vec<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(risuko_util::sync::Mutex::new(Vec::new()));
    let seen = requests.clone();
    let server = tokio::spawn(async move {
        let mut answers = answers.iter();
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(socket.read_u8().await.unwrap());
            }
            let head = String::from_utf8(head).unwrap();
            let body = head
                .to_ascii_lowercase()
                .lines()
                .find_map(|line| line.strip_prefix("content-length:").map(str::to_string))
                .map_or(0, |value| value.trim().parse().unwrap());
            tokio::io::copy(&mut (&mut socket).take(body), &mut tokio::io::sink())
                .await
                .unwrap();
            let line = head.lines().next().unwrap();
            let method = line.split(' ').next().unwrap().to_string();
            seen.lock().push(method.clone());
            if method == "HEAD" {
                let reply = head_reply
                    .unwrap_or("HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n");
                socket.write_all(reply.as_bytes()).await.unwrap();
                continue;
            }
            let (status, body) = if line.contains("uploads=") {
                ("200 OK", "<UploadId>id</UploadId>")
            } else if method == "PUT" {
                ("200 OK", "")
            } else if method == "POST" {
                *answers.next().unwrap()
            } else {
                ("204 No Content", "")
            };
            let reply = if status.contains("Connection: close") {
                format!("HTTP/1.1 {status}\r\n\r\n{body}")
            } else {
                format!(
                    "HTTP/1.1 {status}\r\nETag: \"e\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            };
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let local_path = dir.path().join("payload.bin");
    std::fs::write(&local_path, b"hello").unwrap();
    let sink = S3Sink::new(cfg(&format!("http://127.0.0.1:{port}"), "bkt", "", true)).unwrap();
    let control = Control::default();
    let source = Source::open(&local_path).await.unwrap();
    let url = sink.url("file.bin").unwrap();
    let result = sink.upload_multipart(&source, &url, &control).await;
    server.abort();
    let requests = requests.lock().clone();
    (result, requests)
}

async fn upload_with_complete_answers(
    answers: &'static [(&'static str, &'static str)],
) -> (Result<(), UploadError>, Vec<String>) {
    upload_with_complete_and_head(answers, None).await
}

#[tokio::test]
async fn a_failed_complete_is_retried_without_sending_the_parts_again() {
    let (result, requests) = upload_with_complete_answers(&[
        ("503 Service Unavailable", ""),
        ("200 OK", "<CompleteMultipartUploadResult/>"),
    ])
    .await;
    result.unwrap();
    assert_eq!(requests, ["POST", "PUT", "POST", "POST"]);
}

#[tokio::test]
async fn an_answer_that_is_cut_off_does_not_count_as_a_finished_upload() {
    let (result, requests) = upload_with_complete_answers(&[
        ("200 OK\r\nTransfer-Encoding: chunked", "20\r\n<Err"),
        ("200 OK", "<CompleteMultipartUploadResult/>"),
    ])
    .await;
    result.unwrap();
    assert_eq!(requests, ["POST", "PUT", "POST", "POST"]);

    let (result, requests) = upload_with_complete_answers(&[
        ("200 OK\r\nTransfer-Encoding: chunked", "20\r\n<Com"),
        ("404 Not Found", "<Error><Code>NoSuchUpload</Code></Error>"),
    ])
    .await;
    result.unwrap();
    assert_eq!(requests, ["POST", "PUT", "POST", "POST", "HEAD"]);
}

#[tokio::test]
async fn no_such_upload_after_cutoff_fails_unless_head_confirms_size() {
    for head_reply in [
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\n",
    ] {
        let (result, requests) = upload_with_complete_and_head(
            &[
                ("200 OK\r\nTransfer-Encoding: chunked", "20\r\n<Com"),
                ("404 Not Found", "<Error><Code>NoSuchUpload</Code></Error>"),
            ],
            Some(head_reply),
        )
        .await;
        let err = result.unwrap_err();
        assert!(err.retryable, "{err}");
        assert_eq!(requests, ["POST", "PUT", "POST", "POST", "HEAD", "DELETE"]);
    }
}

#[tokio::test]
async fn truncated_close_delimited_complete_body_is_treated_as_cut_off() {
    let (result, requests) = upload_with_complete_answers(&[
        ("200 OK\r\nConnection: close", "<CompleteMultipart"),
        ("200 OK", "<CompleteMultipartUploadResult/>"),
    ])
    .await;
    result.unwrap();
    assert_eq!(requests, ["POST", "PUT", "POST", "POST"]);
}

#[tokio::test]
async fn cancelling_during_complete_multipart_returns_cancelled_immediately() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let complete_entered = Arc::new(tokio::sync::Notify::new());
    let entered = complete_entered.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let entered = entered.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    let Ok(b) = socket.read_u8().await else {
                        return;
                    };
                    head.push(b);
                }
                let head = String::from_utf8(head).unwrap();
                let body = head
                    .to_ascii_lowercase()
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:").map(str::to_string))
                    .map_or(0, |value| value.trim().parse().unwrap());
                let _ =
                    tokio::io::copy(&mut (&mut socket).take(body), &mut tokio::io::sink()).await;
                let line = head.lines().next().unwrap();
                let method = line.split(' ').next().unwrap();
                if method == "POST" && !line.contains("uploads=") {
                    entered.notify_one();
                    std::future::pending::<()>().await;
                }
                let reply = if line.contains("uploads=") {
                    "HTTP/1.1 200 OK\r\nContent-Length: 23\r\nConnection: close\r\n\r\n<UploadId>id</UploadId>"
                } else if method == "DELETE" {
                    "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                } else {
                    "HTTP/1.1 200 OK\r\nETag: \"e\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                };
                let _ = socket.write_all(reply.as_bytes()).await;
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let local_path = dir.path().join("payload.bin");
    std::fs::write(&local_path, b"hello").unwrap();
    let sink = S3Sink::new(cfg(&format!("http://127.0.0.1:{port}"), "bkt", "", true)).unwrap();
    let control = Control::default();
    let cancel = control.cancel.clone();
    let source = Source::open(&local_path).await.unwrap();
    let url = sink.url("file.bin").unwrap();

    let trigger = tokio::spawn(async move {
        complete_entered.notified().await;
        cancel.cancel();
    });
    let err = tokio::time::timeout(
        Duration::from_secs(5),
        sink.upload_multipart(&source, &url, &control),
    )
    .await
    .expect("complete_multipart must cancel promptly")
    .unwrap_err();
    trigger.await.unwrap();
    server.abort();
    assert!(!err.retryable, "{err}");
    assert_eq!(err.message, "cancelled");
}

#[tokio::test]
async fn an_upload_gone_after_a_lost_answer_reports_the_first_failure() {
    let (result, requests) = upload_with_complete_answers(&[
        ("500 Internal Server Error", ""),
        ("404 Not Found", "<Error><Code>NoSuchUpload</Code></Error>"),
    ])
    .await;
    let error = result.unwrap_err();
    assert!(error.retryable, "{error}");
    assert!(error.message.contains("500"), "{error}");
    assert_eq!(requests, ["POST", "PUT", "POST", "POST", "DELETE"]);
}
