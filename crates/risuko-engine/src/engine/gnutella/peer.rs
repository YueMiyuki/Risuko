use std::path::{Path, PathBuf};

use sha1::{Digest, Sha1};
use tokio_util::sync::CancellationToken;

use super::types::GnutellaError;

pub(crate) async fn finalize_part(
    part_path: &Path,
    out_path: &Path,
    auto_rename: bool,
) -> Result<PathBuf, GnutellaError> {
    let (final_path, reserved) = match (auto_rename, out_path.parent(), out_path.file_name()) {
        (true, Some(dir), Some(name)) => (
            crate::engine::util::reserve_unique_path(dir, &name.to_string_lossy())
                .map_err(GnutellaError::Network)?,
            true,
        ),
        _ => (out_path.to_path_buf(), false),
    };
    let published = match crate::engine::util::flush_file(part_path).await {
        Ok(()) => tokio::fs::rename(part_path, &final_path).await,
        Err(e) => Err(e),
    };
    if let Err(e) = published {
        if reserved {
            let _ = tokio::fs::remove_file(&final_path).await;
        }
        return Err(e.into());
    }
    Ok(final_path)
}

pub(crate) fn part_path_for(out_path: &Path) -> PathBuf {
    let mut name = out_path.as_os_str().to_owned();
    name.push(".part");
    PathBuf::from(name)
}

pub(super) fn parse_content_range(value: &str) -> Option<(u64, u64, Option<u64>)> {
    let (unit, spec) = value.trim().split_at_checked(5)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let spec = spec.trim_start();
    let (range, total) = spec.split_once('/')?;
    let (first, last) = range.split_once('-')?;
    Some((
        first.trim().parse().ok()?,
        last.trim().parse().ok()?,
        total.trim().parse().ok(),
    ))
}

pub(super) fn expected_tree_root(urn: &str) -> Option<[u8; 24]> {
    let lower = urn.trim().to_ascii_lowercase();
    let (_, root) = lower.strip_prefix("urn:bitprint:")?.split_once('.')?;
    crate::engine::adc::proto::base32_hash(root)
}

