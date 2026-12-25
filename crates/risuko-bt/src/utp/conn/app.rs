use std::io;
use std::task::{Context, Poll};

use tokio::io::ReadBuf;

use super::recv::release_spare;
use super::send::SEND_BUF_MAX;
use super::{ConnState, State};

impl ConnState {
    pub(in crate::utp) fn poll_read(
        &mut self,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> (Poll<io::Result<()>>, bool) {
        if !self.recv.ready.is_empty() {
            let n = self.recv.ready.len().min(buf.remaining());
            let (first, second) = self.recv.ready.as_slices();
            let first_n = first.len().min(n);
            buf.put_slice(&first[..first_n]);
            buf.put_slice(&second[..n - first_n]);
            self.recv.ready.drain(..n);
            release_spare(&mut self.recv.ready);
            let was_owed = self.recv.needs_ack;
            self.recv.note_window_update(self.mtu.packet_size);
            return (Poll::Ready(Ok(())), self.recv.needs_ack && !was_owed);
        }
        if let Some(kind) = self.error {
            return (Poll::Ready(Err(kind.into())), false);
        }
        if self.recv.is_eof {
            return (Poll::Ready(Ok(())), false);
        }
        self.read_waker = Some(cx.waker().clone());
        (Poll::Pending, false)
    }

    pub(in crate::utp) fn poll_write(
        &mut self,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> (Poll<io::Result<usize>>, bool) {
        if let Some(kind) = self.error {
            return (Poll::Ready(Err(kind.into())), false);
        }
        if matches!(self.state, State::FinSent | State::Closed) || self.send.wants_fin {
            return (Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())), false);
        }
        let room = SEND_BUF_MAX.saturating_sub(self.send.queued.len());
        if room == 0 {
            self.write_waker = Some(cx.waker().clone());
            return (Poll::Pending, false);
        }
        let n = data.len().min(room);
        self.send.queued.extend(&data[..n]);
        (Poll::Ready(Ok(n)), true)
    }

    pub(in crate::utp) fn poll_flush(
        &mut self,
        cx: &mut Context<'_>,
    ) -> (Poll<io::Result<()>>, bool) {
        if let Some(kind) = self.error {
            return (Poll::Ready(Err(kind.into())), false);
        }
        if self.send.queued.is_empty() && self.send.in_flight == 0 {
            return (Poll::Ready(Ok(())), false);
        }
        self.write_waker = Some(cx.waker().clone());
        (Poll::Pending, true)
    }

    pub(in crate::utp) fn poll_shutdown(
        &mut self,
        cx: &mut Context<'_>,
    ) -> (Poll<io::Result<()>>, bool) {
        if let Some(kind) = self.error {
            return (Poll::Ready(Err(kind.into())), false);
        }
        if self.state == State::Closed {
            return (Poll::Ready(Ok(())), false);
        }
        self.send.wants_fin = true;
        if self.state == State::FinSent && self.send.unacked.is_empty() {
            return (Poll::Ready(Ok(())), false);
        }
        self.write_waker = Some(cx.waker().clone());
        (Poll::Pending, true)
    }

    pub(in crate::utp) fn set_abort_on_drop(&mut self, aborts: bool) {
        self.aborts_on_drop = aborts;
    }

    pub(in crate::utp) fn note_window_update(&mut self) {
        self.recv.note_window_update(self.mtu.packet_size);
    }

    pub(in crate::utp) fn detach(&mut self) {
        if self.aborts_on_drop {
            self.abort();
        }
        self.send.wants_fin = true;
        self.recv.discard();
        self.read_waker = None;
        self.write_waker = None;
        if self.state != State::Closed {
            self.timers.bound_lifetime();
        }
    }

    #[cfg(test)]
    pub(in crate::utp) fn mtu_floor(&self) -> usize {
        self.mtu.floor
    }
}
