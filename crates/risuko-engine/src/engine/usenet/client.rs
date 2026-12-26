use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use risuko_util::sync::Mutex;

use super::error::NntpError;
use super::nntp::canonical_message_id;
use super::profile::UsenetProviderProfile;
use super::providers::Providers;
use super::server::{Server, Wire, PIPELINE_DEPTH};
use super::yenc::{decode_yenc_part, DecodedYencPart};

const RETRY_BACKOFF: &[Duration] = &[
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];
const MAX_WINDOW: usize = 128;

pub(super) struct Client {
    providers: Arc<Providers>,
    wire: Arc<Wire>,
    servers: Vec<(String, Arc<Server>)>,
    preferred: Mutex<Option<String>>,
    pub(super) retry_backoff: &'static [Duration],
}

impl Drop for Client {
    fn drop(&mut self) {
        self.wire.cancel.cancel();
    }
}

impl Client {
    // The wire's cancel token must be the client's own, dropping the client fires it
    pub(super) fn new(providers: Arc<Providers>, wire: Wire) -> Self {
        let wire = Arc::new(wire);
        let server = |profile: &UsenetProviderProfile| {
            let server = Server::new(profile.clone(), wire.clone());
            (profile.id.clone(), server)
        };
        let servers = providers.all().iter().map(server).collect();
        Self {
            providers,
            wire,
            servers,
            preferred: Mutex::default(),
            retry_backoff: RETRY_BACKOFF,
        }
    }

    // How many articles to have asked for at once: enough for every connection of the
    // providers that come first, and a bound on the memory they take
    pub(super) fn window(&self) -> usize {
        let order = self.providers.ordered(None);
        let top = order.first().map(|profile| profile.priority);
        order
            .iter()
            .filter(|profile| Some(profile.priority) == top)
            .map(|profile| profile.max_connections as usize)
            .sum::<usize>()
            .saturating_mul(PIPELINE_DEPTH)
            .clamp(1, MAX_WINDOW)
    }

    pub(super) async fn close(self) {
        self.wire.cancel.cancel();
        let mut workers = std::mem::take(&mut *self.wire.workers.lock());
        while workers.join_next().await.is_some() {}
    }

    pub(super) async fn article(&self, message_id: &str) -> Result<DecodedYencPart, NntpError> {
        let message_id = canonical_message_id(message_id)?;
        tokio::select! {
            biased;
            _ = self.wire.cancel.cancelled() => Err(NntpError::Cancelled),
            part = self.with_retries(&message_id) => part,
        }
    }

    async fn with_retries(&self, message_id: &str) -> Result<DecodedYencPart, NntpError> {
        let mut backoff = self.retry_backoff.iter();
        loop {
            let error = match self.ask_providers(message_id).await {
                Ok(part) => return Ok(part),
                Err(error) => error,
            };
            // A provider that never delivered is more likely down or misconfigured than briefly away
            let has_delivered = self.wire.received.load(Ordering::Relaxed) > 0;
            match backoff.next() {
                Some(&delay) if has_delivered && error.is_worth_a_retry() => {
                    tokio::time::sleep(delay).await;
                }
                _ => return Err(error),
            }
        }
    }

    async fn ask_providers(&self, message_id: &str) -> Result<DecodedYencPart, NntpError> {
        let preferred = self.preferred.lock().clone();
        let order = self.providers.ordered(preferred.as_deref());
        if order.is_empty() {
            return Err(NntpError::InvalidProfile(
                "no enabled Usenet providers".into(),
            ));
        }
        let mut last_error = None;
        let mut busy = Vec::new();
        // First whoever has a free connection, then wait for the ones that were full
        for profile in &order {
            match self.ask(&profile.id, message_id, false).await {
                Err(NntpError::CapacityUnavailable) => busy.push(&profile.id),
                Err(error) if error.is_permanent() => return Err(error),
                Err(error) => last_error = Some(error),
                part => return part,
            }
        }
        for id in busy {
            match self.ask(id, message_id, true).await {
                Err(error) if error.is_permanent() => return Err(error),
                Err(error) => last_error = Some(error),
                part => return part,
            }
        }
        // Before an article counts as missing, the cooling providers are asked too
        if matches!(
            last_error,
            Some(NntpError::ArticleUnavailable { .. } | NntpError::ArticleCorrupt { .. })
        ) {
            for profile in self.providers.cooling_down() {
                if order.iter().any(|asked| asked.id == profile.id) {
                    continue;
                }
                match self.ask(&profile.id, message_id, true).await {
                    Err(error) if error.is_permanent() => return Err(error),
                    Err(_) => {}
                    part => return part,
                }
            }
        }
        Err(last_error.unwrap_or(NntpError::CapacityUnavailable))
    }

    async fn ask(
        &self,
        profile_id: &str,
        message_id: &str,
        may_wait: bool,
    ) -> Result<DecodedYencPart, NntpError> {
        let Some((_, server)) = self.servers.iter().find(|(id, _)| id == profile_id) else {
            return Err(NntpError::CapacityUnavailable);
        };
        let part = match server.article(message_id, may_wait).await {
            Ok(article) => tokio::task::spawn_blocking(move || decode_yenc_part(&article))
                .await
                .map_err(|error| NntpError::Io(error.to_string()))?
                .map_err(|message| NntpError::ArticleCorrupt { message }),
            Err(error) => Err(error),
        };
        match &part {
            Ok(_) => {
                self.providers.mark_success(profile_id);
                *self.preferred.lock() = Some(profile_id.to_string());
            }
            Err(error) => self.providers.mark_failure(profile_id, error),
        }
        part
    }
}

#[cfg(test)]
mod tests;
