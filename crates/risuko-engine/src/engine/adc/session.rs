use std::time::Duration;

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::hub::{Hub, HubError, HubEvent, Identity, MAX_HOLD_SECS};
use super::link::HubInfo;
use super::swarm::Tuning;

pub(super) const MAX_HUB_RECONNECTS: u32 = 3;
const MAX_NICK_TRIES: u32 = 4;

pub(super) struct HubSession {
    pub hub: Option<Hub>,
    info: HubInfo,
    identity: Identity,
    proxy: risuko_http::ProxyConnector,
    cancel: CancellationToken,
    tuning: Tuning,
    reconnects: u32,
    reconnect_at: Instant,
    joined: Option<Instant>,
    ban: Option<String>,
}

impl HubSession {
    pub(super) fn new(
        info: HubInfo,
        identity: Identity,
        proxy: risuko_http::ProxyConnector,
        cancel: CancellationToken,
        tuning: Tuning,
    ) -> Self {
        Self {
            hub: None,
            info,
            identity,
            proxy,
            cancel,
            tuning,
            reconnects: 0,
            reconnect_at: Instant::now(),
            joined: None,
            ban: None,
        }
    }

    async fn connect(&mut self) -> Result<Hub, HubError> {
        for _ in 0..MAX_NICK_TRIES {
            let connected = tokio::select! {
                () = self.cancel.cancelled() => return Err(HubError::Cancelled),
                connected = Hub::connect(&self.info, &self.identity, &self.proxy) => connected,
            };
            match connected {
                Err(HubError::NickTaken) => self.identity = self.identity.renamed(),
                other => return other,
            }
        }
        Err(HubError::NickTaken)
    }

    // The first login only waits when the hub says for how long, anything else ends the download
    pub(super) async fn join(&mut self, last_error: &mut Option<String>) -> Result<(), String> {
        match self.connect().await {
            Ok(hub) => {
                self.hub = Some(hub);
                self.joined = Some(Instant::now());
            }
            Err(error) => {
                let hold = error.hold();
                let Some(wait) = hold.and_then(|_| kick_wait(hold, self.tuning.kick_wait)) else {
                    return Err(error.to_string());
                };
                self.reconnect_at = Instant::now() + wait.max(self.tuning.retry_base);
                *last_error = Some(error.to_string());
            }
        }
        Ok(())
    }

    pub(super) async fn rejoin_if_due(&mut self, last_error: &mut Option<String>) -> bool {
        if self.hub.is_some() {
            return false;
        }
        let now = Instant::now();
        // judged when the session is lost, so a hub that drops every login still runs out
        let was_steady = self
            .joined
            .take()
            .is_some_and(|at| now.duration_since(at) >= self.tuning.steady_session);
        if was_steady {
            self.reconnects = 0;
        }
        if self.reconnects >= MAX_HUB_RECONNECTS || now < self.reconnect_at {
            return false;
        }
        self.reconnects += 1;
        match self.connect().await {
            Ok(hub) => {
                self.hub = Some(hub);
                self.joined = Some(Instant::now());
                true
            }
            Err(error) => {
                let backoff = self.tuning.retry_base * 2u32.pow(self.reconnects - 1);
                *last_error = Some(error.to_string());
                match error.hold() {
                    None if self.reconnects == MAX_HUB_RECONNECTS => {}
                    None => self.reconnect_at = now + backoff,
                    hold => match kick_wait(hold, self.tuning.kick_wait) {
                        Some(wait) => self.reconnect_at = Instant::now() + wait.max(backoff),
                        None => self.stay_away(last_error),
                    },
                }
                false
            }
        }
    }

    pub(super) fn lost(&mut self, error: HubError, last_error: &mut Option<String>) {
        self.hub = None;
        *last_error = Some(error.to_string());
        self.reconnect_at = Instant::now();
        if let HubError::Rejected { hold, .. } = error {
            // Coming straight back after a kick gets a client banned
            self.joined = None;
            match kick_wait(hold, self.tuning.kick_wait) {
                Some(wait) => self.reconnect_at += wait,
                None => self.stay_away(last_error),
            }
        }
    }

    fn stay_away(&mut self, last_error: &Option<String>) {
        self.reconnects = MAX_HUB_RECONNECTS;
        self.ban.clone_from(last_error);
    }

    pub(super) fn given_up(&self, last_error: &Option<String>) -> Option<String> {
        // A retry of the whole download must not come back before the hub allows it
        let is_out = self.hub.is_none()
            && self.reconnects >= MAX_HUB_RECONNECTS
            && Instant::now() >= self.reconnect_at;
        is_out.then(|| {
            self.ban
                .clone()
                .or_else(|| last_error.clone())
                .unwrap_or_else(|| "the connection to the hub was lost".into())
        })
    }

    pub(super) async fn next_event(&mut self) -> Result<HubEvent, HubError> {
        match &mut self.hub {
            Some(hub) => hub.next_event().await,
            None => std::future::pending().await,
        }
    }
}

fn kick_wait(hold: Option<i64>, default: Duration) -> Option<Duration> {
    match hold {
        Some(secs @ 0..=MAX_HOLD_SECS) => Some(Duration::from_secs(secs as u64)),
        Some(_) => None,
        None => Some(default),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hub_is_obeyed_up_to_ten_minutes() {
        let default = Duration::from_secs(120);
        let secs = |secs| Some(Duration::from_secs(secs));
        assert_eq!(kick_wait(None, default), secs(120));
        assert_eq!(kick_wait(Some(30), default), secs(30));
        assert_eq!(kick_wait(Some(600), default), secs(600));
        assert_eq!(kick_wait(Some(601), default), None);
        assert_eq!(kick_wait(Some(-1), default), None);
    }
}
