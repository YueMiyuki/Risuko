use std::path::PathBuf;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use risuko_http::{Client, ClientBuilder, StatusCode, Url};

use super::sink::{
    ensure_local_readable, run_with_stall, validate_remote_base_path, validate_remote_relative,
    Heartbeat, UploadControl, UploadError, UploadFile, UploadSink, WebdavConfig,
    UPLOAD_STALL_TIMEOUT,
};
use crate::engine::util::ERROR_SNIPPET_BYTES;

const PRECREATE_DIRS_MIN_SIZE: u64 = 16 * 1024 * 1024;

pub struct WebdavSink {
    cfg: WebdavConfig,
    client: Client,
    base_url: Url,
}

impl WebdavSink {
    pub fn new(cfg: WebdavConfig) -> Result<Self, String> {
        let endpoint = cfg.endpoint.trim_end_matches('/').to_string();
        if endpoint.is_empty() {
            return Err("WebDAV endpoint is empty".into());
        }

        let base_url = Url::parse(&format!("{endpoint}/"))
            .map_err(|e| format!("Invalid WebDAV endpoint URL: {e}"))?;

        validate_remote_base_path(&cfg.base_path)?;
        let client = ClientBuilder::new()
            .connect_timeout(Duration::from_secs(30))
            .redirect(risuko_http::Policy::none())
            .danger_accept_invalid_certs(cfg.insecure)
            .user_agent("risuko/upload")
            .build()
            .map_err(|e| format!("Failed to build HTTP client: {e}"))?;

        Ok(Self {
            cfg,
            client,
            base_url,
        })
    }

    fn auth_header(&self) -> Option<String> {
        if self.cfg.username.is_empty() && self.cfg.password.is_empty() {
            return None;
        }
        let raw = format!("{}:{}", self.cfg.username, self.cfg.password);
        Some(format!("Basic {}", STANDARD.encode(raw)))
    }

    fn resolve(&self, remote_relative: &str) -> Result<Url, String> {
        use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
        const PATH_SAFE: &AsciiSet = &NON_ALPHANUMERIC
            .remove(b'-')
            .remove(b'_')
            .remove(b'.')
            .remove(b'~')
            .remove(b'/');

        let safe_rel = validate_remote_relative(remote_relative)?;
        let combined = if self.cfg.base_path.trim_matches('/').is_empty() {
            safe_rel
        } else {
            format!("{}/{}", self.cfg.base_path.trim_matches('/'), safe_rel)
        };
        let encoded = utf8_percent_encode(&combined, PATH_SAFE).to_string();
        self.base_url
            .join(&encoded)
            .map_err(|e| format!("Invalid remote path '{combined}': {e}"))
    }

    async fn put_file(
        &self,
        target: &Url,
        file: &UploadFile,
        ctl: &UploadControl,
    ) -> Result<risuko_http::Response, UploadError> {
        let path: PathBuf = file.local_path.clone();
        let total = file.size;
        let progress = ctl.clone();
        let hb = Heartbeat::new();
        let hb_cb = hb.clone();
        let body = risuko_http::file_stream_body_with_progress(
            path.clone(),
            move |sent| {
                hb_cb.touch();
                progress.report(sent.min(total), total)
            },
            Some(ctl.cancel.clone()),
        );

        let mut req = self
            .client
            .put(target.as_str())
            .stream_body(body)
            .header("content-length", file.size.to_string());
        if let Some(auth) = self.auth_header() {
            req = req.header("authorization", auth);
        }

        let send_fut = async { req.send().await.map_err(|e| format!("PUT failed: {e}")) };
        let resp = tokio::select! {
            _ = ctl.cancel.cancelled() => return Err(UploadError::fatal("cancelled")),
            r = run_with_stall(send_fut, &hb, UPLOAD_STALL_TIMEOUT) => r.map_err(UploadError::transient)?,
        };

        Ok(resp)
    }

