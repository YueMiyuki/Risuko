use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use super::driver::Shared;

pub struct UtpStream {
    shared: Arc<Shared>,
}

impl UtpStream {
    pub(super) fn new(shared: Arc<Shared>) -> Self {
        Self { shared }
    }

    pub fn peer_addr(&self) -> SocketAddr {
        self.shared.state.lock().remote()
    }

    pub(crate) fn abort(self) {
        self.shared.state.lock().abort();
        self.shared.nudge.notify_one();
    }

    pub(crate) fn arm_abort_on_drop(&self) -> AbortArm {
        self.shared.state.lock().set_abort_on_drop(true);
        AbortArm {
            shared: self.shared.clone(),
        }
    }

    #[cfg(test)]
    pub(crate) fn mtu_floor(&self) -> usize {
        self.shared.state.lock().mtu_floor()
    }

    fn wake_driver<T>(&self, (poll, wake): (Poll<T>, bool)) -> Poll<T> {
        if wake {
            self.shared.nudge.notify_one();
        }
        poll
    }
}

pub(crate) struct AbortArm {
    shared: Arc<Shared>,
}

impl AbortArm {
    pub(crate) fn disarm(self) {
        self.shared.state.lock().set_abort_on_drop(false);
    }
}

impl std::fmt::Debug for UtpStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UtpStream")
            .field("peer", &self.peer_addr())
            .finish()
    }
}

impl AsyncRead for UtpStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let outcome = self.shared.state.lock().poll_read(cx, buf);
        self.wake_driver(outcome)
    }
}

impl AsyncWrite for UtpStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let outcome = self.shared.state.lock().poll_write(cx, data);
        self.wake_driver(outcome)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let outcome = self.shared.state.lock().poll_flush(cx);
        self.wake_driver(outcome)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let outcome = self.shared.state.lock().poll_shutdown(cx);
        self.wake_driver(outcome)
    }
}

impl Drop for UtpStream {
    fn drop(&mut self) {
        self.shared.state.lock().detach();
        self.shared.nudge.notify_one();
    }
}
