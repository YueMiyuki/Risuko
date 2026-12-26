use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use serde_json::{json, Map, Value};
use tokio::sync::Notify;

use risuko_engine::engine::manager::TaskManager;
use risuko_engine::engine::media::is_media_uri;
use risuko_engine::engine::task::TaskStatus;
use risuko_engine::standalone::StandaloneEngine;

use crate::args::DownloadArgs;
use crate::host::{absolute_dir, EngineHost};
use crate::progress;
use crate::rpc_client::RpcClient;
use crate::signal::{exit_on_next_signal, Stop};
use crate::{note, CliResult};

const DOH_KEYS: [&str; 5] = [
    "doh-enable",
    "doh-url",
    "doh-bootstrap",
    "doh-fallback",
    "doh-provider",
];
// Longer than the pause between two polls, so another command sees its download end
const OTHERS_GRACE: Duration = Duration::from_millis(1500);

pub async fn download(host: &EngineHost, args: DownloadArgs) -> CliResult {
    let (client, own) = host
        .connect_or_start(&args.rpc, args.dir.as_deref())
        .await?;
    let mut stop = Stop::listen()?;
    let shutdown = own.as_ref().map(StandaloneEngine::shutdown_signal);
    let mut previous_doh = None;
    let mut before = None;

    let run = async {
        // Taken before adding, so that nothing another command adds meanwhile counts as old
        if let Some(engine) = &own {
            before = Some(gids(&engine.manager).await);
        }
        let news = own.as_ref().map(|engine| engine.events.subscribe());
        let gid = add(&client, &args, &mut previous_doh).await?;
        if let Some(before) = &mut before {
            before.insert(gid.clone());
        }
        if !args.json {
            note!("Download started (GID: {gid})");
        }
        progress::watch_download(&client, &gid, args.json, news).await
    };
    // A stop must still reach the engine below so that it saves its session
    let (result, stopped) = tokio::select! {
        result = run => (result, false),
        _ = stop.recv() => {
            note!("\nInterrupted");
            (Err("Interrupted".into()), true)
        }
        _ = requested(shutdown.as_deref()) => {
            (Err("Interrupted by a shutdown request".into()), true)
        }
    };

    if let Some(saved) = previous_doh {
        let _ = client
            .call("risuko.changeGlobalOption", vec![json!(saved)])
            .await;
    }
    if let Some(engine) = own {
        if let Some(before) = before.filter(|_| !stopped) {
            tokio::select! {
                _ = finish_others(&engine, &before) => {}
                _ = stop.recv() => {}
                _ = requested(shutdown.as_deref()) => {}
            }
        }
        exit_on_next_signal();
        engine.stop().await;
    }
    result
}

async fn requested(shutdown: Option<&Notify>) {
    match shutdown {
        Some(shutdown) => shutdown.notified().await,
        None => std::future::pending().await,
    }
}

async fn gids(manager: &TaskManager) -> HashSet<String> {
    manager
        .read_tasks(|tasks| tasks.iter().map(|task| task.gid.clone()).collect())
        .await
}

// Other commands find this engine and add to it, so it has to outlive their downloads
async fn finish_others(engine: &StandaloneEngine, before: &HashSet<String>) {
    let mut events = engine.events.subscribe();
    let manager = &engine.manager;
    let joined = || {
        manager.read_tasks(|tasks| {
            let joined = tasks.iter().filter(|task| !before.contains(&task.gid));
            joined.fold((0, 0), |(all, busy), task| {
                let is_busy = match task.status {
                    TaskStatus::Waiting => true,
                    TaskStatus::Active => !task.seeder,
                    _ => false,
                };
                (all + 1, busy + usize::from(is_busy))
            })
        })
    };
    let (all, mut busy) = joined().await;
    if all == 0 {
        return;
    }
    if busy > 0 {
        note!("Waiting for {busy} download(s) added by another command...");
    }
    loop {
        while busy > 0 {
            // Not every change of state has an event, so look again after a while in any case
            let _ = tokio::time::timeout(OTHERS_GRACE, events.recv()).await;
            busy = joined().await.1;
        }
        tokio::time::sleep(OTHERS_GRACE).await;
        busy = joined().await.1;
        if busy == 0 {
            return;
        }
    }
}

