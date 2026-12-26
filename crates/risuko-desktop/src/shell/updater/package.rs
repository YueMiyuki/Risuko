use std::path::{Path, PathBuf};
use std::time::Duration;

use risuko_http::{Client, Url};
use tokio::io::AsyncWriteExt as _;

use super::{signature, update_client, UpdateInfo, UPDATER_PUBKEY};

impl UpdateInfo {
    fn package_name(&self, url: &Url) -> Result<String, String> {
        let platform = match std::env::consts::OS {
            "macos" => "darwin",
            "windows" => "win32",
            other => other,
        };
        let arch = match std::env::consts::ARCH {
            "aarch64" => "arm64",
            "x86_64" => "x64",
            "x86" => "ia32",
            other => other,
        };
        let version = self.version.trim().trim_start_matches(['v', 'V']);
        let name = url
            .path_segments()
            .and_then(|mut s| s.next_back())
            .unwrap_or("");
        let prefix = format!("Risuko_{version}_{platform}_{arch}.");
        if url.scheme() != "https"
            || !version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b))
            || !matches!(
                (platform, name.strip_prefix(&prefix)),
                ("darwin", Some("app.tar.gz"))
                    | ("win32", Some("setup.exe"))
                    | ("linux", Some("AppImage" | "AppImage.tar.gz"))
            )
        {
            return Err("Unexpected update package for this platform".into());
        }
        Ok(name.to_owned())
    }
}

pub(crate) enum DownloadError {
    Signature,
    Other(String),
}

impl From<String> for DownloadError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

// no total deadline: the body of a large package may take minutes on a slow link
async fn request_package(client: &Client, url: Url) -> Result<risuko_http::Response, String> {
    tokio::time::timeout(Duration::from_secs(30), client.get(url).send())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

pub(crate) async fn download_update(
    info: UpdateInfo,
    directory: &Path,
    proxy: Option<&str>,
    mut progress: impl FnMut(u8),
) -> Result<PathBuf, DownloadError> {
    const MAX_SIZE: u64 = 1024 * 1024 * 1024;
    let url = Url::parse(&info.url).map_err(|e| e.to_string())?;
    let filename = info.package_name(&url)?;
    let destination = directory.join(&filename);
    if destination.try_exists().map_err(|e| e.to_string())? {
        return Err(format!("File already exists: {}", destination.display()).into());
    }
    let key = signature::decode_pubkey(UPDATER_PUBKEY).map_err(|_| DownloadError::Signature)?;
    let sig = signature::decode_signature(info.signature.as_deref().unwrap_or_default())
        .map_err(|_| DownloadError::Signature)?;
    signature::check_comment(sig.trusted_comment(), &filename, &info.version)
        .map_err(|_| DownloadError::Signature)?;
    let mut verifier = key
        .verify_stream(&sig)
        .map_err(|_| DownloadError::Signature)?;
    let mut response = request_package(&update_client(proxy)?, url).await?;
    if response.status() != risuko_http::StatusCode::OK {
        return Err(format!("Update server returned HTTP {}", response.status()).into());
    }
    let total = response.content_length().filter(|&n| n > 0);
    if total.is_some_and(|n| n > MAX_SIZE) {
        return Err("Update package is too large".to_owned().into());
    }
    let (file, temp) = tempfile::NamedTempFile::new_in(directory)
        .map_err(|e| e.to_string())?
        .into_parts();
    let mut file = tokio::io::BufWriter::new(tokio::fs::File::from_std(file));
    let mut received = 0_u64;
    let mut last_percent = 0;
    if total.is_some() {
        progress(0);
    }
    while let Some(chunk) = tokio::time::timeout(Duration::from_secs(60), response.chunk())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?
    {
        received += chunk.len() as u64;
        if received > total.unwrap_or(MAX_SIZE) {
            return Err("Update exceeds expected size".to_owned().into());
        }
        verifier.update(&chunk);
        file.write_all(&chunk).await.map_err(|e| e.to_string())?;
        if let Some(total) = total {
            let percent = ((received * 100 + total / 2) / total).min(99) as u8;
            if percent != last_percent {
                progress(percent);
                last_percent = percent;
            }
        }
    }
    if total.is_some_and(|n| n != received) {
        return Err("Incomplete update package".to_owned().into());
    }
    verifier.finalize().map_err(|_| DownloadError::Signature)?;
    file.flush().await.map_err(|e| e.to_string())?;
    drop(file);
    #[cfg(target_os = "linux")]
    if filename.ends_with(".AppImage") {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = std::fs::metadata(&temp)
            .map_err(|e| e.to_string())?
            .permissions();
        perms.set_mode(perms.mode() | 0o100);
        std::fs::set_permissions(&temp, perms).map_err(|e| e.to_string())?;
    }
    temp.persist_noclobber(&destination)
        .map_err(|e| e.to_string())?;
    Ok(destination)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use risuko_http::Url;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::{request_package, update_client};

    async fn local_server() -> (TcpListener, Url) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/package", listener.local_addr().unwrap());
        (listener, Url::parse(&url).unwrap())
    }

    #[tokio::test]
    async fn a_slow_update_body_has_no_total_deadline() {
        let (listener, url) = local_server().await;
        let (resume, resumed) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = socket.read(&mut [0; 1024]).await.unwrap();
            let head = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\na";
            socket.write_all(head).await.unwrap();
            resumed.await.unwrap();
            socket.write_all(b"b").await.unwrap();
        });
        let client = update_client(None).unwrap();
        let mut response = request_package(&client, url).await.unwrap();
        assert_eq!(&response.chunk().await.unwrap().unwrap()[..], b"a");

        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(600)).await;
        tokio::time::resume();
        resume.send(()).unwrap();

        assert_eq!(&response.chunk().await.unwrap().unwrap()[..], b"b");
    }

    #[tokio::test(start_paused = true)]
    async fn an_unanswered_update_request_times_out() {
        let (_listener, url) = local_server().await;
        let client = update_client(None).unwrap();
        let started = tokio::time::Instant::now();
        let request = request_package(&client, url);
        let outcome = tokio::time::timeout(Duration::from_secs(3600), request).await;
        assert!(outcome.unwrap().is_err());
        assert!(started.elapsed() < Duration::from_secs(60));
    }
}
