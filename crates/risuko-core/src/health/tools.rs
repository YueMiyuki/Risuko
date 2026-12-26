use std::future::Future;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use risuko_engine::engine::media;
use serde_json::json;

use super::HealthCheck;

const CACHE_TTL: Duration = Duration::from_secs(300);
const MISSING_RETRY: Duration = Duration::from_secs(10);
const LIMIT: Duration = Duration::from_secs(20);

#[derive(Clone)]
enum Tool {
    Found(String),
    Missing,
    Unanswered,
}

#[derive(Clone)]
struct Facts {
    yt_dlp: Tool,
    ffmpeg: Tool,
}

static CACHE: Mutex<Option<(Instant, Facts)>> = Mutex::new(None);

fn cached() -> Option<Facts> {
    let cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let (at, facts) = cache.as_ref()?;
    let is_complete = matches!(
        (&facts.yt_dlp, &facts.ffmpeg),
        (Tool::Found(_), Tool::Found(_))
    );
    let ttl = if is_complete {
        CACHE_TTL
    } else {
        MISSING_RETRY
    };
    (at.elapsed() < ttl).then(|| facts.clone())
}

async fn limited(probe: impl Future<Output = Option<String>>) -> Tool {
    match tokio::time::timeout(LIMIT, probe).await {
        Ok(Some(version)) => Tool::Found(version),
        Ok(None) => Tool::Missing,
        Err(_) => Tool::Unanswered,
    }
}

async fn yt_dlp_version() -> Option<String> {
    let output = media::probe_output("yt-dlp", "--version").await.ok()?;
    if !output.status.success() {
        return None;
    }
    let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Some(if version.is_empty() {
        "unknown".to_string()
    } else {
        version
    })
}

async fn ffmpeg_version() -> Option<String> {
    let path = media::find_ffmpeg().await?;
    let output = media::probe_output(&path, "-version").await.ok();
    let first_line = output
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|text| Some(text.lines().next()?.trim().to_string()));
    Some(first_line.unwrap_or_else(|| "unknown".to_string()))
}

pub(super) async fn checks() -> Vec<HealthCheck> {
    let facts = match cached() {
        Some(facts) => facts,
        None => {
            let (yt_dlp, ffmpeg) =
                tokio::join!(limited(yt_dlp_version()), limited(ffmpeg_version()));
            let facts = Facts { yt_dlp, ffmpeg };
            *CACHE.lock().unwrap_or_else(PoisonError::into_inner) =
                Some((Instant::now(), facts.clone()));
            facts
        }
    };
    let yt_dlp = check("yt-dlp", facts.yt_dlp, || {
        let message = "yt-dlp not found in PATH — media-site downloads will fail";
        HealthCheck::fail("yt-dlp", message, None)
    });
    let ffmpeg = check("ffmpeg", facts.ffmpeg, || {
        let message = "ffmpeg not found in PATH — media downloads fall back to single-file quality (no video+audio merge), and HLS streams with separate sound fail";
        HealthCheck::warn("ffmpeg", message, None)
    });
    vec![yt_dlp, ffmpeg]
}

fn check(name: &str, tool: Tool, missing: impl FnOnce() -> HealthCheck) -> HealthCheck {
    match tool {
        Tool::Found(version) => HealthCheck::ok(name, format!("{name} available ({version})"))
            .with_details(json!({ "version": version })),
        Tool::Missing => missing(),
        Tool::Unanswered => HealthCheck::unanswered(name, name),
    }
}
