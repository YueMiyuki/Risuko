use std::sync::Arc;

use clap::{CommandFactory, Parser, Subcommand};
use risuko_cli::args::{ServeArgs, TaskCommand};
use risuko_cli::host::EngineHost;
use risuko_cli::{tasks, CliResult};
use risuko_core::engine::slsk;
use risuko_core::slsk_ops::VaultSlskResolver;
use risuko_core::vault::VaultManager;
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

#[derive(Parser)]
#[command(name = "risuko", about = "A full-featured download manager", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    #[command(flatten)]
    Task(TaskCommand),

    /// Start headless engine (RPC server only, no GUI)
    Serve(ServeArgs),
}

// Anything else opens the window: links, files and the flags the system launches the app with
fn is_cli_word(word: &str) -> bool {
    matches!(word, "help" | "-h" | "--help" | "-V" | "--version")
        || Cli::command()
            .get_subcommands()
            .any(|command| command.get_name() == word)
}

pub fn is_cli_invocation() -> bool {
    std::env::args_os()
        .nth(1)
        .is_some_and(|word| word.to_str().is_some_and(is_cli_word))
}

pub fn parse() -> Option<Command> {
    Cli::parse().command
}

pub async fn run(command: Command) -> CliResult {
    init_tracing(match &command {
        Command::Serve(args) if args.verbose => "debug,risuko_engine=trace",
        Command::Serve(_) => "info",
        Command::Task(_) => "warn",
    });
    let host = EngineHost::app();
    // Installed before any engine starts, which would otherwise read the password file only
    slsk::set_credential_resolver(Some(Arc::new(VaultSlskResolver::new(
        Arc::new(VaultManager::new()),
        host.config_dir.clone(),
    ))));
    match command {
        Command::Task(command) => command.run(&host).await,
        Command::Serve(args) => tasks::serve(&host, args).await,
    }
}

fn log_filter(from_env: Option<&str>, default_filter: &str) -> Targets {
    from_env
        .map(str::trim)
        .filter(|spec| !spec.is_empty())
        .and_then(|spec| spec.parse().ok())
        .or_else(|| default_filter.parse().ok())
        .unwrap_or_else(|| Targets::new().with_default(LevelFilter::INFO))
}

fn init_tracing(default_filter: &str) {
    let from_env = std::env::var("RUST_LOG").ok();
    let _ = tracing_subscriber::registry()
        .with(log_filter(from_env.as_deref(), default_filter))
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_ansi(false)
                // Its complaint about a closed stderr would panic the task that logged
                .log_internal_errors(false),
        )
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_cli_subcommands_from_gui_launch_args() {
        for word in ["download", "status", "serve", "--version"] {
            assert!(is_cli_word(word), "{word}");
        }
        for word in ["--opened-at-login=1", "magnet:?xt=urn:btih:a", "a.torrent"] {
            assert!(!is_cli_word(word), "{word}");
        }
    }

    #[test]
    fn falls_back_to_default_filter_when_rust_log_is_invalid() {
        let expected: Targets = "warn,risuko_bt=debug".parse().unwrap();
        for from_env in [Some("foo=notalevel"), Some("  "), None] {
            let filter = log_filter(from_env, "warn,risuko_bt=debug");
            assert_eq!(filter.to_string(), expected.to_string());
        }
    }
}
