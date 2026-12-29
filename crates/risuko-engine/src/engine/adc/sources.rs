use std::time::Duration;

use tokio::time::Instant;

use super::hub::{HubError, HubEvent, PLAIN, SECURE};
use super::net::Security;
use super::swarm::Swarm;
use super::worker::{self, Report, Target};
use crate::engine::segmented::{retry_delay, Exit, MAX_WORKERS};

pub(super) enum State {
    Idle(Instant),
    Requested {
        token: String,
        since: Instant,
        secure: bool,
    },
    Active,
    Dead,
}

pub(super) struct Source {
    pub state: State,
    failures: u32,
    plain_only: bool,
    rate: Option<u64>,
}

impl Source {
    pub(super) fn new() -> Self {
        Self {
            state: State::Idle(Instant::now()),
            failures: 0,
            plain_only: false,
            rate: None,
        }
    }

    fn fail(&mut self, base: Duration) {
        self.failures += 1;
        self.state = match retry_delay(base, self.failures) {
            Some(wait) => State::Idle(Instant::now() + wait),
            None => State::Dead,
        };
    }
}

impl Swarm {
    pub(super) async fn request_connections(&mut self) -> Result<(), HubError> {
        if !self.shared.has_work() {
            return Ok(());
        }
        let now = Instant::now();
        let mut in_flight = self
            .sources
            .values()
            .filter(|source| matches!(source.state, State::Requested { .. } | State::Active))
            .count();
        let ready: Vec<String> = self
            .sources
            .iter()
            .filter(|(_, source)| matches!(source.state, State::Idle(at) if at <= now))
            .map(|(sid, _)| sid.clone())
            .collect();
        for sid in ready {
            if in_flight >= MAX_WORKERS {
                break;
            }
            let token = self.next_token();
            let (Some(hub), Some(source)) = (&mut self.session.hub, self.sources.get_mut(&sid))
            else {
                break;
            };
            let user = hub.user(&sid);
            let is_banned = user
                .and_then(|user| self.senders.get(&user.cid))
                .is_some_and(|sender| self.shared.part.checks.banned(*sender));
            if is_banned {
                source.state = State::Dead;
                continue;
            }
            let Some(user) = user.filter(|user| user.tcp4 && user.ip4.is_some()) else {
                source.state = State::Dead;
                self.has_unreachable = true;
                continue;
            };
            let secure = user.tls && !source.plain_only;
            let protocol = if secure { SECURE } else { PLAIN };
            hub.request_connection(&sid, protocol, &token).await?;
            source.state = State::Requested {
                token,
                since: now,
                secure,
            };
            in_flight += 1;
        }
        Ok(())
    }

    pub(super) fn expire_requests(&mut self) {
        for source in self.sources.values_mut() {
            let is_expired = matches!(
                &source.state,
                State::Requested { since, .. } if since.elapsed() >= self.tuning.request_wait
            );
            if is_expired {
                source.fail(self.tuning.retry_base);
                self.last_error = Some("a user with the file did not open a connection".into());
            }
        }
    }

    pub(super) fn on_event(&mut self, event: HubEvent) {
        match event {
            HubEvent::Result {
                sid,
                token,
                size,
                tth,
            } => {
                let is_wanted = token == self.search.token
                    && size == self.shared.part.size
                    && tth.is_none_or(|tth| tth.eq_ignore_ascii_case(&self.shared.tth));
                if is_wanted {
                    self.sources.entry(sid).or_insert_with(Source::new);
                }
            }
            HubEvent::ConnectToMe {
                sid,
                protocol,
                port,
                token,
            } => self.connect_to(sid, &protocol, port, token),
            HubEvent::Refused {
                sid,
                code,
                text,
                token,
            } => {
                let Some(source) = self.sources.get_mut(&sid) else {
                    return;
                };
                let State::Requested {
                    token: asked,
                    secure,
                    ..
                } = &source.state
                else {
                    return;
                };
                if token.is_some_and(|token| token != *asked) {
                    return;
                }
                if *secure && code % 100 == 41 {
                    source.plain_only = true;
                    source.state = State::Idle(Instant::now());
                } else {
                    source.fail(self.tuning.retry_base);
                    self.last_error = Some(format!(
                        "a user with the file refused the connection: {text}"
                    ));
                }
            }
            HubEvent::Left { sid } => {
                if let Some(source) = self.sources.get_mut(&sid) {
                    if !matches!(source.state, State::Active) {
                        source.state = State::Dead;
                    }
                }
            }
        }
    }

    fn connect_to(&mut self, sid: String, protocol: &str, port: u16, token: String) {
        let user = self.session.hub.as_ref().and_then(|hub| hub.user(&sid));
        let (Some(user), Some(source)) = (user, self.sources.get_mut(&sid)) else {
            return;
        };
        let is_expected =
            matches!(&source.state, State::Requested { token: asked, .. } if *asked == token);
        let (true, Some(host)) = (is_expected, user.ip4.clone()) else {
            return;
        };
        let security = if protocol == SECURE {
            Security::Tls {
                keyprint: user.keyprint,
            }
        } else {
            Security::Plain
        };
        source.state = State::Active;
        let fresh = self.senders.len() as u32;
        let target = Target {
            sender: *self.senders.entry(user.cid.clone()).or_insert(fresh),
            sid,
            host,
            port,
            security,
            token,
            rate: source.rate,
        };
        self.running
            .spawn(worker::work(self.shared.clone(), target));
    }

    pub(super) fn take(&mut self, report: Report) -> Result<(), String> {
        let Some(source) = self.sources.get_mut(&report.sid) else {
            return match report.exit {
                Exit::Fatal(reason) => Err(reason),
                _ => Ok(()),
            };
        };
        source.rate = report.rate;
        if report.served {
            source.failures = 0;
        }
        match report.exit {
            Exit::Idle | Exit::Cancelled => source.state = State::Idle(Instant::now()),
            Exit::Busy(_) => {
                source.state = State::Idle(Instant::now() + self.tuning.slot_retry);
                self.last_error =
                    Some("every user with the file has all upload slots in use".into());
            }
            Exit::Gone(reason) => {
                source.state = State::Dead;
                self.last_error = Some(reason);
            }
            Exit::Corrupt => {
                source.state = State::Dead;
                self.last_error =
                    Some("a user sent data that does not match the file's hash (TTH)".into());
            }
            Exit::Failed(reason) => {
                source.fail(self.tuning.retry_base);
                self.last_error = Some(reason);
            }
            Exit::Fatal(reason) => return Err(reason),
        }
        Ok(())
    }
}
