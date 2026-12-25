use std::io::{self, IoSlice};
use std::time::Duration;

use bytes::{BufMut, Bytes, BytesMut};
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::time::timeout;

use super::connection::{EventOut, PeerCommand, PeerEvent, RecvGate, LOCAL_DISCONNECT};
use super::link::{RecvHalf, SendHalf};
use crate::limiter::Throttle;
use crate::wire::{Message, MessageDecoder, MessageEncoder};

const BULK_READ_BYTES: usize = 64 * 1024;
const IDLE_READ_BYTES: usize = 4 * 1024;
const MAX_BATCH_BYTES: usize = 96 * 1024;
const IDLE_BATCH_CAPACITY: usize = 32 * 1024;
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);
const DISCONNECT_FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) async fn read_loop(recv: RecvHalf, out: &EventOut, gate: &RecvGate) -> String {
    let RecvHalf {
        mut io,
        mut buf,
        mut cipher,
    } = recv;
    let mut bulk = false;
    loop {
        let mut block_bytes = 0usize;
        loop {
            match MessageDecoder::try_decode(&mut buf) {
                Ok(Some(msg)) => {
                    if let Message::Piece { data, .. } = &msg {
                        block_bytes += data.len();
                    }
                    if !out.send(PeerEvent::Message(msg)).await {
                        return "event receiver closed".into();
                    }
                }
                Ok(None) => break,
                Err(e) => return format!("decode: {e}"),
            }
        }
        if block_bytes > 0 {
            if let Some(throttle) = gate.get() {
                throttle.acquire(block_bytes).await;
            }
        }
        // A quiet peer must not keep a bulk sized buffer
        buf.reserve(if bulk {
            BULK_READ_BYTES
        } else {
            IDLE_READ_BYTES
        });
        // Blocks are paid for after they arrive, so under a limit one read must stay small
        let most = gate.get().map_or(usize::MAX, Throttle::quantum);
        let old = buf.len();
        match io.read_buf(&mut (&mut buf).limit(most)).await {
            Ok(0) => return "eof".into(),
            Ok(n) => {
                if let Some(cipher) = &mut cipher {
                    cipher.apply_keystream(&mut buf[old..]);
                }
                bulk = n >= IDLE_READ_BYTES || buf.len() >= IDLE_READ_BYTES;
            }
            Err(e) => return format!("io: {e}"),
        }
    }
}

struct Batch {
    head: BytesMut,
    blocks: Vec<(usize, Bytes)>,
    len: usize,
    can_gather: bool,
}

impl Batch {
    fn push(&mut self, msg: Message) {
        let before = self.head.len();
        match msg {
            Message::Piece { index, begin, data } if self.can_gather => {
                MessageEncoder::encode_piece_header(&mut self.head, index, begin, data.len());
                self.len += data.len();
                self.blocks.push((self.head.len(), data));
            }
            msg => MessageEncoder::encode_into(&mut self.head, &msg),
        }
        self.len += self.head.len() - before;
    }

    fn clear(&mut self) {
        if self.head.capacity() > IDLE_BATCH_CAPACITY && self.len < IDLE_READ_BYTES {
            self.head = BytesMut::new();
        }
        self.head.clear();
        self.blocks.clear();
        self.len = 0;
    }

    fn slices(&self) -> Vec<IoSlice<'_>> {
        let mut slices = Vec::with_capacity(self.blocks.len() * 2 + 1);
        let mut from = 0;
        for (to, data) in &self.blocks {
            slices.push(IoSlice::new(&self.head[from..*to]));
            slices.push(IoSlice::new(data));
            from = *to;
        }
        if from < self.head.len() {
            slices.push(IoSlice::new(&self.head[from..]));
        }
        slices
    }

    async fn write_to(&self, io: &mut (impl AsyncWrite + Unpin), flush: bool) -> io::Result<()> {
        if self.blocks.is_empty() {
            io.write_all(&self.head).await?;
        } else {
            let mut slices = self.slices();
            let mut rest = slices.as_mut_slice();
            while !rest.is_empty() {
                let n = io.write_vectored(rest).await?;
                if n == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                IoSlice::advance_slices(&mut rest, n);
            }
        }
        if flush {
            io.flush().await?;
        }
        Ok(())
    }
}

pub(super) async fn write_loop(
    send: SendHalf,
    mut rx: mpsc::Receiver<PeerCommand>,
    mut piece_rx: mpsc::Receiver<Message>,
) -> String {
    let SendHalf {
        mut io,
        mut cipher,
        needs_flush,
    } = send;
    let mut batch = Batch {
        head: BytesMut::new(),
        blocks: Vec::new(),
        len: 0,
        // Encryption rewrites the bytes, so it needs its own copy of the blocks
        can_gather: cipher.is_none() && io.is_write_vectored(),
    };
    let mut piece_open = true;
    loop {
        batch.clear();
        let mut disconnect = false;
        tokio::select! {
            biased;
            cmd = rx.recv() => match cmd {
                Some(PeerCommand::Send(msg)) => batch.push(msg),
                Some(PeerCommand::Disconnect) => disconnect = true,
                None => return "command channel closed".into(),
            },
            piece = piece_rx.recv(), if piece_open => match piece {
                Some(msg) => batch.push(msg),
                None => piece_open = false,
            },
        }
        while !disconnect && batch.len < MAX_BATCH_BYTES {
            match rx.try_recv() {
                Ok(PeerCommand::Send(msg)) => batch.push(msg),
                Ok(PeerCommand::Disconnect) => disconnect = true,
                Err(_) => break,
            }
        }
        while !disconnect && piece_open && batch.len < MAX_BATCH_BYTES {
            match piece_rx.try_recv() {
                Ok(msg) => batch.push(msg),
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => piece_open = false,
            }
        }
        if batch.len > 0 {
            if let Some(cipher) = &mut cipher {
                cipher.apply_keystream(&mut batch.head);
            }
            match timeout(WRITE_TIMEOUT, batch.write_to(&mut io, needs_flush)).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => return format!("write: {e}"),
                Err(_) => return "write timeout".into(),
            }
        }
        if disconnect {
            let _ = timeout(DISCONNECT_FLUSH_TIMEOUT, io.flush()).await;
            return LOCAL_DISCONNECT.into();
        }
    }
}
