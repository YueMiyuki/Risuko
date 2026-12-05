use std::path::PathBuf;

use clap::{Parser, Subcommand};
use risuko_cli::args::{DownloadArgs, PauseArgs, RemoveArgs, ResumeArgs, ServeArgs, StatusArgs};
use risuko_cli::shared::{self, EngineHost};

pub use risuko_cli::{progress, rpc_client};

fn init_headless_tracing() {
    init_tracing("info,diag=debug,risuko_bt=debug,risuko_engine=info");
}

fn init_verbose_tracing() {
    init_tracing("debug,risuko_engine=trace");
}

fn init_tracing(default_filter: &str) {
    use tracing_subscriber::filter::{LevelFilter, Targets};
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let spec = std::env::var("RUST_LOG").unwrap_or_else(|_| default_filter.to_string());
    let filter: Targets = spec
        .parse()
        .unwrap_or_else(|_| Targets::new().with_default(LevelFilter::INFO));
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_ansi(false),
        )
        .try_init();
}

fn get_config_dir() -> PathBuf {
    risuko_engine::standalone::gui_config_dir()
}

const HOST: EngineHost = EngineHost {
    config_dir: get_config_dir,
    require_download_dir: true,
    before_start: init_headless_tracing,
};

#[derive(Parser)]
#[command(name = "risuko", about = "A full-featured download manager", version)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Internal flag set by autostart (hidden from help)
    #[arg(long = "opened-at-login", hide = true)]
    pub opened_at_login: Option<String>,
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
pub enum Command {
    /// Download a file from a URL, magnet link, or torrent file
    Download(DownloadArgs),

    /// Show status of downloads
    Status(StatusArgs),

    /// Pause a download
    Pause(PauseArgs),

    /// Resume a paused download
    Resume(ResumeArgs),

    /// Remove a download
    Remove(RemoveArgs),

    /// Start headless engine (RPC server only, no GUI)
    Serve(ServeArgs),
}

pub async fn run(command: Command) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        Command::Download(args) => shared::download(&HOST, args).await,
        Command::Status(args) => shared::status(&HOST, args).await,
        Command::Pause(args) => shared::pause(&HOST, args).await,
        Command::Resume(args) => shared::resume(&HOST, args).await,
        Command::Remove(args) => shared::remove(&HOST, args).await,
        Command::Serve(args) => {
            if args.verbose {
                init_verbose_tracing();
            }
            shared::serve(&HOST, args).await
        }
    }
}

pub fn is_cli_invocation(args: &[String]) -> bool {
    matches!(
        args.get(1).map(String::as_str),
        Some(
            "download"
                | "status"
                | "pause"
                | "resume"
                | "remove"
                | "serve"
                | "help"
                | "-h"
                | "--help"
                | "-V"
                | "--version"
        )
    )
}

pub fn is_opened_at_login(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--opened-at-login=1")
}

pub fn file_argument(args: &[String]) -> Option<String> {
    args.iter()
        .skip(1)
        .find(|arg| !arg.starts_with('-') && std::path::Path::new(arg).exists())
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_cli_subcommands_from_gui_launch_args() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(is_cli_invocation(&v(&[
            "risuko",
            "download",
            "https://a/b"
        ])));
        assert!(is_cli_invocation(&v(&["risuko", "serve"])));
        assert!(is_cli_invocation(&v(&["risuko", "--version"])));
        assert!(!is_cli_invocation(&v(&["risuko"])));
        assert!(!is_cli_invocation(&v(&["risuko", "--opened-at-login=1"])));
        assert!(is_opened_at_login(&v(&["risuko", "--opened-at-login=1"])));
    }
}
