use serde_json::{json, Value};

use risuko_cli::host::EngineHost;
use risuko_cli::output::{number, size, speed, text};
use risuko_cli::{say, CliResult};

use crate::{AllArgs, GidArgs};

async fn call(host: &EngineHost, args: &AllArgs, method: &str) -> CliResult<Value> {
    let client = host.connect(&args.rpc).await?;
    Ok(client.call(method, vec![]).await?)
}

pub async fn pause_all(host: &EngineHost, args: AllArgs) -> CliResult {
    call(host, &args, "risuko.pauseAll").await?;
    say!("All downloads paused.");
    Ok(())
}

pub async fn resume_all(host: &EngineHost, args: AllArgs) -> CliResult {
    call(host, &args, "risuko.unpauseAll").await?;
    say!("All downloads resumed.");
    Ok(())
}

pub async fn purge(host: &EngineHost, args: AllArgs) -> CliResult {
    call(host, &args, "risuko.purgeDownloadResult").await?;
    say!("Purged completed/error/removed download results.");
    Ok(())
}

pub async fn shutdown(host: &EngineHost, args: AllArgs) -> CliResult {
    call(host, &args, "risuko.shutdown").await?;
    say!("Shutdown request sent.");
    Ok(())
}

pub async fn global_stat(host: &EngineHost, args: AllArgs) -> CliResult {
    let stat = call(host, &args, "risuko.getGlobalStat").await?;
    if args.json {
        say!("{}", serde_json::to_string_pretty(&stat)?);
        return Ok(());
    }
    say!(
        "Download: {}   Upload: {}",
        speed(number(&stat, "downloadSpeed")),
        speed(number(&stat, "uploadSpeed"))
    );
    say!(
        "Active: {}   Waiting: {}   Stopped: {}",
        number(&stat, "numActive"),
        number(&stat, "numWaiting"),
        number(&stat, "numStopped")
    );
    Ok(())
}

async fn of_task(host: &EngineHost, args: &GidArgs, method: &str) -> CliResult<Value> {
    let client = host.connect(&args.all.rpc).await?;
    Ok(client.call(method, vec![json!(args.gid)]).await?)
}

pub async fn files(host: &EngineHost, args: GidArgs) -> CliResult {
    let result = of_task(host, &args, "risuko.getFiles").await?;
    if args.all.json {
        say!("{}", serde_json::to_string_pretty(&result)?);
    } else if let Some(files) = result.as_array() {
        say!("{:<4} {:<10} {:<10} Path", "Idx", "Size", "Done");
        say!("{}", "-".repeat(60));
        for (i, file) in files.iter().enumerate() {
            say!(
                "{:<4} {:<10} {:<10} {}",
                i + 1,
                size(number(file, "length")),
                size(number(file, "completedLength")),
                text(file, "path", "-"),
            );
        }
    }
    Ok(())
}

pub async fn peers(host: &EngineHost, args: GidArgs) -> CliResult {
    let result = of_task(host, &args, "risuko.getPeers").await?;
    if args.all.json {
        say!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }
    let Some(peers) = result.as_array() else {
        return Ok(());
    };
    if peers.is_empty() {
        say!("No peers.");
        return Ok(());
    }
    say!("{:<22} {:<12} {:<12} Peer ID", "IP", "DL Speed", "UL Speed");
    say!("{}", "-".repeat(60));
    for peer in peers {
        say!(
            "{:<22} {:<12} {:<12} {}",
            format!("{}:{}", text(peer, "ip", "-"), text(peer, "port", "")),
            speed(number(peer, "downloadSpeed")),
            speed(number(peer, "uploadSpeed")),
            text(peer, "peerId", "-"),
        );
    }
    Ok(())
}