fn is_torrent_file(input: &str) -> bool {
    input.ends_with(".torrent") && Path::new(input).exists()
}

async fn add(
    client: &RpcClient,
    args: &DownloadArgs,
    previous_doh: &mut Option<Map<String, Value>>,
) -> CliResult<String> {
    let first = args.urls.first().map(String::as_str).unwrap_or_default();
    let is_special = |url: &String| is_torrent_file(url) || is_media_uri(url.trim());
    if args.urls.len() > 1 && (args.force_ytdlp || args.urls.iter().any(is_special)) {
        return Err(
            "Torrent, media, and yt-dlp downloads accept only one input; \
                    multiple URLs are supported only as HTTP mirrors"
                .into(),
        );
    }

    let doh = doh_overrides(args.doh_url.as_deref(), args.doh_bootstrap.as_deref());
    if !doh.is_empty() {
        *previous_doh = client
            .call("risuko.getGlobalOption", vec![])
            .await
            .ok()
            .and_then(|current| current.as_object().map(doh_restore));
        client
            .call("risuko.changeGlobalOption", vec![json!(doh)])
            .await?;
    }

    let options = task_options(args);
    if is_torrent_file(first) {
        let torrent = std::fs::read(first)?;
        client.add_torrent(&torrent, &options).await
    } else if args.force_ytdlp {
        // Not addUri, which would take an .m3u8 address for a playlist
        let params = vec![json!(first), json!(options)];
        client.add("risuko.addMedia", params).await
    } else {
        let params = vec![json!(args.urls), json!(options)];
        client.add("risuko.addUri", params).await
    }
}

fn task_options(args: &DownloadArgs) -> Map<String, Value> {
    let mut headers: Vec<String> = Vec::new();
    let has_cookie_header = args
        .headers
        .iter()
        .any(|header| header.to_lowercase().starts_with("cookie:"));
    if let Some(cookie) = args.cookie.as_ref().filter(|_| !has_cookie_header) {
        headers.push(format!("Cookie: {cookie}"));
    }
    headers.extend(args.headers.iter().cloned());

    let text = [
        ("split", args.threads.map(|n| n.to_string())),
        ("dir", args.dir.as_deref().map(absolute_dir)),
        ("out", args.out.clone()),
        ("user-agent", args.user_agent.clone()),
        ("all-proxy", args.proxy.clone()),
        ("referer", args.referer.clone()),
        ("media-format", args.media_format.clone()),
        ("seed-ratio", args.seed_ratio.map(|n| n.to_string())),
        ("seed-time", args.seed_time.map(|n| n.to_string())),
    ];
    let mut options: Map<String, Value> = text
        .into_iter()
        .filter_map(|(key, value)| Some((key.to_string(), Value::String(value?))))
        .collect();
    if !headers.is_empty() {
        options.insert("header".into(), json!(headers));
    }
    if args.force_ytdlp {
        options.insert("force-ytdlp".into(), json!(true));
    }
    options
}

fn doh_overrides(url: Option<&str>, bootstrap: Option<&str>) -> Map<String, Value> {
    let mut doh = Map::new();
    if let Some(url) = url {
        doh.insert("doh-enable".into(), json!(true));
        doh.insert("doh-url".into(), json!(url));
        doh.insert("doh-bootstrap".into(), json!(""));
    }
    if let Some(bootstrap) = bootstrap {
        doh.insert("doh-bootstrap".into(), json!(bootstrap));
    }
    doh
}

fn doh_restore(current: &Map<String, Value>) -> Map<String, Value> {
    let mut saved: Map<String, Value> = DOH_KEYS
        .iter()
        .filter_map(|key| Some((key.to_string(), current.get(*key)?.clone())))
        .collect();
    saved.entry("doh-enable").or_insert(json!(false));
    saved
}

#[cfg(test)]
mod tests;
