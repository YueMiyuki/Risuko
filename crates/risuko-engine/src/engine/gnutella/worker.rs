use std::sync::atomic::Ordering;
use std::sync::Arc;

use tokio::io::AsyncReadExt;
use tokio::time::{timeout, Instant};

use super::http::{self, Conn, Head, IDLE_TIMEOUT};
use super::link::SourceAddr;
use super::sources::Known;
use crate::engine::segmented::{blockcheck, rate_since, Exit, Part, Wording, Writer};

const WORDING: Wording = Wording {
    stalled: "read timeout",
    closed: "unexpected EOF while reading file",
};

pub(super) struct Shared {
    pub part: Part,
    pub urn: String,
    pub tree_root: Option<[u8; 24]>,
    pub proxy: risuko_http::ProxyConnector,
    pub segment: u64,
}

pub(super) struct Report {
    pub index: usize,
    pub exit: Exit,
    pub served: bool,
    pub found: Vec<SourceAddr>,
    pub known: Known,
}

struct Held {
    claim: (u64, u64),
    received: u64,
}

struct Worker {
    shared: Arc<Shared>,
    addr: SourceAddr,
    sender: u32,
    conn: Option<Conn>,
    known: Known,
    tree_uri: Option<String>,
    found: Vec<SourceAddr>,
    served: bool,
}

pub(super) async fn run(
    shared: Arc<Shared>,
    index: usize,
    addr: SourceAddr,
    known: Known,
) -> Report {
    let mut worker = Worker {
        shared,
        addr,
        sender: index as u32,
        conn: None,
        known,
        tree_uri: None,
        found: Vec::new(),
        served: false,
    };
    let exit = worker.serve().await.err().unwrap_or(Exit::Idle);
    Report {
        index,
        exit,
        served: worker.served,
        found: worker.found,
        known: worker.known,
    }
}

impl Worker {
    async fn serve(&mut self) -> Result<(), Exit> {
        let shared = self.shared.clone();
        let part = &shared.part;
        let mut writer = part.writer().await?;
        loop {
            if part.cancel.is_cancelled() {
                return Err(Exit::Cancelled);
            }
            self.learn_tree().await?;
            let at = self.known.whole_only.then_some(0);
            let claimed = part.plan.lock().claim_paced(
                self.known.rate,
                shared.segment,
                self.known.available.as_ref(),
                at,
            );
            let Some(claim) = claimed else {
                return Ok(());
            };
            let mut held = Held { claim, received: 0 };
            let started = Instant::now();
            let result = self.transfer(&mut writer, &mut held).await;
            if held.received > 0 {
                self.known.rate = Some(rate_since(held.received, started));
            }
            let settled = part
                .settle(&mut writer, held.claim, held.received, self.sender)
                .await;
            match (result, settled) {
                (Err(Exit::Cancelled), _) => return Err(Exit::Cancelled),
                (_, Err(exit)) | (Err(exit), Ok(())) => return Err(exit),
                (Ok(()), Ok(())) => self.served = true,
            }
        }
    }

    async fn round_trip(&mut self, target: &str, extra: &str) -> Result<Head, Exit> {
        let cancel = &self.shared.part.cancel;
        let request = http::request(&self.addr, target, extra);
        let mut reused = self.conn.is_some();
        loop {
            let conn = match &mut self.conn {
                Some(conn) => conn,
                None => self
                    .conn
                    .insert(http::connect(&self.shared.proxy, cancel, &self.addr).await?),
            };
            match http::send(conn, cancel, &request).await {
                Ok(text) => return http::parse_head(&text, &self.shared.urn).map_err(Exit::Failed),
                // a kept-alive connection the peer closed in the meantime is retried once
                Err(Exit::Failed(_)) if reused => {
                    reused = false;
                    self.conn = None;
                }
                Err(exit) => return Err(exit),
            }
        }
    }

    fn conn(&mut self) -> Result<&mut Conn, Exit> {
        self.conn
            .as_mut()
            .ok_or_else(|| Exit::Failed("the connection was lost".into()))
    }

    async fn learn_tree(&mut self) -> Result<(), Exit> {
        let shared = self.shared.clone();
        let part = &shared.part;
        let Some(root) = shared.tree_root else {
            return Ok(());
        };
        if self.known.tree_asked || part.checks.known() {
            return Ok(());
        }
        let Some(uri) = self.tree_uri.take() else {
            return Ok(());
        };
        self.known.tree_asked = true;
        let body = match self.read_tree(&uri).await {
            Ok(Some(body)) => body,
            Err(Exit::Cancelled) => return Err(Exit::Cancelled),
            // an unread or half-read reply leaves the connection unusable
            Ok(None) | Err(_) => {
                self.conn = None;
                return Ok(());
            }
        };
        let Some(leaves) = blockcheck::leaves_from_reply(&body, part.size, &root) else {
            return Ok(());
        };
        if part.checks.offer(leaves, &part.file()).is_some() {
            part.verify_exit().await?;
        }
        Ok(())
    }

