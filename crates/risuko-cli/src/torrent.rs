use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use risuko_bt::core::MetaVersion;
use risuko_bt::create::{plan, throttled, CreateOptions, CreatedTorrent};
use risuko_bt::torrent::split_tracker_list;
use risuko_cli::args::RpcArgs;
use risuko_cli::host::EngineHost;
use risuko_cli::output::{size, StatusLine};
use risuko_cli::rpc_client::RpcClient;
use risuko_cli::signal::{exit_on_next_signal, Stop};
use risuko_cli::{note, say, CliResult};
use risuko_engine::engine::manager::TaskManager;
use risuko_engine::standalone::StandaloneEngine;

const SEED_ANSWER_WAIT: Duration = Duration::from_secs(4);

#[derive(clap::Args)]
pub struct CreateTorrentArgs {
    /// File or folder to share
    pub path: PathBuf,

    /// Where to write the .torrent file (default: <name>.torrent in the current directory)
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Torrent format
    #[arg(long, value_enum, default_value_t = TorrentFormat::Hybrid)]
    pub format: TorrentFormat,

    /// Piece size such as 256K or 4M (chosen from the total size when omitted)
    #[arg(long)]
    pub piece_size: Option<String>,

    /// Tracker URL; each flag starts a new tier, comma-separate trackers that share a tier
    #[arg(short = 'a', long = "tracker")]
    pub trackers: Vec<String>,

    /// Web seed URL (repeatable)
    #[arg(short = 'w', long = "web-seed")]
    pub web_seeds: Vec<String>,

    /// Comment stored in the torrent
    #[arg(short, long)]
    pub comment: Option<String>,

    /// Source tag stored in the info dictionary, as some private trackers require
    #[arg(short, long)]
    pub source: Option<String>,

    /// Mark the torrent private (no DHT, PEX or local peer discovery)
    #[arg(short, long)]
    pub private: bool,

    /// Leave out the creation date
    #[arg(long)]
    pub no_date: bool,

    /// Overwrite the output file if it already exists
    #[arg(short, long)]
    pub force: bool,

    /// Seed it from where the files are now, using the running engine or a headless one on this machine
    #[arg(long)]
    pub seed: bool,

    #[command(flatten)]
    pub rpc: RpcArgs,

    /// Output as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum TorrentFormat {
    V1,
    V2,
    Hybrid,
}

pub async fn create_torrent(host: &EngineHost, args: CreateTorrentArgs) -> CliResult {
    let source =
        std::fs::canonicalize(&args.path).map_err(|e| format!("{}: {e}", args.path.display()))?;
    let name = source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or("cannot make a torrent of a filesystem root")?;
    let output = args.output.clone();
    let output =
        std::path::absolute(output.unwrap_or_else(|| PathBuf::from(format!("{name}.torrent"))))?;
    if output.exists() && !args.force {
        return Err(format!(
            "{} already exists; pass --force to overwrite it",
            output.display()
        )
        .into());
    }
    let options = create_options(&args, output.clone())?;

    let mut stop = Stop::listen()?;
    let created = hash(source, options, !args.json, &mut stop).await?;
    std::fs::write(&output, &created.bytes).map_err(|e| format!("{}: {e}", output.display()))?;

    let (gid, own) = if args.seed {
        let (gid, engine) = seed(host, &args.rpc, &created).await?;
        (Some(gid), engine)
    } else {
        (None, None)
    };
    report(&output, &created, gid.as_deref(), args.json)?;

    if let Some(engine) = own {
        note!("Seeding from a headless engine, press Ctrl+C to stop");
        let shutdown = engine.shutdown_signal();
        tokio::select! {
            _ = stop.recv() => {}
            _ = shutdown.notified() => {}
        }
        exit_on_next_signal();
        engine.stop().await;
    }
    Ok(())
}

fn create_options(args: &CreateTorrentArgs, output: PathBuf) -> CliResult<CreateOptions> {
    let defaults = CreateOptions::default();
    Ok(CreateOptions {
        version: match args.format {
            TorrentFormat::V1 => MetaVersion::V1,
            TorrentFormat::V2 => MetaVersion::V2,
            TorrentFormat::Hybrid => MetaVersion::Hybrid,
        },
        piece_length: args
            .piece_size
            .as_deref()
            .map(parse_piece_size)
            .transpose()?,
        trackers: args
            .trackers
            .iter()
            .map(|tier| split_tracker_list(tier).map(str::to_string).collect())
            .collect(),
        web_seeds: args.web_seeds.clone(),
        comment: args.comment.clone(),
        source: args.source.clone(),
        private: args.private,
        creation_date: defaults.creation_date.filter(|_| !args.no_date),
        exclude: vec![output],
        ..defaults
    })
}

