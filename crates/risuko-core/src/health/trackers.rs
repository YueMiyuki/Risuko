use std::sync::Arc;
use std::time::Duration;

use risuko_engine::engine::options::EngineOptions;
use risuko_http::{Client, Method, ProxyConnector};
use serde_json::json;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::HealthCheck;

const ID: &str = "trackers";
const PER_TRACKER_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_CONCURRENCY: usize = 8;
const MAX_PROBED: usize = 50;

#[derive(Clone, Copy, PartialEq)]
enum Answer {
    Ok,
    Warn,
    Fail,
    // Only web trackers can be asked without joining a swarm
    NotAsked,
}

pub(super) async fn check(urls: &[String], options: &EngineOptions, is_slow: bool) -> HealthCheck {
    if urls.is_empty() {
        return HealthCheck::skipped(ID, "No running torrents, so no trackers were asked");
    }
    if !is_slow {
        let message = format!(
            "Trackers in use: {}. Run all checks to ask them",
            urls.len()
        );
        return HealthCheck::skipped(ID, message).with_details(json!({ "trackers": urls.len() }));
    }
    let proxy = match options.p2p_proxy_connector() {
        Ok(proxy) => proxy,
        Err(e) => {
            let message =
                format!("The P2P proxy is not set up right ({e}), so no trackers were asked");
            return HealthCheck::skipped(ID, message);
        }
    };
    summary(&ask_all(urls, proxy).await, urls.len())
}

async fn ask_all(urls: &[String], proxy: ProxyConnector) -> Vec<Answer> {
    let permits = Arc::new(Semaphore::new(MAX_CONCURRENCY));
    let mut probes = JoinSet::new();
    for url in urls.iter().take(MAX_PROBED).cloned() {
        let (permits, proxy) = (permits.clone(), proxy.clone());
        probes.spawn(async move {
            let _permit = permits.acquire_owned().await;
            ask(url, proxy).await
        });
    }
    probes.join_all().await
}

fn client(url: &str, proxy: &ProxyConnector) -> Option<Client> {
    let mut builder = risuko_bt::tracker::http::probe_client_builder(url)
        .timeout(PER_TRACKER_TIMEOUT)
        .connect_timeout(PER_TRACKER_TIMEOUT);
    if let Some(route) = proxy.proxy() {
        builder = builder.proxy(route);
    }
    if let Some(bypass) = proxy.no_proxy() {
        builder = builder.no_proxy(bypass);
    }
    builder.build().ok()
}

async fn ask(url: String, proxy: ProxyConnector) -> Answer {
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Answer::NotAsked;
    }
    let Some(client) = client(&url, &proxy) else {
        return Answer::Fail;
    };
    match client.request(Method::HEAD, &url).send().await {
        Ok(response) => {
            let status = response.status();
            // A tracker asked without an announce may well call it a bad request
            if status.is_success() || status.is_redirection() || status.as_u16() == 400 {
                Answer::Ok
            } else {
                Answer::Warn
            }
        }
        Err(_) => Answer::Fail,
    }
}

fn summary(answers: &[Answer], known: usize) -> HealthCheck {
    let count = |answer| answers.iter().filter(|a| **a == answer).count();
    let (ok, warn, fail) = (count(Answer::Ok), count(Answer::Warn), count(Answer::Fail));
    let skipped = count(Answer::NotAsked);
    let total = answers.len();
    let message = format!(
        "Trackers: {ok} of {total} answer, {warn} refuse, {fail} fail, {skipped} not asked"
    );
    let check = if fail > 0 && ok == 0 {
        HealthCheck::fail(ID, message, None)
    } else if fail > 0 || warn > 0 {
        HealthCheck::warn(ID, message, None)
    } else if ok == 0 {
        HealthCheck::skipped(ID, message)
    } else {
        HealthCheck::ok(ID, message)
    };
    check.with_details(json!({
        "total": total,
        "ok": ok,
        "warn": warn,
        "fail": fail,
        "skipped": skipped,
        "notProbed": known.saturating_sub(MAX_PROBED),
    }))
}
