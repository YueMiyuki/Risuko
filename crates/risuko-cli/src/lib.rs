pub mod args;
pub mod download;
pub mod host;
pub mod output;
pub mod progress;
pub mod rpc_client;
pub mod signal;
pub mod tasks;
#[cfg(test)]
pub(crate) mod test_support;

use std::future::Future;

pub type CliResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

// println! and eprintln! panic when the reader of a pipe goes away, which would end a download unsaved
#[macro_export]
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}

#[macro_export]
macro_rules! note {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

pub fn run_to_exit(command: impl Future<Output = CliResult>) -> ! {
    let blocking = if cfg!(target_pointer_width = "64") {
        2048
    } else {
        512
    };
    let result = tokio::runtime::Builder::new_multi_thread()
        .max_blocking_threads(blocking)
        .enable_all()
        .build()
        .map_err(Into::into)
        .and_then(|runtime| runtime.block_on(command));
    if let Err(e) = result {
        note!("Error: {e}");
        std::process::exit(1)
    }
    std::process::exit(0)
}
