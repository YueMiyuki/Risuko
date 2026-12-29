mod config;
mod inspect;
mod log;
mod torrent;

use clap::{Parser, Subcommand};
use risuko_cli::args::{RpcArgs, ServeArgs, TaskCommand};
use risuko_cli::host::EngineHost;
use risuko_cli::{tasks, CliResult};

#[derive(Parser)]
#[command(name = "risuko", about = "Risuko download engine CLI", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(flatten)]
    Task(TaskCommand),

    /// Pause all active downloads
    PauseAll(AllArgs),

    /// Resume all paused downloads
    ResumeAll(AllArgs),

    /// Show global download/upload stats
    GlobalStat(AllArgs),

    /// Show files belonging to a download
    Files(GidArgs),

    /// Show peers for a torrent download
    Peers(GidArgs),

    /// Purge completed/error/removed download results
    Purge(AllArgs),

    /// Manage configuration
    Config(config::ConfigCommand),

    /// Start headless engine (RPC server only, no GUI)
    Serve(ServeArgs),

    /// Request engine shutdown via RPC
    Shutdown(AllArgs),

    /// Create a .torrent file from a file or folder
    CreateTorrent(Box<torrent::CreateTorrentArgs>),
}

#[derive(clap::Args)]
pub struct AllArgs {
    #[command(flatten)]
    pub rpc: RpcArgs,

    /// Output as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(clap::Args)]
pub struct GidArgs {
    /// Task GID
    pub gid: String,

    #[command(flatten)]
    pub all: AllArgs,
}

fn main() {
    let cli = Cli::parse();
    log::init(match &cli.command {
        Command::Serve(args) if args.verbose => "debug,risuko_engine=trace",
        Command::Serve(_) => "info",
        _ => "warn",
    });
    risuko_cli::run_to_exit(run(cli.command))
}

async fn run(command: Command) -> CliResult {
    let host = EngineHost::standalone();
    match command {
        Command::Task(command) => command.run(&host).await,
        Command::PauseAll(args) => inspect::pause_all(&host, args).await,
        Command::ResumeAll(args) => inspect::resume_all(&host, args).await,
        Command::GlobalStat(args) => inspect::global_stat(&host, args).await,
        Command::Files(args) => inspect::files(&host, args).await,
        Command::Peers(args) => inspect::peers(&host, args).await,
        Command::Purge(args) => inspect::purge(&host, args).await,
        Command::Config(command) => config::run(&host.config_dir, command),
        Command::Serve(args) => tasks::serve(&host, args).await,
        Command::Shutdown(args) => inspect::shutdown(&host, args).await,
        Command::CreateTorrent(args) => torrent::create_torrent(&host, *args).await,
    }
}

#[cfg(test)]
mod tests;
