use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use risuko_cli::args::{DownloadArgs, PauseArgs, RemoveArgs, ResumeArgs, ServeArgs, StatusArgs};
use risuko_cli::shared::{self, EngineHost};
use risuko_engine::engine::slsk;

use crate::slsk_ops::VaultSlskResolver;
use crate::vault::VaultManager;

const HEADLESS_LOG_FILTER: &str = "info";

fn init_headless_tracing() {
    init_tracing(HEADLESS_LOG_FILTER);
}

fn init_verbose_tracing() {
    init_tracing("debug,risuko_engine=trace");
}

fn resolve_log_filter(
    env_val: Option<&str>,
    default_filter: &str,
) -> tracing_subscriber::filter::Targets {
    use tracing_subscriber::filter::{LevelFilter, Targets};

    env_val
        .map(str::trim)
        .filter(|spec| !spec.is_empty())
        .and_then(|spec| spec.parse().ok())
        .or_else(|| default_filter.parse().ok())
        .unwrap_or_else(|| Targets::new().with_default(LevelFilter::INFO))
}

fn init_tracing(default_filter: &str) {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let env_val = std::env::var("RUST_LOG").ok();
    let filter = resolve_log_filter(env_val.as_deref(), default_filter);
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
    // Installed before any engine starts, which would otherwise read the password file only
    slsk::set_credential_resolver(Some(Arc::new(VaultSlskResolver::new(
        Arc::new(VaultManager::new()),
        get_config_dir(),
    ))));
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
    }

    #[test]
    fn falls_back_to_default_filter_when_rust_log_is_invalid() {
        let filter = resolve_log_filter(Some("foo=notalevel"), "warn,risuko_bt=debug");
        let expected: tracing_subscriber::filter::Targets = "warn,risuko_bt=debug".parse().unwrap();
        assert_eq!(filter.to_string(), expected.to_string());
        let empty_env = resolve_log_filter(Some("  "), "warn,risuko_bt=debug");
        assert_eq!(empty_env.to_string(), expected.to_string());
        let fallback = resolve_log_filter(Some("foo=notalevel"), "bar=notalevel");
        assert_eq!(fallback.to_string(), "info");
    }

    #[test]
    fn headless_runs_do_not_log_debug_lines_by_default() {
        let filter = resolve_log_filter(None, HEADLESS_LOG_FILTER);
        for target in ["risuko_bt", "diag", "risuko_engine"] {
            assert!(
                !filter.would_enable(target, &tracing::Level::DEBUG),
                "{target}"
            );
            assert!(
                filter.would_enable(target, &tracing::Level::INFO),
                "{target}"
            );
        }
    }
}
