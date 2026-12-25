use std::sync::atomic::Ordering;
use std::sync::Arc;

use tokio::sync::mpsc;

use crate::error::SlskError;
use crate::requests::CODE_SEARCH_RESPONSE;
use crate::session::{Inner, Session};
use crate::types::{parse_search_response, write_file_entry, RemoteFile, SearchResponse};
use crate::waiters::lock;
use crate::wire::{compress, Writer};

const MAX_QUERY: usize = 256;
const MAX_SEARCH_HITS: usize = 100;
const RESPONSE_QUEUE: usize = 256;

pub struct SearchStream {
    pub rx: mpsc::Receiver<SearchResponse>,
    token: u32,
    inner: Arc<Inner>,
}

impl Drop for SearchStream {
    fn drop(&mut self) {
        lock(&self.inner.searches).remove(&self.token);
    }
}

impl Session {
    pub fn search(&self, query: &str) -> Result<SearchStream, SlskError> {
        let query = query.trim();
        if query.is_empty() || query.len() > MAX_QUERY {
            return Err(SlskError::Invalid(
                "the search needs 1 to 256 characters".into(),
            ));
        }
        let inner = self.ensure_alive()?;
        let token = inner.new_token();
        let (tx, rx) = mpsc::channel(RESPONSE_QUEUE);
        lock(&inner.searches).insert(token, tx);
        inner.send_server(Writer::new().u32(token).str(query).frame32(26));
        Ok(SearchStream {
            rx,
            token,
            inner: inner.clone(),
        })
    }
}

impl Inner {
    // Waiting for a permit stops reading from that peer, so a burst is slowed down, not lost
    pub async fn on_search_response(self: &Arc<Self>, frame: Vec<u8>) {
        if lock(&self.searches).is_empty() {
            return;
        }
        let Ok(permit) = self.parse_permits.clone().acquire_owned().await else {
            return;
        };
        let inner = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let Ok(response) = parse_search_response(&frame[8..]) else {
                return;
            };
            if let Some(tx) = lock(&inner.searches).get(&response.token) {
                let _ = tx.try_send(response);
            }
        });
    }

    pub fn on_search_request(self: &Arc<Self>, user: String, token: u32, query: String) {
        if !self.is_sharing() || user == self.username() || query.len() > MAX_QUERY {
            return;
        }
        let Ok(permit) = self.search_replies.clone().try_acquire_owned() else {
            return;
        };
        let inner = self.clone();
        self.spawn(async move {
            let _permit = permit;
            let shares = inner.shared();
            let hits = tokio::task::spawn_blocking(move || shares.search(&query, MAX_SEARCH_HITS))
                .await
                .unwrap_or_default();
            if hits.is_empty() {
                return;
            }
            if let Ok(link) = inner.peer_link(&user).await {
                link.send(inner.search_reply(token, &hits));
            }
        });
    }

    fn search_reply(&self, token: u32, hits: &[RemoteFile]) -> Vec<u8> {
        let (queued, active) = lock(&self.uploads).counts();
        let mut body = Writer::new()
            .str(self.username())
            .u32(token)
            .u32(hits.len() as u32);
        for hit in hits {
            body = write_file_entry(body, &hit.path, hit.size, &[]);
        }
        let body = body
            .bool(active < self.slots.load(Ordering::Relaxed))
            .u32(self.average_upload_speed.load(Ordering::Relaxed))
            .u32(queued as u32)
            .u32(0)
            .u32(0)
            .finish();
        Writer::new()
            .raw(&compress(&body))
            .frame32(CODE_SEARCH_RESPONSE)
    }
}
