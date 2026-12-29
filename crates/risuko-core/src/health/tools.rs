use std::future::Future;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use risuko_engine::engine::media;
use serde_json::json;

use super::HealthCheck;
use crate::i18n::I18n;

const CACHE_TTL: Duration = Duration::from_secs(300);
const MISSING_RETRY: Duration = Duration::from_secs(10);
const LIMIT: Duration = Duration::from_secs(20);

#[derive(Clone)]
enum Tool {
    // The version, empty where it is not known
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
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

async fn ffmpeg_version() -> Option<String> {
    let path = media::find_ffmpeg().await?;
    let output = media::probe_output(&path, "-version").await.ok();
    let first_line = output
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|text| Some(text.lines().next()?.trim().to_string()));
    Some(first_line.unwrap_or_default())
}

pub(super) async fn checks(t: &I18n) -> Vec<HealthCheck> {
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
    vec![
        found("yt-dlp", facts.yt_dlp, t).unwrap_or_else(|| {
            HealthCheck::fail("yt-dlp", t.t("health.results.yt-dlp-missing"), None)
        }),
        found("ffmpeg", facts.ffmpeg, t).unwrap_or_else(|| {
            HealthCheck::warn("ffmpeg", t.t("health.results.ffmpeg-missing"), None)
        }),
    ]
}

fn found(name: &str, tool: Tool, t: &I18n) -> Option<HealthCheck> {
    match tool {
        Tool::Found(version) => {
            let shown = Some(version).filter(|version| !version.is_empty());
            let shown = shown.unwrap_or_else(|| t.t("health.log-levels.unknown"));
            let args = [("tool", name), ("version", shown.as_str())];
            let check = HealthCheck::ok(name, t.t_args("health.results.tool-found", &args));
            Some(check.with_details(json!({ "version": shown })))
        }
        Tool::Missing => None,
        Tool::Unanswered => {
            let silent = t.t_args("health.results.tool-silent", &[("tool", name)]);
            Some(HealthCheck::warn(name, silent, None))
        }
    }
}
