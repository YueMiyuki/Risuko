use std::collections::HashMap;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio::time::timeout;

use super::net::{self, Security, Stream};
use super::proto::{self, Message, HASH_LEN};
use super::types::HubInfo;
use crate::engine::error_code::HUB_STAY_AWAY;

const MAX_LINE: usize = 64 * 1024;
const LOGIN_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const MAX_HOLD_SECS: i64 = 600;
pub(super) const PLAIN: &str = "ADC/1.0";
pub(super) const SECURE: &str = "ADCS/0.10";

#[derive(Debug, Clone)]
pub(super) struct Identity {
    pub pid: [u8; HASH_LEN],
    pub cid: [u8; HASH_LEN],
    pub nick: String,
}

impl Identity {
    pub fn new(pid: [u8; HASH_LEN]) -> Self {
        Self {
            pid,
            cid: proto::tiger(&pid),
            nick: format!("Risuko-{:04X}", rand::random::<u16>()),
        }
    }

    pub fn renamed(&self) -> Self {
        Self::new(self.pid)
    }

    pub fn cid_text(&self) -> String {
        proto::base32(&self.cid)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct User {
    pub cid: String,
    pub nick: String,
    pub ip4: Option<String>,
    pub tcp4: bool,
    pub tls: bool,
    pub keyprint: Option<[u8; 32]>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum HubEvent {
    Result {
        sid: String,
        token: String,
        size: u64,
        tth: Option<String>,
    },
    ConnectToMe {
        sid: String,
        protocol: String,
        port: u16,
        token: String,
    },
    Refused {
        sid: String,
        code: u32,
        text: String,
        token: Option<String>,
    },
    Left {
        sid: String,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum HubError {
    NickTaken,
    PasswordRequired,
    // `hold` is how many seconds the hub wants us to stay away, negative for good
    Rejected { reason: String, hold: Option<i64> },
    Io(String),
    Cancelled,
}

impl HubError {
    fn closed(message: &Message) -> Self {
        Self::Rejected {
            reason: message
                .named_after(1, "MS")
                .unwrap_or("the hub closed the session")
                .to_string(),
            hold: hold_time(message, 1),
        }
    }

    pub fn hold(&self) -> Option<i64> {
        match self {
            Self::Rejected { hold, .. } => *hold,
            _ => None,
        }
    }
}

fn hold_time(message: &Message, positional: usize) -> Option<i64> {
    let raw = message.named_after(positional, "TL")?;
    match raw.parse::<i64>() {
        Ok(secs) => Some(secs),
        Err(err) => match err.kind() {
            std::num::IntErrorKind::PosOverflow => Some(i64::MAX),
            std::num::IntErrorKind::NegOverflow => Some(-1),
            _ => None,
        },
    }
}

impl std::fmt::Display for HubError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NickTaken => f.write_str("the hub says the nickname is taken"),
            Self::PasswordRequired => {
                f.write_str("the hub only admits registered users (it asked for a password)")
            }
            Self::Rejected { reason, hold } => {
                write!(f, "the hub refused the connection: {reason}")?;
                match hold {
                    Some(..0) => write!(f, "; {HUB_STAY_AWAY} for good"),
                    Some(secs) if *secs > MAX_HOLD_SECS => {
                        write!(f, "; {HUB_STAY_AWAY} for {secs} seconds")
                    }
                    _ => Ok(()),
                }
            }
            Self::Io(reason) => write!(f, "hub connection: {reason}"),
            Self::Cancelled => f.write_str("cancelled"),
        }
    }
}

pub(super) struct Hub {
    reader: BufReader<ReadHalf<Stream>>,
    writer: WriteHalf<Stream>,
    buf: Vec<u8>,
    pub sid: String,
    users: HashMap<String, User>,
}

impl Hub {
    pub async fn connect(
        info: &HubInfo,
        identity: &Identity,
        proxy: &risuko_http::ProxyConnector,
    ) -> Result<Self, HubError> {
        let security = if info.tls {
            Security::Tls {
                keyprint: info.keyprint,
            }
        } else {
            Security::Plain
        };
        let stream = net::open(proxy, &info.host, info.port, &security)
            .await
            .map_err(HubError::Io)?;
        let (reader, writer) = tokio::io::split(stream);
        let mut hub = Self {
            reader: BufReader::new(reader),
            writer,
            buf: Vec::new(),
            sid: String::new(),
            users: HashMap::new(),
        };
        timeout(LOGIN_TIMEOUT, hub.login(identity))
            .await
            .map_err(|_| HubError::Io("the hub did not finish the login in time".into()))??;
        Ok(hub)
    }

    async fn login(&mut self, identity: &Identity) -> Result<(), HubError> {
        self.send("HSUP ADBASE ADTIGR\n").await?;
        loop {
            let message = self.read_message().await?;
            match (message.kind, message.command.as_str()) {
                ('I', "SUP") => {
                    if !message.params.iter().any(|feature| feature == "ADTIGR") {
                        return Err(HubError::Rejected {
                            reason: "the hub does not use Tiger tree hashes".into(),
                            hold: None,
                        });
                    }
                }
                ('I', "SID") => {
                    self.sid = message.params.first().cloned().unwrap_or_default();
                    let info = proto::line(
                        "BINF",
                        &[&self.sid],
                        &[
                            format!("ID{}", identity.cid_text()),
                            format!("PD{}", proto::base32(&identity.pid)),
                            format!("NI{}", identity.nick),
                            "APRisuko".to_string(),
                            format!("VE{}", env!("CARGO_PKG_VERSION")),
                            "SL0".to_string(),
                            "SS0".to_string(),
                            "SF0".to_string(),
                            "HN1".to_string(),
                            "HR0".to_string(),
                            "HO0".to_string(),
                            "I40.0.0.0".to_string(),
                            "SUADC0".to_string(),
                        ],
                    );
                    self.send(&info).await?;
                }
                ('I', "GPA") => return Err(HubError::PasswordRequired),
                ('I', "STA") => Self::check_status(&message)?,
                ('I', "QUI") => {
                    let sid = message.params.first().cloned().unwrap_or_default();
                    if self.sid.is_empty() || sid == self.sid {
                        return Err(HubError::closed(&message));
                    }
                    self.users.remove(&sid);
                }
                ('B', "INF") => {
                    let own = message.from.as_deref() == Some(self.sid.as_str());
                    self.apply_info(&message);
                    if own && !self.sid.is_empty() {
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
    }

    fn check_status(message: &Message) -> Result<(), HubError> {
        let code: u32 = message
            .params
            .first()
            .and_then(|code| code.parse().ok())
            .unwrap_or(0);
        if code / 100 < 2 {
            return Ok(());
        }
        let text = message.params.get(1).cloned().unwrap_or_default();
        Err(match code % 100 {
            22 => HubError::NickTaken,
            23 => HubError::PasswordRequired,
            _ => HubError::Rejected {
                reason: format!("{text} (code {code})"),
                // Code 31 is a permanent ban and may come without a time
                hold: hold_time(message, 2).or((code % 100 == 31).then_some(-1)),
            },
        })
    }

    fn apply_info(&mut self, message: &Message) {
        let Some(sid) = message.from.clone() else {
            return;
        };
        let user = self.users.entry(sid).or_default();
        for param in &message.params {
            let Some((name, value)) = param.split_at_checked(2) else {
                continue;
            };
            match name {
                "ID" => user.cid = value.to_string(),
                "NI" => user.nick = value.to_string(),
                "I4" => {
                    user.ip4 = (!value.is_empty() && value != "0.0.0.0").then(|| value.to_string())
                }
                "SU" => {
                    let features: Vec<&str> = value.split(',').collect();
                    user.tcp4 = features.contains(&"TCP4");
                    user.tls = features.contains(&"ADC0") || features.contains(&"ADCS");
                }
                "KP" => user.keyprint = net::parse_keyprint(value),
                _ => {}
            }
        }
    }

    async fn send(&mut self, line: &str) -> Result<(), HubError> {
        self.writer
            .write_all(line.as_bytes())
            .await
            .map_err(|error| HubError::Io(error.to_string()))
    }

    async fn read_message(&mut self) -> Result<Message, HubError> {
        loop {
            let room = (MAX_LINE + 1).saturating_sub(self.buf.len()) as u64;
            let read = (&mut self.reader)
                .take(room)
                .read_until(b'\n', &mut self.buf)
                .await
                .map_err(|error| HubError::Io(error.to_string()))?;
            if self.buf.len() > MAX_LINE {
                return Err(HubError::Io("the hub sent an overlong line".into()));
            }
            if self.buf.last() != Some(&b'\n') {
                if read == 0 {
                    return Err(HubError::Io("the hub closed the connection".into()));
                }
                continue;
            }
            let text = String::from_utf8_lossy(&self.buf).into_owned();
            self.buf.clear();
            if let Some(message) = Message::parse(&text) {
                return Ok(message);
            }
        }
    }

    pub async fn next_event(&mut self) -> Result<HubEvent, HubError> {
        loop {
            let message = self.read_message().await?;
            let from = message.from.clone().unwrap_or_default();
            match (message.kind, message.command.as_str()) {
                ('B', "INF") => self.apply_info(&message),
                ('I', "QUI") => {
                    let sid = message.params.first().cloned().unwrap_or_default();
                    if sid == self.sid {
                        return Err(HubError::closed(&message));
                    }
                    self.users.remove(&sid);
                    return Ok(HubEvent::Left { sid });
                }
                ('I', "STA") => Self::check_status(&message)?,
                ('D', "RES") | ('E', "RES") => {
                    let size = message.named("SI").and_then(|size| size.parse().ok());
                    if let (Some(size), Some(token)) = (size, message.named("TO")) {
                        return Ok(HubEvent::Result {
                            sid: from,
                            token: token.to_string(),
                            size,
                            tth: message.named("TR").map(str::to_string),
                        });
                    }
                }
                ('D', "CTM") | ('E', "CTM") => {
                    if let [protocol, port, token, ..] = message.params.as_slice() {
                        if let Ok(port) = port.parse() {
                            return Ok(HubEvent::ConnectToMe {
                                sid: from,
                                protocol: protocol.clone(),
                                port,
                                token: token.clone(),
                            });
                        }
                    }
                }
                ('D', "STA") | ('E', "STA") => {
                    let code = message
                        .params
                        .first()
                        .and_then(|code| code.parse().ok())
                        .unwrap_or(0);
                    if code / 100 > 0 {
                        return Ok(HubEvent::Refused {
                            sid: from,
                            code,
                            text: message.params.get(1).cloned().unwrap_or_default(),
                            token: message.named_after(2, "TO").map(str::to_string),
                        });
                    }
                }
                _ => {}
            }
        }
    }

    pub async fn search(&mut self, tth: &str, token: &str) -> Result<(), HubError> {
        let line = format!("FSCH {} +TCP4 TR{tth} TO{token}\n", self.sid);
        self.send(&line).await
    }

    pub async fn request_connection(
        &mut self,
        sid: &str,
        protocol: &str,
        token: &str,
    ) -> Result<(), HubError> {
        let line = format!("DRCM {} {sid} {protocol} {token}\n", self.sid);
        self.send(&line).await
    }

    pub fn user(&self, sid: &str) -> Option<&User> {
        self.users.get(sid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hold_time_treats_overflowing_ban_durations_as_permanent_or_max() {
        let msg = |line: &str| Message::parse(line).unwrap();

        assert_eq!(hold_time(&msg("IQUI AAAA TL60\n"), 1), Some(60));
        assert_eq!(hold_time(&msg("IQUI AAAA TL-1\n"), 1), Some(-1));
        assert_eq!(
            hold_time(&msg("IQUI AAAA TL99999999999999999999999\n"), 1),
            Some(i64::MAX)
        );
        assert_eq!(
            hold_time(&msg("IQUI AAAA TL-99999999999999999999999\n"), 1),
            Some(-1)
        );
        assert_eq!(hold_time(&msg("IQUI AAAA TLabc\n"), 1), None);
        assert_eq!(hold_time(&msg("IQUI AAAA MSbye\n"), 1), None);

        let pos = HubError::closed(&msg("IQUI AAAA MSbanned TL99999999999999999999999\n"));
        assert_eq!(pos.hold(), Some(i64::MAX));
        assert!(pos.to_string().contains(HUB_STAY_AWAY), "{pos}");

        let neg = HubError::closed(&msg("IQUI AAAA MSbanned TL-99999999999999999999999\n"));
        assert_eq!(neg.hold(), Some(-1));
        assert!(neg.to_string().contains("for good"), "{neg}");
    }
}
