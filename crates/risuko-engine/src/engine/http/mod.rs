mod balance;
mod client;
mod error;
mod finish;
mod headers;
mod meter;
mod mirror;
mod monitor;
mod multi;
mod names;
mod plan;
mod probe;
mod reply;
mod settings;
mod sidecar;
mod single;
mod transfer;
mod verify;
mod worker;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use super::job::Job;
use mirror::{Download, Turn};
use settings::Settings;

pub(crate) use client::load_cookie_jar;
pub use client::{fetch_for_metalink_probe, fetch_for_nzb, ClientCache};
pub use error::CLOUDFLARE_MARKER;
pub use finish::relocate_partial;
pub(super) use finish::{relocate_file_pair, sync_directory};
pub(crate) use headers::{
    apply_netrc_auth, apply_netrc_auth_with, build_headers, static_headers_for_uri, COOKIE_HOST_OPTION,
    COOKIE_HTTP_OPTION, COOKIE_MIRRORS_OPTION,
};
pub(super) use meter::spawn_speed_tracker;
pub use monitor::Monitor;
pub(crate) use names::initial_part_path;
pub use names::{filename_from_content_disposition, infer_filename_from_uri, sanitize_filename};
pub(crate) use verify::verify_checksum_option;

pub(super) const PART_SUFFIX: &str = ".part";
pub const PIECE_SIZE: u64 = 1024 * 1024;
const MAX_PIECE_SIZE: u64 = 16 * 1024 * 1024;

fn host(uri: &str) -> String {
    url::Url::parse(uri)
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_else(|| "?".to_string())
}

pub async fn run_http_download(
    job: &Job,
    monitor: &Monitor,
    clients: &ClientCache,
) -> Result<PathBuf, String> {
    if job.uris.is_empty() {
        return Err("no URIs provided".to_string());
    }
    let settings = Settings::parse(job.options())?;
    let download = Download {
        job,
        settings: &settings,
        monitor,
        clients,
    };
    let mut waiting: VecDeque<&str> = job.uris.iter().map(String::as_str).collect();
    // Links that were left after one failure, because another one could be tried
    let mut left_early = VecDeque::new();
    let mut begun = None;
    let mut last_error = None;
    let mut tried = 0;
    loop {
        let is_first_round = !waiting.is_empty();
        let Some(uri) = waiting.pop_front().or_else(|| left_early.pop_front()) else {
            return Err(last_error
                .unwrap_or_else(|| "all mirrors exhausted with no successful download".into()));
        };
        if job.uris.len() > 1 {
            tried += 1;
            tracing::info!("Mirror attempt {tried}: {}", host(uri));
        }
        // The next mirror goes on with the partial file of an earlier one
        let taken = job.taken_name.lock().clone().or_else(|| begun.clone());
        let taken = taken.filter(|name: &String| {
            names::has_bytes(&names::part_path(
                Path::new(&job.dir),
                &sanitize_filename(name),
            ))
        });
        let turn = Turn {
            uri,
            out: taken.as_deref().unwrap_or(&job.out),
            has_fallback: !waiting.is_empty(),
            // Mirrors still waiting must not sit through this one's long back-off
            is_last: waiting.is_empty() && left_early.is_empty(),
        };
        match download.run(&turn, &mut begun).await {
            Ok(path) => return Ok(path),
            Err(failed) => {
                let error = failed.error.to_string();
                if job.cancel.is_cancelled() {
                    return Err(error);
                }
                tracing::warn!("Mirror {} failed: {error}", host(uri));
                if failed.gave_up_early {
                    left_early.push_back(uri);
                }
                if is_first_round {
                    last_error = Some(error);
                }
                // The progress stays: without it the partial file counts as unused
                job.progress.speed.store(0, Ordering::Relaxed);
            }
        }
    }
}
