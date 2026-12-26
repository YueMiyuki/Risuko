use std::sync::atomic::{AtomicBool, Ordering};

use crate::note;

static FORCED_EXIT_ARMED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
pub struct Stop {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl Stop {
    pub fn listen() -> std::io::Result<Self> {
        use tokio::signal::unix::{signal, SignalKind};
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    async fn next(&mut self) -> i32 {
        tokio::select! {
            _ = self.interrupt.recv() => 130,
            _ = self.terminate.recv() => 143,
        }
    }
}

#[cfg(windows)]
pub struct Stop(tokio::signal::windows::CtrlC);

#[cfg(windows)]
impl Stop {
    pub fn listen() -> std::io::Result<Self> {
        tokio::signal::windows::ctrl_c().map(Self)
    }

    async fn next(&mut self) -> i32 {
        self.0.recv().await;
        130
    }
}

impl Stop {
    pub async fn recv(&mut self) {
        self.next().await;
        exit_on_next_signal();
    }
}

pub fn exit_on_next_signal() {
    if FORCED_EXIT_ARMED.swap(true, Ordering::SeqCst) {
        return;
    }
    match Stop::listen() {
        Ok(mut stop) => {
            tokio::spawn(async move { std::process::exit(stop.next().await) });
        }
        Err(e) => {
            FORCED_EXIT_ARMED.store(false, Ordering::SeqCst);
            note!("Warning: a second Ctrl+C will not force an exit: {e}");
        }
    }
}
