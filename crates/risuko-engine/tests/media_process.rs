#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use risuko_engine::engine::media::run_media_download;
use tokio_util::sync::CancellationToken;

const FAKE_YT_DLP: &str = r#"#!/bin/sh
for last; do :; done
case "$last" in
  --version) echo 2026.01.01 ;;
  */latin1)
    case "$*" in *"--retry-sleep fragment:"*) ;; *) exit 1 ;; esac
    printf '__YTDEST__/videos/Caf\351.mp4\r\n'
    printf 'warning: \351\n' >&2 ;;
  */orphan)
    set -m
    sleep 30 &
    printf '__YTDEST__/videos/a.mp4\n'
    wait ;;
esac
"#;

fn install_fake_yt_dlp() {
    static FAKE: OnceLock<tempfile::TempDir> = OnceLock::new();
    FAKE.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("yt-dlp");
        std::fs::write(&script, FAKE_YT_DLP).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::var_os("PATH").unwrap_or_default();
        let paths = std::iter::once(dir.path().to_path_buf()).chain(std::env::split_paths(&path));
        std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
        dir
    });
}

async fn download(
    url: &str,
    token: CancellationToken,
    destination: tokio::sync::watch::Sender<String>,
) -> Result<std::path::PathBuf, String> {
    run_media_download(
        url,
        "",
        "",
        &serde_json::Map::new(),
        0,
        Arc::default(),
        Arc::default(),
        Arc::default(),
        Arc::default(),
        token,
        destination,
    )
    .await
}

#[tokio::test]
async fn output_that_is_not_utf8_does_not_end_the_download() {
    install_fake_yt_dlp();
    let (destination, _) = tokio::sync::watch::channel(String::new());
    let path = download(
        "http://127.0.0.1:9/latin1",
        CancellationToken::new(),
        destination,
    )
    .await
    .unwrap();
    assert_eq!(path, std::path::PathBuf::from("/videos/Caf\u{fffd}.mp4"));
}

#[tokio::test]
async fn pausing_returns_while_another_process_still_holds_the_pipes() {
    install_fake_yt_dlp();
    let (destination, mut started) = tokio::sync::watch::channel(String::new());
    let token = CancellationToken::new();
    let stop = token.clone();
    tokio::spawn(async move {
        let _ = started.changed().await;
        stop.cancel();
    });
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        download("http://127.0.0.1:9/orphan", token, destination),
    )
    .await
    .expect("a pause must not wait for a process that survived it");
    assert_eq!(result, Err("cancelled".to_string()));
}
