use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use risuko_bt::webseed::{is_allowed_destination, is_allowed_webseed_url};
use risuko_http::{Client, NoProxy, Policy, Proxy, Url};
use serde_json::{Map, Value};
use tokio::sync::{Mutex, Semaphore};
use tokio::task::JoinSet;

use super::proxy::{resolve_proxy_for_scope, scoped_proxy};

pub const MAX_BT_TRACKER_LENGTH: usize = 6144;

const MAX_SOURCE_URLS: usize = 64;
const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;
const MAX_CONCURRENT_SOURCES: usize = 8;
const CACHE_TTL: Duration = Duration::from_secs(600);
const PROXY_SCOPE: &str = "update-trackers";

pub fn merge_tracker_lists(raw_lists: &[String]) -> String {
    let mut seen = HashSet::new();
    let mut merged = String::new();
    let entries = raw_lists
        .iter()
        .flat_map(|list| list.split([',', '\r', '\n']))
        .map(str::trim)
        .filter(|entry| entry.contains("://"));
    for entry in entries {
        if !seen.insert(entry) {
            continue;
        }
        let separator = usize::from(!merged.is_empty());
        if merged.len() + separator + entry.len() > MAX_BT_TRACKER_LENGTH {
            break;
        }
        if separator == 1 {
            merged.push(',');
        }
        merged.push_str(entry);
    }
    merged
}

pub fn reduce_tracker_string(raw: &str) -> String {
    merge_tracker_lists(&[raw.to_string()])
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Source {
    url: String,
    proxy: Option<String>,
    bypass: String,
}

type Fetched = HashMap<Vec<Source>, (Instant, Vec<String>)>;

#[derive(Default)]
pub struct TrackerCache {
    // Held while fetching, so that callers asking for the same lists share one download
    fetched: Mutex<Fetched>,
}

fn sources(
    user: &Map<String, Value>,
    system: &Map<String, Value>,
    urls: &[String],
) -> Result<Vec<Source>, String> {
    let bypass = scoped_proxy(user, system, PROXY_SCOPE).map_or_else(String::new, |p| p.bypass);
    let mut sources = Vec::new();
    for raw in urls.iter().take(MAX_SOURCE_URLS) {
        let Ok(url) = Url::parse(raw.trim()) else {
            continue;
        };
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !is_allowed_webseed_url(&url)
        {
            continue;
        }
        sources.push(Source {
            proxy: resolve_proxy_for_scope(user, system, PROXY_SCOPE, &url)?,
            url: url.into(),
            bypass: bypass.clone(),
        });
    }
    if sources.is_empty() {
        return Err("No valid tracker source URLs".to_string());
    }
    Ok(sources)
}

impl TrackerCache {
    pub async fn fetch(
        &self,
        user: &Map<String, Value>,
        system: &Map<String, Value>,
        urls: Vec<String>,
    ) -> Result<Vec<String>, String> {
        let sources = sources(user, system, &urls)?;
        let mut key = sources.clone();
        key.sort();
        key.dedup();

        let mut fetched = self.fetched.lock().await;
        fetched.retain(|_, (at, _)| at.elapsed() < CACHE_TTL);
        if let Some((_, lists)) = fetched.get(&key) {
            return Ok(lists.clone());
        }
        let lists = fetch_all(sources).await?;
        fetched.insert(key, (Instant::now(), lists.clone()));
        Ok(lists)
    }
}

// The lists that arrived, in the order of their sources
async fn fetch_all(sources: Vec<Source>) -> Result<Vec<String>, String> {
    let cache_bust = risuko_util::now_ms();
    let permits = std::sync::Arc::new(Semaphore::new(MAX_CONCURRENT_SOURCES));
    let mut downloads = JoinSet::new();
    for (index, source) in sources.into_iter().enumerate() {
        let permits = permits.clone();
        downloads.spawn(async move {
            let _permit = permits.acquire_owned().await;
            (index, fetch_one(source, cache_bust).await)
        });
    }
    let mut results = downloads.join_all().await;
    results.sort_by_key(|(index, _)| *index);

    let mut lists = Vec::new();
    let mut first_error = None;
    for (_, result) in results {
        match result {
            Ok(list) => lists.push(list),
            Err(err) => {
                first_error.get_or_insert(err);
            }
        }
    }
    match first_error {
        Some(err) if lists.is_empty() => Err(err),
        _ => Ok(lists),
    }
}

async fn fetch_one(source: Source, cache_bust: u64) -> Result<String, String> {
    let mut url = Url::parse(&source.url).map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .append_pair("t", &cache_bust.to_string());
    let mut builder = Client::builder()
        .user_agent(risuko_engine::engine::USER_AGENT)
        .redirect(Policy::limited(10).allow_only(is_allowed_webseed_url))
        .timeout(Duration::from_secs(30))
        .gzip(true)
        .deflate(true)
        .direct_address_filter(is_allowed_destination);
    if let Some(proxy) = &source.proxy {
        builder = builder.proxy(Proxy::all(proxy).map_err(|e| e.to_string())?);
        if !source.bypass.is_empty() {
            builder = builder.no_proxy(NoProxy::parse(&source.bypass));
        }
    }
    let client = builder.build().map_err(|e| e.to_string())?;
    let response = client
        .get(url.as_str())
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    let bytes = response
        .bytes_limited(MAX_SOURCE_BYTES)
        .await
        .map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_and_caps_tracker_lists() {
        let merged = merge_tracker_lists(&[
            "udp://a.example:80/announce\n\nudp://b.example:80/announce".into(),
            "udp://a.example:80/announce,https://c.example/announce".into(),
        ]);
        assert_eq!(
            merged,
            "udp://a.example:80/announce,udp://b.example:80/announce,https://c.example/announce"
        );
        let many: Vec<String> = (0..500).map(|i| format!("udp://{i}.example/a")).collect();
        assert!(reduce_tracker_string(&many.join(",")).len() <= MAX_BT_TRACKER_LENGTH);
    }

    #[tokio::test]
    async fn a_fetch_that_fails_is_not_remembered() {
        let cache = TrackerCache::default();
        let urls = vec!["http://127.0.0.1:9/trackers.txt".into()];
        assert!(cache.fetch(&Map::new(), &Map::new(), urls).await.is_err());
        assert!(cache.fetched.lock().await.is_empty());
    }
}