pub(super) fn expected_sha1(urn: &str) -> Option<[u8; 20]> {
    let lower = urn.trim().to_ascii_lowercase();
    let rest = lower
        .strip_prefix("urn:sha1:")
        .or_else(|| lower.strip_prefix("urn:bitprint:"))?;
    let b32 = rest.split('.').next()?;
    if b32.len() != 32 {
        return None;
    }
    let mut out = [0u8; 20];
    let (mut acc, mut bits, mut idx) = (0u32, 0u32, 0usize);
    for b in b32.bytes() {
        let v = match b {
            b'a'..=b'z' => b - b'a',
            b'2'..=b'7' => b - b'2' + 26,
            _ => return None,
        };
        acc = (acc << 5) | v as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out[idx] = (acc >> bits) as u8;
            idx += 1;
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

pub(super) async fn hash_file(
    path: &Path,
    cancel: &CancellationToken,
) -> Result<[u8; 20], GnutellaError> {
    let path = path.to_path_buf();
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut file = std::fs::File::open(&path)?;
        let mut hasher = Sha1::new();
        let mut buf = vec![0u8; 1024 * 1024];
        loop {
            if cancel.is_cancelled() {
                return Err(GnutellaError::Network("cancelled".into()));
            }
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        Ok(hasher.finalize().into())
    })
    .await
    .map_err(|error| GnutellaError::Network(error.to_string()))?
}

#[cfg(test)]
pub(super) mod testing {
    use sha1::{Digest, Sha1};

    pub fn b32(bytes: &[u8]) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        let (mut acc, mut bits, mut out) = (0u32, 0u32, String::new());
        for &b in bytes {
            acc = (acc << 8) | b as u32;
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                out.push(A[((acc >> bits) & 31) as usize] as char);
            }
        }
        out
    }

    pub fn urn_of(data: &[u8]) -> String {
        format!("urn:sha1:{}", b32(&Sha1::digest(data)))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::super::swarm;
    use super::super::types::SourceAddr;
    use super::testing::{b32, urn_of};
    use super::*;

    async fn serve(response: Vec<u8>) -> (u16, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req = Vec::new();
            let mut b = [0u8; 1024];
            while !req.ends_with(b"\r\n\r\n") {
                let n = sock.read(&mut b).await.unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&b[..n]);
            }
            sock.write_all(&response).await.unwrap();
            sock.shutdown().await.ok();
            String::from_utf8_lossy(&req).into_owned()
        });
        (port, task)
    }

    async fn fetch_with(
        port: u16,
        urn: &str,
        size: u64,
        out: &Path,
        auto_rename: bool,
        completed: Arc<AtomicU64>,
    ) -> Result<PathBuf, GnutellaError> {
        swarm::fetch(
            swarm::SwarmFetch {
                sources: vec![SourceAddr::n2r("127.0.0.1".into(), port, urn)],
                urn,
                file_size: size,
                out_path: out,
                auto_rename,
                tuning: swarm::Tuning {
                    segment: 1 << 20,
                    retry_base: Duration::from_millis(10),
                },
            },
            completed,
            Arc::new(AtomicU32::new(0)),
            CancellationToken::new(),
            risuko_http::ProxyConnector::direct(),
        )
        .await
    }

    async fn fetch(port: u16, urn: &str, size: u64, out: &Path) -> Result<PathBuf, GnutellaError> {
        fetch_with(port, urn, size, out, true, Arc::new(AtomicU64::new(0))).await
    }

    #[tokio::test]
    async fn an_existing_file_is_kept_and_the_download_gets_a_new_name() {
        let data = b"fresh download".to_vec();
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("report.docx");
        std::fs::write(&out, b"mine").unwrap();
        let mut resp =
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", data.len()).into_bytes();
        resp.extend_from_slice(&data);
        let (port, srv) = serve(resp).await;
        let saved = fetch(port, &urn_of(&data), data.len() as u64, &out)
            .await
            .unwrap();
        srv.await.unwrap();
        assert_eq!(saved, dir.path().join("report.1.docx"));
        assert_eq!(std::fs::read(&out).unwrap(), b"mine");
        assert_eq!(std::fs::read(&saved).unwrap(), data);
    }

    #[tokio::test]
    async fn without_auto_renaming_the_download_replaces_the_existing_file() {
        let data = b"fresh download".to_vec();
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("report.docx");
        std::fs::write(&out, b"mine").unwrap();
        let mut resp =
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", data.len()).into_bytes();
        resp.extend_from_slice(&data);
        let (port, srv) = serve(resp).await;
        let saved = fetch_with(
            port,
            &urn_of(&data),
            data.len() as u64,
            &out,
            false,
            Arc::new(AtomicU64::new(0)),
        )
        .await
        .unwrap();
        srv.await.unwrap();
        assert_eq!(saved, out);
        assert_eq!(std::fs::read(&out).unwrap(), data);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn a_failed_rename_releases_the_name_it_reserved() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("report.docx");
        let missing_part = dir.path().join("gone.part");
        finalize_part(&missing_part, &out, true).await.unwrap_err();
        assert!(!out.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_failed_rename_leaves_an_existing_file_alone_when_not_reserving() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("report.docx");
        std::fs::write(&out, b"mine").unwrap();
        finalize_part(&dir.path().join("gone.part"), &out, false)
            .await
            .unwrap_err();
        assert_eq!(std::fs::read(&out).unwrap(), b"mine");
    }

    #[test]
    fn base32_sha1_round_trip() {
        let digest = Sha1::digest(b"hello");
        let urn = format!("urn:bitprint:{}.TIGERPART", b32(&digest));
        assert_eq!(expected_sha1(&urn).unwrap().as_slice(), digest.as_slice());
        assert!(expected_sha1("urn:sha1:SHORT").is_none());
        let root = [9u8; 24];
        let both = format!(
            "urn:bitprint:{}.{}",
            b32(&digest),
            crate::engine::adc::proto::base32(&root)
        );
        assert_eq!(expected_tree_root(&both), Some(root));
        assert_eq!(expected_tree_root(&both.to_ascii_uppercase()), Some(root));
        assert_eq!(expected_tree_root(&urn), None);
        assert_eq!(expected_tree_root("urn:sha1:ABC"), None);
    }

    #[test]
    fn content_range_parsing() {
        assert_eq!(parse_content_range("bytes 5-9/10"), Some((5, 9, Some(10))));
        assert_eq!(parse_content_range("bytes 5-9/*"), Some((5, 9, None)));
        assert_eq!(parse_content_range("items 5-9/10"), None);
        assert_eq!(parse_content_range("Bytes 5-9/10"), Some((5, 9, Some(10))));
        assert_eq!(parse_content_range("by"), None);
    }

    #[tokio::test]
    async fn accepts_lf_only_headers_and_verifies_hash() {
        let data = b"gnutella payload".to_vec();
        let mut resp = format!("HTTP/1.1 200 OK\nContent-Length: {}\n\n", data.len()).into_bytes();
        resp.extend_from_slice(&data);
        let (port, srv) = serve(resp).await;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        fetch(port, &urn_of(&data), data.len() as u64, &out)
            .await
            .unwrap();
        srv.await.unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), data);
        assert!(!part_path_for(&out).exists());
    }

    #[tokio::test]
    async fn rejects_short_length_and_hash_mismatch() {
        let data = b"0123456789".to_vec();
        let mut resp = b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n012345678".to_vec();
        let (port, _srv) = serve(std::mem::take(&mut resp)).await;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let err = fetch(port, &urn_of(&data), 10, &out).await.unwrap_err();
        assert!(err.to_string().contains("content-length mismatch"), "{err}");
        assert!(!out.exists());

        let mut resp = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n".to_vec();
        resp.extend_from_slice(b"9876543210");
        let (port, _srv) = serve(resp).await;
        let err = fetch(port, &urn_of(&data), 10, &out).await.unwrap_err();
        assert!(err.to_string().contains("sha1 mismatch"), "{err}");
        assert!(!out.exists() && !part_path_for(&out).exists());
    }

    #[tokio::test]
    async fn resumes_from_part_file_with_range() {
        let data = b"0123456789abcdef".to_vec();
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        std::fs::write(part_path_for(&out), &data[..6]).unwrap();
        let mut resp = b"HTTP/1.1 206 Partial Content\r\nContent-Length: 10\r\nContent-Range: bytes 6-15/16\r\n\r\n".to_vec();
        resp.extend_from_slice(&data[6..]);
        let (port, srv) = serve(resp).await;
        let completed = Arc::new(AtomicU64::new(0));
        fetch_with(port, &urn_of(&data), 16, &out, true, completed.clone())
            .await
            .unwrap();
        assert!(srv.await.unwrap().contains("Range: bytes=6-"));
        assert_eq!(std::fs::read(&out).unwrap(), data);
        assert_eq!(completed.load(Ordering::Relaxed), 16);
    }

    #[tokio::test]
    async fn restarts_when_peer_ignores_range() {
        let data = b"0123456789abcdef".to_vec();
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        std::fs::write(part_path_for(&out), b"stale!").unwrap();
        let mut resp = b"HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\n".to_vec();
        resp.extend_from_slice(&data);
        let (port, _srv) = serve(resp).await;
        fetch(port, &urn_of(&data), 16, &out).await.unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), data);
    }

    #[tokio::test]
    async fn reads_close_delimited_body() {
        let data = b"no length header".to_vec();
        let mut resp = b"HTTP/1.1 200 OK\r\n\r\n".to_vec();
        resp.extend_from_slice(&data);
        let (port, _srv) = serve(resp).await;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        fetch(port, &urn_of(&data), data.len() as u64, &out)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), data);
    }
}