    async fn ensure_parent_dirs(&self, target: &Url) -> Result<(), UploadError> {
        let base_path = self.base_url.path().trim_end_matches('/');
        let target_path = target.path();
        let rel = target_path.strip_prefix(base_path).unwrap_or(target_path);
        let mut segments: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
        segments.pop();
        if segments.is_empty() {
            return Ok(());
        }

        let mut accum = String::new();
        for seg in &segments {
            accum.push('/');
            accum.push_str(seg);
            let mut url = self.base_url.clone();
            url.set_path(&format!("{base_path}{accum}/"));

            let mut req = self
                .client
                .request(
                    risuko_http::Method::from_bytes(b"MKCOL").expect("MKCOL is a valid HTTP token"),
                    url.as_str(),
                )
                .timeout(Duration::from_secs(30));
            if let Some(auth) = self.auth_header() {
                req = req.header("authorization", auth);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| UploadError::transient(format!("MKCOL: {e}")))?;
            let status = resp.status();
            if !matches!(
                status,
                StatusCode::CREATED | StatusCode::METHOD_NOT_ALLOWED | StatusCode::OK
            ) {
                let body = resp.snippet(ERROR_SNIPPET_BYTES).await;
                return Err(UploadError::http(
                    status.as_u16(),
                    format!("MKCOL {} failed with status {}: {}", url, status, body),
                ));
            }
        }
        Ok(())
    }
}