    async fn read_tree(&mut self, uri: &str) -> Result<Option<Vec<u8>>, Exit> {
        let head = self.round_trip(uri, "").await?;
        let len = match head.content_length {
            Some(len)
                if head.code == 200
                    && !head.chunked
                    && (1..=blockcheck::MAX_TREE_BYTES).contains(&len) =>
            {
                len as usize
            }
            _ => return Ok(None),
        };
        let cancel = self.shared.part.cancel.clone();
        let mut body = vec![0u8; len];
        let mut filled = 0;
        while filled < len {
            let conn = self.conn()?;
            filled += tokio::select! {
                () = cancel.cancelled() => return Err(Exit::Cancelled),
                read = timeout(IDLE_TIMEOUT, conn.read(&mut body[filled..])) => match read {
                    Ok(Ok(n)) if n > 0 => n,
                    _ => return Ok(None),
                },
            };
        }
        if !head.persistent {
            self.conn = None;
        }
        Ok(Some(body))
    }

    async fn transfer(&mut self, writer: &mut Writer, held: &mut Held) -> Result<(), Exit> {
        let shared = self.shared.clone();
        let part = &shared.part;
        let (start, end) = held.claim;
        let extra = format!(
            "X-Gnutella-Content-URN: {}\r\nRange: bytes={start}-{}\r\n",
            shared.urn,
            end - 1,
        );
        let target = self.addr.target.clone();
        let mut head = self.round_trip(&target, &extra).await?;
        self.found.append(&mut head.alternates);
        if let Some(available) = head.available.take() {
            self.known.available = Some(available);
        }
        if let Some(uri) = head.tree_uri.take() {
            self.tree_uri = Some(uri);
        }
        if head.chunked && matches!(head.code, 200 | 206) {
            return Err(Exit::Gone(
                "chunked transfer-encoding is not supported".into(),
            ));
        }
        match head.code {
            206 => {
                let len = partial_length(&head, held.claim, part.size)?;
                writer.seek(start).await?;
                writer
                    .copy(
                        part,
                        self.conn()?,
                        len,
                        IDLE_TIMEOUT,
                        &WORDING,
                        &mut held.received,
                    )
                    .await?;
                if !head.persistent {
                    self.conn = None;
                }
                Ok(())
            }
            200 => {
                if head
                    .content_length
                    .is_some_and(|length| length != part.size)
                {
                    return Err(Exit::Gone(format!(
                        "content-length mismatch: expected {}, got {} ({})",
                        part.size,
                        head.content_length.unwrap_or(0),
                        head.status_line
                    )));
                }
                if (start, end) != (0, part.size) {
                    self.known.whole_only = true;
                }
                if start != 0 {
                    let fresh = part.plan.lock().restart_alone(held.claim, shared.segment);
                    let Some(fresh) = fresh else {
                        self.conn = None;
                        return Ok(());
                    };
                    part.checks.forget();
                    part.completed.store(0, Ordering::Relaxed);
                    *held = Held {
                        claim: fresh,
                        received: 0,
                    };
                }
                writer.seek(0).await?;
                let is_close_delimited = head.content_length.is_none();
                let result = self.stream_whole(writer, held, is_close_delimited).await;
                self.conn = None;
                result
            }
            503 => Err(Exit::Busy(head.retry_after)),
            400 | 401 | 403 | 404 | 410 => Err(Exit::Gone(format!("HTTP: {}", head.status_line))),
            _ => Err(Exit::Failed(format!("HTTP: {}", head.status_line))),
        }
    }

    async fn stream_whole(
        &mut self,
        writer: &mut Writer,
        held: &mut Held,
        is_close_delimited: bool,
    ) -> Result<(), Exit> {
        let shared = self.shared.clone();
        let part = &shared.part;
        loop {
            let (start, end) = held.claim;
            let left = end - start - held.received;
            writer
                .copy(
                    part,
                    self.conn()?,
                    left,
                    IDLE_TIMEOUT,
                    &WORDING,
                    &mut held.received,
                )
                .await?;
            if end >= part.size {
                break;
            }
            part.settle(writer, held.claim, held.received, self.sender)
                .await?;
            let next = part.plan.lock().claim(shared.segment, None, Some(end));
            *held = Held {
                claim: next.unwrap_or((end, end)),
                received: 0,
            };
            if next.is_none() {
                return Ok(());
            }
        }
        if is_close_delimited {
            let mut probe = [0u8; 1];
            let extra = timeout(IDLE_TIMEOUT, self.conn()?.read(&mut probe))
                .await
                .map_err(|_| Exit::Failed("final read timeout".into()))?
                .map_err(|error| Exit::Failed(error.to_string()))?;
            if extra > 0 {
                return Err(Exit::Failed(
                    "unexpected extra bytes after expected content length".into(),
                ));
            }
        }
        Ok(())
    }
}

fn partial_length(head: &Head, (start, end): (u64, u64), size: u64) -> Result<u64, Exit> {
    let (first, last, total) = head
        .content_range
        .ok_or_else(|| Exit::Failed("206 without content-range".into()))?;
    if first != start || last < first || last >= end {
        return Err(Exit::Failed(format!(
            "unexpected content-range: {first}-{last}"
        )));
    }
    if total.is_some_and(|total| total != size) {
        return Err(Exit::Gone(format!(
            "content-range mismatch: expected size {size}, got {first}-{last}/{total:?}"
        )));
    }
    let len = last - first + 1;
    if head.content_length.is_some_and(|length| length != len) {
        return Err(Exit::Failed(format!(
            "content-length mismatch: expected {len}, got {} ({})",
            head.content_length.unwrap_or(0),
            head.status_line
        )));
    }
    Ok(len)
}