async fn hash(
    source: PathBuf,
    options: CreateOptions,
    show_progress: bool,
    stop: &mut Stop,
) -> CliResult<CreatedTorrent> {
    let cancel = Arc::new(AtomicBool::new(false));
    let cancelled = cancel.clone();
    let mut hashing = tokio::task::spawn_blocking(move || {
        let planned = plan(&source, &options)?;
        let padding = planned.hybrid_padding();
        if options.version == MetaVersion::Hybrid && padding > planned.total_length {
            note!(
                "Warning: hybrid pads these files with {} of zeros for {} of data; --format v2 needs no padding",
                size(padding),
                size(planned.total_length)
            );
        }
        let mut line = StatusLine::new(std::io::stderr());
        let created = planned.create(
            &options,
            throttled(Duration::from_millis(200), |done, total| {
                if show_progress {
                    line.show(&format!(
                        "Hashing {:5.1}%  {} / {}",
                        done as f64 * 100.0 / total.max(1) as f64,
                        size(done),
                        size(total)
                    ));
                }
            }),
            &cancelled,
        );
        line.end();
        created
    });
    tokio::select! {
        result = &mut hashing => Ok(result??),
        _ = stop.recv() => {
            cancel.store(true, Ordering::Relaxed);
            let _ = hashing.await;
            Err("Interrupted".into())
        }
    }
}

fn report(
    output: &std::path::Path,
    created: &CreatedTorrent,
    gid: Option<&str>,
    json_output: bool,
) -> CliResult {
    let v1 = created.info_hash_v1.map(|hash| hash.to_hex());
    let v2 = created.info_hash_v2.map(|hash| hash.to_hex());
    if json_output {
        let report = json!({
            "torrent": output.to_string_lossy(),
            "name": created.name,
            "infoHash": v1,
            "infoHashV2": v2,
            "pieceLength": created.piece_length,
            "totalLength": created.total_length,
            "files": created.file_count,
            "magnet": created.magnet,
            "gid": gid,
        });
        say!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    say!("Created {}", output.display());
    say!(
        "  {} file(s), {}, {} pieces",
        created.file_count,
        size(created.total_length),
        size(created.piece_length.into())
    );
    if let Some(v1) = v1 {
        say!("  Info hash v1: {v1}");
    }
    if let Some(v2) = v2 {
        say!("  Info hash v2: {v2}");
    }
    say!("  {}", created.magnet);
    if let Some(gid) = gid {
        say!("Seeding (GID: {gid})");
    }
    Ok(())
}

async fn seed(
    host: &EngineHost,
    rpc: &RpcArgs,
    created: &CreatedTorrent,
) -> CliResult<(String, Option<StandaloneEngine>)> {
    let dir = created.seed_dir.to_string_lossy();
    let (client, own) = host.connect_or_start(rpc, Some(&dir)).await?;
    let Some(engine) = own else {
        return Ok((seed_over_rpc(&client, created).await?, None));
    };
    match seed_in_own_engine(&engine, created).await {
        Ok(gid) => Ok((gid, Some(engine))),
        Err(e) => {
            exit_on_next_signal();
            engine.stop().await;
            Err(e.into())
        }
    }
}

// Not over RPC, which refuses files that are already there
async fn seed_in_own_engine(
    engine: &StandaloneEngine,
    created: &CreatedTorrent,
) -> Result<String, String> {
    let dir = created.seed_dir.to_string_lossy();
    let manager = &engine.manager;
    let gid = manager
        .seed_created_torrent(created.bytes.clone(), &dir, created.stamps.clone())
        .await?;
    let keys = ["status".to_string(), "errorMessage".to_string()];
    let Some(error) = seeding_error(&manager.tell_status(&gid, &keys).await?) else {
        return Ok(gid);
    };
    let _ = manager.remove(&gid).await;
    let _ = manager.remove_download_result(&gid).await;
    Err(error)
}

fn seeding_error(status: &Value) -> Option<String> {
    let error = status["errorMessage"].as_str().unwrap_or("unknown error");
    (status["status"] == "error").then(|| error.to_string())
}

async fn seed_over_rpc(client: &RpcClient, created: &CreatedTorrent) -> CliResult<String> {
    let options = TaskManager::seed_in_place_options(&created.seed_dir.to_string_lossy());
    let gid = client.add_torrent(&created.bytes, &options).await?;
    let deadline = Instant::now() + SEED_ANSWER_WAIT;
    loop {
        let keys = json!(["status", "errorMessage", "completedLength"]);
        let status = client
            .call("risuko.tellStatus", vec![json!(gid), keys])
            .await?;
        if let Some(error) = seeding_error(&status) {
            // The refused task would keep the app from seeding this torrent
            for method in ["risuko.remove", "risuko.removeDownloadResult"] {
                let _ = client.call(method, vec![json!(gid)]).await;
            }
            return Err(format!(
                "The running Risuko did not take the files ({error}); create the torrent in the app to seed it from there"
            )
            .into());
        }
        let has_data = status["completedLength"]
            .as_str()
            .is_some_and(|done| done != "0");
        if has_data || Instant::now() >= deadline {
            return Ok(gid);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn parse_piece_size(text: &str) -> CliResult<u32> {
    let lower = text.trim().to_ascii_lowercase();
    let lower = lower.trim_end_matches("ib").trim_end_matches('b');
    let (digits, unit) = match lower.char_indices().last() {
        Some((i, 'k')) => (&lower[..i], 1024u64),
        Some((i, 'm')) => (&lower[..i], 1024 * 1024),
        _ => (lower, 1),
    };
    digits
        .trim()
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(unit))
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| format!("invalid piece size: {text}").into())
}

#[cfg(test)]
mod tests;
