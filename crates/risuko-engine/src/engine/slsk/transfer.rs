use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use risuko_slsk::{
    parse_slsk_uri, sanitize_component, DownloadJob, DownloadPhase, SlskError, SlskTarget,
};
use sha1::{Digest, Sha1};

use super::SlskRuntime;
use crate::engine::job::{Job, Progress};
use crate::engine::options::{EngineOptions, TASK_P2P_PROXY_OVERRIDE_KEY};
use crate::engine::segmented::with_speed;

pub(super) type PhaseMap = HashMap<String, (String, Arc<std::sync::Mutex<DownloadPhase>>)>;

pub fn partial_path_for_uri(uri: &str, dir: &str) -> Option<PathBuf> {
    let target = parse_slsk_uri(uri).ok()?;
    Some(part_path(dir, &target))
}

pub(crate) fn partial_stem(uri: &str) -> String {
    partial_path_for_uri(uri, "")
        .and_then(|part| Some(part.file_stem()?.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

pub fn file_name_for_uri(uri: &str) -> Option<String> {
    parse_slsk_uri(uri)
        .ok()
        .map(|target| sanitize_component(target.file_name()))
}

pub fn size_hint_for_uri(uri: &str) -> u64 {
    parse_slsk_uri(uri)
        .ok()
        .and_then(|target| target.size)
        .unwrap_or(0)
}

fn out_path(dir: &str, target: &SlskTarget, out: &str) -> PathBuf {
    let name = match out.trim() {
        "" => target.file_name(),
        renamed => renamed,
    };
    Path::new(dir).join(sanitize_component(name))
}

// Named after the remote file, so equal names never share it and a rename keeps the resume data
fn part_path(dir: &str, target: &SlskTarget) -> PathBuf {
    let digest = Sha1::digest(format!("{}\0{}", target.username, target.path).as_bytes());
    let id: String = digest[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let name = sanitize_component(target.file_name());
    // Also sanitised the way relocation does it, so a folder change finds the same file
    Path::new(dir).join(crate::engine::http::sanitize_filename(&format!(
        "{name}.{id}.part"
    )))
}

// The one shared session cannot take a different proxy for a single download
fn wants_other_proxy(task: &EngineOptions, global: &EngineOptions) -> bool {
    let route = |options: &EngineOptions| {
        ["p2p-proxy", "p2p-no-proxy"]
            .map(|key| options.get_str(key).unwrap_or("").trim().to_string())
    };
    let [proxy, bypass] = route(task);
    task.get_bool(TASK_P2P_PROXY_OVERRIDE_KEY).unwrap_or(false)
        && !proxy.is_empty()
        && [proxy, bypass] != route(global)
}

struct PhaseGuard<'a> {
    runtime: &'a SlskRuntime,
    gid: &'a str,
}

impl Drop for PhaseGuard<'_> {
    fn drop(&mut self) {
        self.runtime.phases.lock().remove(self.gid);
    }
}

impl SlskRuntime {
    pub async fn download(&self, job: &Job) -> Result<PathBuf, String> {
        let (uri, options) = (job.uri(), &job.options);
        let Progress {
            total,
            completed,
            speed,
            connections,
        } = job.progress.clone();
        let cancel = job.cancel.clone();
        let target = parse_slsk_uri(uri).map_err(|error| error.to_string())?;
        if let Some(size) = target.size {
            total.store(size, Ordering::Relaxed);
        }
        if wants_other_proxy(options, &*self.options.read().await) {
            return Err(
                "Soulseek uses one shared connection, so a download cannot have its own proxy"
                    .into(),
            );
        }
        let session = tokio::select! {
            () = cancel.cancelled() => return Err(SlskError::Cancelled.to_string()),
            session = self.session() => session?,
        };
        let phase = Arc::new(std::sync::Mutex::new(DownloadPhase::default()));
        self.phases
            .lock()
            .insert(job.gid.clone(), (uri.to_string(), phase.clone()));
        let _guard = PhaseGuard {
            runtime: self,
            gid: &job.gid,
        };
        let download = DownloadJob {
            part_path: part_path(&job.dir, &target),
            final_path: out_path(&job.dir, &target, &job.out),
            target,
            keep_existing: options.get_bool("auto-file-renaming").unwrap_or(true),
            total,
            completed,
            phase,
            throttle: Some(Arc::new(job.throttle.clone())),
            cancel,
        };
        let received = Arc::new(AtomicU64::new(0));
        connections.store(1, Ordering::Relaxed);
        let transfer = session.download_with_received(download, Some(received.clone()));
        let result = with_speed(transfer, &received, &speed).await;
        connections.store(0, Ordering::Relaxed);
        result.map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    fn target_of(user: &str, path: &str) -> SlskTarget {
        SlskTarget {
            username: user.into(),
            path: path.into(),
            size: Some(1),
        }
    }

    fn options_with(pairs: &[(&str, Value)]) -> EngineOptions {
        EngineOptions {
            global: pairs
                .iter()
                .map(|(key, value)| (key.to_string(), value.clone()))
                .collect(),
        }
    }

    #[test]
    fn a_rename_names_the_output_but_keeps_the_partial_file() {
        let target = target_of("bob", "Music\\song.flac");
        assert_eq!(out_path("/d", &target, ""), Path::new("/d/song.flac"));
        assert_eq!(
            out_path("/d", &target, "mine.flac"),
            Path::new("/d/mine.flac")
        );
        assert_eq!(out_path("/d", &target, "../x"), Path::new("/d/.._x"));
        let part = part_path("/d", &target);
        let name = part.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with("song.flac.") && name.ends_with(".part"),
            "{name}"
        );
    }

    #[test]
    fn a_task_cannot_move_the_shared_session_to_its_own_proxy() {
        let global = options_with(&[("p2p-proxy", json!("socks5://a:1"))]);
        let task = |proxy: &str, marked: bool| {
            options_with(&[
                ("p2p-proxy", json!(proxy)),
                (TASK_P2P_PROXY_OVERRIDE_KEY, json!(marked)),
            ])
        };
        assert!(wants_other_proxy(&task("socks5://b:2", true), &global));
        assert!(!wants_other_proxy(&task("socks5://a:1", true), &global));
        assert!(!wants_other_proxy(&task("", true), &global));
        assert!(!wants_other_proxy(&task("socks5://b:2", false), &global));
        let bypassing = options_with(&[
            ("p2p-proxy", json!("socks5://a:1")),
            ("p2p-no-proxy", json!("peer.example")),
        ]);
        assert!(wants_other_proxy(&task("socks5://a:1", true), &bypassing));
    }

    #[test]
    fn uri_helpers_sanitize_the_remote_file_name() {
        let uri = "slsk://bob/Music%2F..%2F/..%2Fevil%3A.mp3?size=7";
        assert_eq!(size_hint_for_uri(uri), 7);
        let name = file_name_for_uri(uri).unwrap();
        assert!(!name.contains(['/', '\\', ':']));
        let path = partial_path_for_uri(uri, "/downloads").unwrap();
        assert!(path.starts_with("/downloads"));
    }

    #[test]
    fn the_partial_name_survives_the_relocation_sanitiser() {
        let name = format!("a\u{202e}b{}.flac", "é".repeat(150));
        let part = part_path("/d", &target_of("bob", &name));
        let stem = part.file_stem().unwrap().to_string_lossy().into_owned();
        let again = crate::engine::http::sanitize_filename(&stem);
        assert_eq!(Path::new("/d").join(format!("{again}.part")), part);
    }

    #[test]
    fn equal_names_from_different_files_keep_separate_partial_files() {
        let part = |user: &str, path: &str| {
            partial_path_for_uri(&target_of(user, path).to_uri(), "/d").unwrap()
        };
        let first = part("bob", "A\\Album\\01: Intro.mp3");
        assert_ne!(first, part("bob", "B\\Album\\01_ Intro.mp3"));
        assert_ne!(first, part("alice", "A\\Album\\01: Intro.mp3"));
        assert_eq!(first, part("bob", "A\\Album\\01: Intro.mp3"));
    }
}
