use std::collections::HashSet;
use std::net::SocketAddr;
use std::str::FromStr;
use std::time::Duration;

use futures_util::{future, stream, Stream, StreamExt};

use super::hash::{Id20, Id32};

const PEER_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CONCURRENT_PEER_LOOKUPS: usize = 8;
const MAX_MAGNET_TRACKERS: usize = 64;
const MAX_MAGNET_WEB_SEEDS: usize = 32;
const MAX_SO_TOTAL: usize = 100_000;

#[derive(Debug, thiserror::Error)]
pub enum MagnetError {
    #[error("magnet: expected scheme magnet:, got {0:?}")]
    BadScheme(String),
    #[error("magnet: missing info-hash (xt=urn:btih:.. or xt=urn:btmh:..)")]
    MissingInfoHash,
    #[error("magnet: bad info-hash: {0}")]
    BadInfoHash(String),
    #[error("magnet: parse error: {0}")]
    Parse(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MagnetPeer {
    Addr(SocketAddr),
    Host(String, u16),
}

impl MagnetPeer {
    fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        if let Ok(addr) = raw.parse::<SocketAddr>() {
            return (addr.port() != 0).then_some(Self::Addr(addr));
        }
        let (host, port) = raw.rsplit_once(':')?;
        let port = port.parse::<u16>().ok().filter(|port| *port != 0)?;
        if host.is_empty() || host.contains([':', '[', ']', '/', ' ']) {
            return None;
        }
        Some(Self::Host(host.to_ascii_lowercase(), port))
    }

    pub async fn resolve(&self) -> Vec<SocketAddr> {
        match self {
            Self::Addr(addr) => vec![*addr],
            Self::Host(host, port) => tokio::time::timeout(
                PEER_LOOKUP_TIMEOUT,
                tokio::net::lookup_host((host.as_str(), *port)),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .map(|addrs| addrs.collect())
            .unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Magnet {
    info_hash: Id20,
    info_hash_v1: Option<Id20>,
    info_hash_v2: Option<Id32>,
    pub trackers: Vec<String>,
    pub web_seeds: Vec<String>,
    pub display_name: Option<String>,
    pub select_only: Option<Vec<usize>>,
    pub peers: Vec<MagnetPeer>,
}

fn strip_prefix_ignore_case<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    let head = value.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &value[prefix.len()..])
}

fn parse_select_only(value: &str, out: &mut Vec<usize>) -> Option<()> {
    const MAX_SO_RANGE: usize = 100_000;
    for part in value.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (first, last) = match part.split_once('-') {
            Some((a, b)) => (a.parse::<usize>().ok()?, b.parse::<usize>().ok()?),
            None => {
                let i = part.parse::<usize>().ok()?;
                (i, i)
            }
        };
        if last < first || last - first >= MAX_SO_RANGE {
            return None;
        }
        if out.len().saturating_add(last - first + 1) > MAX_SO_TOTAL {
            return None;
        }
        out.extend(first..=last);
    }
    Some(())
}

impl Magnet {
    pub fn info_hash(&self) -> Id20 {
        self.info_hash
    }

    pub fn info_hash_v1(&self) -> Option<Id20> {
        self.info_hash_v1
    }

    pub fn info_hash_v2(&self) -> Option<Id32> {
        self.info_hash_v2
    }

    pub fn parse(input: &str) -> Result<Self, MagnetError> {
        let input = input.trim();
        if input.len() == 40 {
            if let Ok(id) = Id20::from_str(input) {
                return Ok(Self {
                    info_hash: id,
                    info_hash_v1: Some(id),
                    info_hash_v2: None,
                    trackers: vec![],
                    web_seeds: vec![],
                    display_name: None,
                    select_only: None,
                    peers: vec![],
                });
            }
        }

        let url =
            url::Url::parse(input).map_err(|e| MagnetError::Parse(format!("invalid URL: {e}")))?;
        if url.scheme() != "magnet" {
            return Err(MagnetError::BadScheme(url.scheme().to_owned()));
        }

        let mut info_hash_v1: Option<Id20> = None;
        let mut info_hash_v2: Option<Id32> = None;
        let mut trackers = Vec::new();
        let mut web_seeds: Vec<String> = Vec::new();
        let mut display_name: Option<String> = None;
        let mut select_only: Vec<usize> = Vec::new();
        let mut so_invalid = false;
        let mut peers: Vec<MagnetPeer> = Vec::new();

        for (k, v) in url.query_pairs() {
            match &*k {
                "xt" => {
                    if let Some(rest) = strip_prefix_ignore_case(&v, "urn:btih:") {
                        let id = Id20::from_str(rest.trim())
                            .map_err(|_| MagnetError::BadInfoHash(rest.into()))?;
                        info_hash_v1 = Some(id);
                    } else if let Some(rest) = strip_prefix_ignore_case(&v, "urn:btmh:") {
                        let raw = hex::decode(rest.trim())
                            .map_err(|_| MagnetError::BadInfoHash(rest.into()))?;
                        if raw.len() != 34 || raw[0] != 0x12 || raw[1] != 0x20 {
                            return Err(MagnetError::BadInfoHash(format!(
                                "btmh requires sha-256 multihash (0x12 0x20 + 32 bytes), got {} bytes",
                                raw.len()
                            )));
                        }
                        let id = Id32::from_slice(&raw[2..])
                            .map_err(|_| MagnetError::BadInfoHash(rest.into()))?;
                        info_hash_v2 = Some(id);
                    }
                }
                "tr" => {
                    for url in crate::torrent::split_tracker_list(&v) {
                        if trackers.len() < MAX_MAGNET_TRACKERS
                            && !trackers.iter().any(|known| known == url)
                        {
                            trackers.push(url.to_string());
                        }
                    }
                }
                "ws" => {
                    let url = v.trim();
                    if !url.is_empty()
                        && web_seeds.len() < MAX_MAGNET_WEB_SEEDS
                        && !web_seeds.iter().any(|known| known == url)
                    {
                        web_seeds.push(url.to_string());
                    }
                }
                "dn" => display_name = Some(v.into_owned()),
                "x.pe" => {
                    const MAX_MAGNET_PEERS: usize = 64;
                    if peers.len() < MAX_MAGNET_PEERS {
                        if let Some(peer) = MagnetPeer::parse(&v) {
                            if !peers.contains(&peer) {
                                peers.push(peer);
                            }
                        }
                    }
                }
                "so" if !so_invalid => {
                    so_invalid = parse_select_only(&v, &mut select_only).is_none();
                    if so_invalid {
                        select_only.clear();
                        tracing::debug!("ignoring invalid magnet so= selection");
                    }
                }
                _ => {}
            }
        }

        let info_hash = match (info_hash_v1, info_hash_v2) {
            (Some(v1), _) => v1,
            (None, Some(v2)) => v2.truncate_to_id20(),
            (None, None) => return Err(MagnetError::MissingInfoHash),
        };

        select_only.sort_unstable();
        select_only.dedup();
        Ok(Self {
            info_hash,
            info_hash_v1,
            info_hash_v2,
            trackers,
            web_seeds,
            display_name,
            select_only: (!select_only.is_empty()).then_some(select_only),
            peers,
        })
    }

    pub fn resolve_peers(&self) -> impl Stream<Item = SocketAddr> + Send + 'static {
        let mut seen = HashSet::new();
        stream::iter(self.peers.clone())
            .map(|peer| async move { peer.resolve().await })
            .buffer_unordered(MAX_CONCURRENT_PEER_LOOKUPS)
            .flat_map(stream::iter)
            .filter(move |addr| future::ready(seen.insert(*addr)))
    }
}

#[cfg(test)]
mod tests;
