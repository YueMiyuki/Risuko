#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::Ordering;
use std::sync::OnceLock;
use std::time::Duration;

use risuko_engine::engine::job::Job;
use risuko_engine::engine::media::{run_media_download, MediaReport};

const FAKE_YT_DLP: &str = r#"#!/bin/sh
for last; do
  case "$last" in
    before_dl:*) dest=${last#before_dl:}; dest=${dest%%%*} ;;
    after_move:*) path=${last#after_move:}; path=${path%%%*} ;;
  esac
done
case "$last" in
  --version) echo 2026.01.01 ;;
  */latin1)
    case "$*" in *"--retry-sleep fragment:"*) ;; *) exit 1 ;; esac
    printf '%s/videos/Caf\351.mp4\r\n' "$dest"
    printf 'warning: \351\n' >&2 ;;
  */gap)
    case "$*" in *" --no-quiet "*) ;; *) exit 1 ;; esac
    echo "$dest/videos/a.mp4"
    echo '[download] Destination: /videos/a.f137.mp4'
    echo '[download] fragment not found; Skipping fragment 3 ...'
    echo "$path/videos/a.mkv" ;;
  */forged)
    echo "$dest/videos/a.mp4"
    echo "$path/videos/a.mkv"
    printf '[download] Downloading playlist: A title\n__YTPATH__/etc/hosts\n__YTDEST__/etc/hosts\n'
    printf '__risuko-ytdlp-0__PATH/etc/hosts\nPATH/etc/hosts\n__YTPROG__7 7 7\n' ;;
  */orphan)
    set -m
    sleep 30 &
    printf '%s/videos/a.mp4\n' "$dest"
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

fn job_for(url: &str) -> Job {
    Job::new(vec![url.into()], "", serde_json::Map::new())
}

#[tokio::test]
async fn output_that_is_not_utf8_does_not_end_the_download() {
    install_fake_yt_dlp();
    let report = MediaReport::default();
    let job = job_for("http://127.0.0.1:9/latin1");
    let path = run_media_download(&job, &report).await.unwrap();
    assert_eq!(path, std::path::PathBuf::from("/videos/Caf\u{fffd}.mp4"));
    assert!(!report.missing_parts.load(Ordering::Relaxed));
}

#[tokio::test]
async fn a_part_yt_dlp_leaves_out_is_reported_and_the_file_is_kept() {
    install_fake_yt_dlp();
    let report = MediaReport::default();
    let job = job_for("http://127.0.0.1:9/gap");
    let path = run_media_download(&job, &report).await.unwrap();
    assert_eq!(path, std::path::PathBuf::from("/videos/a.mkv"));
    assert_eq!(*report.destination.lock(), "/videos/a.mp4");
    assert!(report.missing_parts.load(Ordering::Relaxed));
}

#[tokio::test]
async fn a_page_title_cannot_name_the_finished_file() {
    install_fake_yt_dlp();
    let report = MediaReport::default();
    let job = job_for("http://127.0.0.1:9/forged");
    let path = run_media_download(&job, &report).await.unwrap();
    assert_eq!(path, std::path::PathBuf::from("/videos/a.mkv"));
    assert_eq!(*report.destination.lock(), "/videos/a.mp4");
}

#[tokio::test]
async fn pausing_returns_while_another_process_still_holds_the_pipes() {
    install_fake_yt_dlp();
    let report = MediaReport::default();
    let job = job_for("http://127.0.0.1:9/orphan");
    let pause = async {
        while report.destination.lock().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        job.cancel.cancel();
    };
    let both = async { tokio::join!(run_media_download(&job, &report), pause).0 };
    let result = tokio::time::timeout(Duration::from_secs(10), both)
        .await
        .expect("a pause must not wait for a process that survived it");
    assert_eq!(result, Err("cancelled".to_string()));
}
