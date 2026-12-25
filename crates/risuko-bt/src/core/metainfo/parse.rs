use std::collections::{BTreeMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use bytes::Bytes;

use super::super::hash::{sha1, sha256, Id20, Id32};
use super::names::dedupe_file_list;
use super::v1::{check_meta_version, get_str, validate_info_v1};
use super::v2::{check_hybrid_layout, facade_of, has_v2, parse_v2};
use super::{MetaError, MetaVersion, TorrentMeta};
use crate::bencode::Value;

type PieceLayers = BTreeMap<Id32, Vec<u8>>;

pub fn parse_torrent(bytes: &[u8]) -> Result<TorrentMeta, MetaError> {
    let (value, info_span) = crate::bencode::decode_torrent(bytes)?;
    value
        .as_dict()
        .ok_or(MetaError::BadInfo("top-level not dict"))?;
    let info_raw = &bytes[info_span.ok_or(MetaError::MissingInfo)?];
    let info_value = value.get(b"info").ok_or(MetaError::MissingInfo)?;
    info_value
        .as_dict()
        .ok_or(MetaError::BadInfo("info not dict"))?;
    check_meta_version(info_value)?;

    let meta_version = match (info_value.get(b"pieces").is_some(), has_v2(info_value)) {
        (true, true) => MetaVersion::Hybrid,
        (true, false) => MetaVersion::V1,
        (false, true) => MetaVersion::V2,
        (false, false) => return Err(MetaError::BadInfo("info dict has neither v1 nor v2")),
    };

    let (mut info, info_v2, piece_layers) = match meta_version {
        MetaVersion::V1 => {
            let mut info = validate_info_v1(info_value)?;
            dedupe_file_list(&mut info.files);
            (info, None, PieceLayers::new())
        }
        MetaVersion::Hybrid => {
            let mut info = validate_info_v1(info_value)?;
            let v2 = parse_v2(info_value)?;
            check_hybrid_layout(&info, &v2)?;
            info.private |= v2.info.private;
            dedupe_file_list(&mut info.files);
            (info, Some(v2.info), parse_piece_layers(&value)?)
        }
        MetaVersion::V2 => {
            let v2 = parse_v2(info_value)?.info;
            let layers = parse_piece_layers(&value)?;
            let lacks_layer = v2.files.iter().any(|file| {
                file.length > u64::from(v2.piece_length) && !layers.contains_key(&file.pieces_root)
            });
            if lacks_layer {
                return Err(MetaError::MissingPieceLayers);
            }
            (facade_of(&v2), Some(v2), layers)
        }
    };
    let info_hash_v2 = meta_version.has_v2().then(|| sha256(info_raw));
    // A pure v2 torrent goes by its truncated v2 hash on the wire
    let info_hash = match info_hash_v2 {
        Some(v2) if meta_version == MetaVersion::V2 => v2.truncate_to_id20(),
        _ => sha1(info_raw),
    };
    let (bootstrap_nodes, bootstrap_hosts) = parse_bootstrap_nodes(&value);
    let info_bytes = Bytes::copy_from_slice(info_raw);
    info.pieces = shared_pieces(&info_bytes, &info.pieces);

    Ok(TorrentMeta {
        info,
        announce: get_str(&value, b"announce"),
        announce_list: tier_list(&value, b"announce-list"),
        obfuscate_announce_list: tier_list(&value, b"obfuscate-announce-list"),
        url_list: value
            .get(b"url-list")
            .map(crate::webseed::parse_url_list)
            .unwrap_or_default(),
        bootstrap_nodes,
        bootstrap_hosts,
        comment: get_str(&value, b"comment"),
        creation_date: value.get(b"creation date").and_then(Value::as_int),
        info_hash,
        info_v2,
        info_hash_v2,
        meta_version,
        piece_layers,
        info_bytes,
    })
}

// The hashes are most of a torrent, and a client may hold many torrents
fn shared_pieces(info: &Bytes, pieces: &[u8]) -> Bytes {
    let key = format!("6:pieces{}:", pieces.len());
    let at = info
        .windows(key.len())
        .position(|part| part == key.as_bytes());
    let found = at.and_then(|at| info.get(at + key.len()..)?.get(..pieces.len()));
    match found.filter(|found| *found == pieces) {
        Some(found) => info.slice_ref(found),
        None => Bytes::copy_from_slice(pieces),
    }
}

fn tier_list(value: &Value, key: &[u8]) -> Vec<Vec<String>> {
    let Some(tiers) = value.get(key).and_then(Value::as_list) else {
        return Vec::new();
    };
    tiers
        .iter()
        .filter_map(Value::as_list)
        .map(|urls| {
            urls.iter()
                .filter_map(|u| u.as_str().map(String::from))
                .collect()
        })
        .collect()
}

type BootstrapNodes = (Vec<(Id20, SocketAddr)>, Vec<(String, u16)>);

const MAX_BOOTSTRAP_NODES: usize = 4096;

fn compact_node(chunk: &[u8]) -> Option<(Id20, SocketAddr)> {
    let (id, rest) = chunk.split_at_checked(Id20::LEN)?;
    let (ip, port) = rest.split_at_checked(rest.len().checked_sub(2)?)?;
    let ip: IpAddr = match ip.len() {
        4 => Ipv4Addr::from(<[u8; 4]>::try_from(ip).ok()?).into(),
        _ => Ipv6Addr::from(<[u8; 16]>::try_from(ip).ok()?).into(),
    };
    let addr = SocketAddr::new(ip, u16::from_be_bytes(port.try_into().ok()?));
    crate::dht::public_dht_endpoint(addr).then_some((Id20::from_slice(id).ok()?, addr))
}

// A `[host, port]` pair, addresses that no node can have are left out
fn listed_node(entry: &Value, is_v6: bool) -> Option<(String, u16)> {
    let pair = entry.as_list()?;
    let host = pair.first()?.as_str()?.trim();
    let port = u16::try_from(pair.get(1)?.as_int()?).ok()?;
    if port == 0 || host.is_empty() || host.contains('\0') {
        return None;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        let is_public = crate::dht::public_dht_endpoint(SocketAddr::new(ip, port));
        if !is_public || (is_v6 && !ip.is_ipv6()) {
            return None;
        }
    }
    Some((host.to_string(), port))
}

fn parse_bootstrap_nodes(value: &Value) -> BootstrapNodes {
    let mut nodes = Vec::new();
    let mut hosts = Vec::new();
    let mut seen_addrs = HashSet::new();
    let mut seen_hosts = HashSet::new();
    for (key, width, is_v6) in [
        (b"nodes".as_slice(), 26, false),
        (b"nodes6".as_slice(), 38, true),
    ] {
        let Some(list) = value.get(key) else {
            continue;
        };
        if let Some(raw) = list.as_bytes() {
            for node in raw.chunks_exact(width).filter_map(compact_node) {
                if nodes.len() + hosts.len() >= MAX_BOOTSTRAP_NODES {
                    break;
                }
                if seen_addrs.insert(node.1) {
                    nodes.push(node);
                }
            }
            continue;
        }
        let entries = list.as_list().unwrap_or_default();
        for host in entries.iter().filter_map(|e| listed_node(e, is_v6)) {
            if nodes.len() + hosts.len() >= MAX_BOOTSTRAP_NODES {
                break;
            }
            if seen_hosts.insert(host.clone()) {
                hosts.push(host);
            }
        }
    }
    (nodes, hosts)
}

fn parse_piece_layers(top: &Value) -> Result<PieceLayers, MetaError> {
    let Some(value) = top.get(b"piece layers") else {
        return Ok(PieceLayers::new());
    };
    let dict = value
        .as_dict()
        .ok_or(MetaError::BadInfoV2("piece layers not dict"))?;
    let mut out = PieceLayers::new();
    for (k, v) in dict {
        let root = Id32::from_slice(k)
            .map_err(|_| MetaError::BadInfoV2("piece layers key not 32 bytes"))?;
        let bytes = v
            .as_bytes()
            .ok_or(MetaError::BadInfoV2("piece layers value not bytes"))?;
        if bytes.len() % 32 != 0 {
            return Err(MetaError::BadInfoV2(
                "piece layers value length not multiple of 32",
            ));
        }
        out.insert(root, bytes.to_vec());
    }
    Ok(out)
}