impl UploadSink for WebdavSink {
    fn upload<'a>(
        &'a self,
        file: &'a UploadFile,
        ctl: &'a UploadControl,
    ) -> super::sink::UploadFuture<'a> {
        Box::pin(async move {
            let target = self
                .resolve(&file.remote_relative)
                .map_err(UploadError::fatal)?;

            if ctl.cancel.is_cancelled() {
                return Err(UploadError::fatal("cancelled"));
            }
            ensure_local_readable(&file.local_path).await?;

            let mut created_parents = false;
            // a 409 can arrive only after the whole body was sent
            if file.size >= PRECREATE_DIRS_MIN_SIZE {
                tokio::select! {
                    _ = ctl.cancel.cancelled() => return Err(UploadError::fatal("cancelled")),
                    made = self.ensure_parent_dirs(&target) => {
                        created_parents = made.is_ok();
                        if let Err(e) = made {
                            tracing::debug!("WebDAV folders for {target} not created ahead: {e}");
                        }
                    }
                }
            }

            loop {
                let resp = match self.put_file(&target, file, ctl).await {
                    Ok(r) => r,
                    Err(e) if e.retryable && !created_parents && !ctl.cancel.is_cancelled() => {
                        created_parents = true;
                        if self.ensure_parent_dirs(&target).await.is_err() {
                            return Err(e);
                        }
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                let status = resp.status();
                if matches!(status, StatusCode::CONFLICT | StatusCode::NOT_FOUND)
                    && !created_parents
                {
                    created_parents = true;
                    self.ensure_parent_dirs(&target).await?;
                    continue;
                }
                if !status.is_success() {
                    let location = resp
                        .headers()
                        .get("location")
                        .and_then(|v| v.to_str().ok())
                        .map(|l| format!(" (Location: {l})"))
                        .unwrap_or_default();
                    let body = resp.snippet(ERROR_SNIPPET_BYTES).await;
                    return Err(UploadError::http(
                        status.as_u16(),
                        format!("PUT {} returned {}{}: {}", target, status, location, body),
                    ));
                }
                break;
            }

            ctl.report(file.size, file.size);

            Ok(target.to_string())
        })
    }

    fn test<'a>(&'a self) -> super::sink::TestFuture<'a> {
        Box::pin(async move {
            let mut req = self
                .client
                .request(risuko_http::Method::OPTIONS, self.base_url.as_str())
                .timeout(Duration::from_secs(15));
            if let Some(auth) = self.auth_header() {
                req = req.header("authorization", auth);
            }
            let resp = req.send().await.map_err(|e| format!("OPTIONS: {e}"))?;
            let status = resp.status();
            if !status.is_success() {
                return Err(format!("WebDAV server returned {}", status));
            }
            if !resp.headers().contains_key("dav") {
                tracing::warn!("WebDAV test: server reachable but missing DAV header");
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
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
    fn empty_endpoint_rejected() {
        let res = WebdavSink::new(cfg("", ""));
        assert!(res.is_err());
        assert!(res.err().unwrap().to_lowercase().contains("endpoint"));
    }

    #[test]
    fn malformed_endpoint_rejected() {
        let res = WebdavSink::new(cfg("not a url", ""));
        assert!(res.is_err());
        assert!(res.err().unwrap().to_lowercase().contains("invalid"));
    }

    #[test]
    fn resolve_no_base_path() {
        let s = WebdavSink::new(cfg("https://dav.example.com", "")).unwrap();
        let u = s.resolve("foo/bar.bin").unwrap();
        assert_eq!(u.as_str(), "https://dav.example.com/foo/bar.bin");
    }

    #[test]
    fn resolve_with_base_path() {
        let s = WebdavSink::new(cfg("https://dav.example.com", "uploads")).unwrap();
        let u = s.resolve("a/b.bin").unwrap();
        assert_eq!(u.as_str(), "https://dav.example.com/uploads/a/b.bin");
    }

    #[test]
    fn resolve_strips_leading_and_trailing_slashes() {
        let s = WebdavSink::new(cfg("https://dav.example.com/", "/uploads/")).unwrap();
        let u = s.resolve("/file.bin").unwrap();
        assert_eq!(u.as_str(), "https://dav.example.com/uploads/file.bin");
    }

    #[test]
    fn resolve_percent_encodes_special_chars() {
        let s = WebdavSink::new(cfg("https://dav.example.com", "")).unwrap();
        let u = s.resolve("dir/hello world.mp4").unwrap();
        assert!(
            u.as_str().contains("hello%20world.mp4"),
            "got {}",
            u.as_str()
        );
    }

    #[test]
    fn resolve_preserves_path_separators() {
        let s = WebdavSink::new(cfg("https://dav.example.com", "")).unwrap();
        let u = s.resolve("a/b/c.bin").unwrap();
        assert_eq!(u.as_str(), "https://dav.example.com/a/b/c.bin");
    }

    #[test]
    fn auth_header_none_when_no_credentials() {
        let s = WebdavSink::new(cfg("https://dav.example.com", "")).unwrap();
        assert!(s.auth_header().is_none());
    }

    #[tokio::test]
    async fn a_missing_local_file_fails_the_upload_without_a_retry() {
        let dir = tempfile::tempdir().unwrap();
        let sink = WebdavSink::new(cfg("http://127.0.0.1:9", "")).unwrap();
        let (tx, _rx) = tokio::sync::watch::channel(super::super::sink::UploadProgress {
            uploaded: 0,
            total: 0,
        });
        let ctl = UploadControl {
            cancel: tokio_util::sync::CancellationToken::new(),
            progress: tx,
        };
        let file = UploadFile {
            local_path: dir.path().join("gone.bin"),
            remote_relative: "gone.bin".into(),
            size: 10,
        };
        let err = sink.upload(&file, &ctl).await.unwrap_err();
        assert!(!err.retryable, "{err}");
        assert!(err.message.starts_with("open "), "{err}");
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
        let (tx, _rx) = tokio::sync::watch::channel(super::super::sink::UploadProgress {
            uploaded: 0,
            total: 0,
        });
        let ctl = UploadControl {
            cancel: tokio_util::sync::CancellationToken::new(),
            progress: tx,
        };
        let file = UploadFile {
            local_path,
            remote_relative: "sub/file.bin".into(),
            size,
        };
        sink.upload(&file, &ctl).await.unwrap();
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

    #[test]
    fn auth_header_basic_encoding() {
        let mut c = cfg("https://dav.example.com", "");
        c.username = "Aladdin".into();
        c.password = "open sesame".into();
        let s = WebdavSink::new(c).unwrap();
        assert_eq!(
            s.auth_header().unwrap(),
            "Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ=="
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
                        let reply = "HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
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
                        let reply = "HTTP/1.1 409 Conflict\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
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
            let (tx, _rx) = tokio::sync::watch::channel(super::super::sink::UploadProgress {
                uploaded: 0,
                total: 0,
            });
            let ctl = UploadControl {
                cancel: tokio_util::sync::CancellationToken::new(),
                progress: tx,
            };
            let file = UploadFile {
                local_path,
                remote_relative: "sub/large.bin".into(),
                size: PRECREATE_DIRS_MIN_SIZE,
            };
            let err = sink.upload(&file, &ctl).await.unwrap_err();
            assert_eq!(err.retryable, drop_put, "{err}");
            server.abort();
            assert_eq!(
                requests.lock().as_slice(),
                ["mkcol /sub/", "put /sub/large.bin"]
            );
        }
    }
}
