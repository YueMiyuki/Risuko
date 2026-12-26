use serde_json::{json, Value};

use crate::args::{RemoveArgs, RpcArgs, ServeArgs, StatusArgs, TaskCommand};
use crate::host::EngineHost;
use crate::rpc_client::RpcClient;
use crate::signal::{exit_on_next_signal, Stop};
use crate::{download, note, output, say, CliResult};

const PAGE: usize = 100;
const LIST_KEYS: [&str; 7] = [
    "gid",
    "status",
    "totalLength",
    "completedLength",
    "downloadSpeed",
    "uploadSpeed",
    "files",
];

impl TaskCommand {
    pub async fn run(self, host: &EngineHost) -> CliResult {
        match self {
            Self::Download(args) => download::download(host, *args).await,
            Self::Status(args) => status(host, args).await,
            Self::Pause(args) => {
                call_one(host, &args.rpc, "risuko.pause", &args.gid).await?;
                say!("Paused: {}", args.gid);
                Ok(())
            }
            Self::Resume(args) => {
                call_one(host, &args.rpc, "risuko.unpause", &args.gid).await?;
                say!("Resumed: {}", args.gid);
                Ok(())
            }
            Self::Remove(args) => remove(host, args).await,
        }
    }
}

async fn call_one(host: &EngineHost, rpc: &RpcArgs, method: &str, gid: &str) -> CliResult {
    let client = host.connect(rpc).await?;
    client.call(method, vec![json!(gid)]).await?;
    Ok(())
}

async fn status(host: &EngineHost, args: StatusArgs) -> CliResult {
    let client = host.connect(&args.rpc).await?;
    if let Some(gid) = &args.gid {
        let task = client.call("risuko.tellStatus", vec![json!(gid)]).await?;
        if args.json {
            say!("{}", serde_json::to_string_pretty(&task)?);
        } else {
            output::task_detail(&task);
        }
        return Ok(());
    }
    let mut keys = LIST_KEYS.to_vec();
    if !args.json {
        keys.push("bittorrent");
    }
    let tasks = all_tasks(&client, &json!(keys)).await?;
    if args.json {
        say!("{}", serde_json::to_string_pretty(&tasks)?);
    } else if tasks.is_empty() {
        say!("No downloads.");
    } else {
        output::task_table(&tasks);
    }
    Ok(())
}

async fn all_tasks(client: &RpcClient, keys: &Value) -> CliResult<Vec<Value>> {
    let mut tasks = Vec::new();
    let active = client.call("risuko.tellActive", vec![keys.clone()]).await?;
    if let Value::Array(active) = active {
        tasks.extend(active);
    }
    for method in ["risuko.tellWaiting", "risuko.tellStopped"] {
        for offset in (0..).step_by(PAGE) {
            let params = vec![json!(offset), json!(PAGE), keys.clone()];
            let Value::Array(page) = client.call(method, params).await? else {
                break;
            };
            let is_last = page.len() < PAGE;
            tasks.extend(page);
            if is_last {
                break;
            }
        }
    }
    Ok(tasks)
}

async fn remove(host: &EngineHost, args: RemoveArgs) -> CliResult {
    let client = host.connect(&args.rpc).await?;
    let mut failed = 0usize;
    for gid in &args.gids {
        match client.call("risuko.remove", vec![json!(gid)]).await {
            Ok(_) => say!("Removed: {gid}"),
            Err(e) => {
                failed += 1;
                note!("Failed to remove {gid}: {e}");
            }
        }
    }
    if failed > 0 {
        return Err(format!("{failed} removal(s) failed").into());
    }
    Ok(())
}

pub async fn serve(host: &EngineHost, args: ServeArgs) -> CliResult {
    let engine = host.start(args.rpc_port).await?;
    // Only the server does this: a one-off command must not take over the Soulseek account
    engine.manager.slsk_sign_in_to_share().await;
    let mut stop = Stop::listen()?;
    tracing::info!("Risuko engine running, press Ctrl+C to stop");

    let shutdown = engine.shutdown_signal();
    tokio::select! {
        _ = stop.recv() => tracing::info!("Received stop signal, shutting down..."),
        _ = shutdown.notified() => {
            tracing::info!("Shutdown requested via RPC, shutting down...");
        }
    }
    exit_on_next_signal();
    engine.stop().await;
    Ok(())
}
