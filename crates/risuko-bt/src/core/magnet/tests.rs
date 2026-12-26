use super::*;

#[test]
fn parse_basic_hex() {
    let m = Magnet::parse("magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&dn=Hello")
        .unwrap();
    assert_eq!(
        m.info_hash.to_hex(),
        "cab507494d02ebb1178b38f2e9d7be299c86b862"
    );
    assert_eq!(m.display_name.as_deref(), Some("Hello"));
}

#[test]
fn parse_base32() {
    let m = Magnet::parse("magnet:?xt=urn:btih:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA").unwrap();
    assert_eq!(m.info_hash.0, [0u8; 20]);
}

#[test]
fn parse_trackers_and_so() {
    let m = Magnet::parse(
        "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&tr=http://a/announce&tr=udp://b:80&so=0,2-4",
    )
    .unwrap();
    assert_eq!(m.trackers.len(), 2);
    assert_eq!(m.select_only.as_deref(), Some(&[0usize, 2, 3, 4][..]));
}

#[test]
fn parse_x_pe_peers() {
    let m = Magnet::parse(
        "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862\
         &x.pe=203.0.113.5:6881&x.pe=%5B2001:db8::1%5D:51413&x.pe=Peer.Example:7000\
         &x.pe=bad&x.pe=203.0.113.5:0&x.pe=203.0.113.5:6881",
    )
    .unwrap();
    assert_eq!(
        m.peers,
        vec![
            MagnetPeer::Addr("203.0.113.5:6881".parse().unwrap()),
            MagnetPeer::Addr("[2001:db8::1]:51413".parse().unwrap()),
            MagnetPeer::Host("peer.example".into(), 7000),
        ]
    );
}

#[tokio::test]
async fn resolve_peers_streams_deduplicated_addresses() {
    let mut m = Magnet::parse(
        "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862\
         &x.pe=203.0.113.5:6881&x.pe=127.0.0.1:7000&x.pe=localhost:7000",
    )
    .unwrap();
    m.peers.push(MagnetPeer::Host("127.0.0.1".into(), 7000));
    let addrs: Vec<SocketAddr> = m.resolve_peers().collect().await;
    let loopback: SocketAddr = "127.0.0.1:7000".parse().unwrap();
    assert!(addrs.contains(&"203.0.113.5:6881".parse().unwrap()));
    assert_eq!(addrs.iter().filter(|a| **a == loopback).count(), 1);
}

#[test]
fn parse_bare_hex() {
    let m = Magnet::parse("cab507494d02ebb1178b38f2e9d7be299c86b862").unwrap();
    assert_eq!(m.trackers.len(), 0);
}

#[test]
fn reject_missing_xt() {
    assert!(matches!(
        Magnet::parse("magnet:?dn=nothing"),
        Err(MagnetError::MissingInfoHash),
    ));
}

#[test]
fn parse_v2_btmh() {
    let mut multihash = vec![0x12u8, 0x20];
    multihash.extend_from_slice(&[0u8; 32]);
    let hex = hex::encode(multihash);
    let m = Magnet::parse(&format!("magnet:?xt=urn:btmh:{hex}")).unwrap();
    assert!(m.info_hash_v1().is_none());
    let v2 = m.info_hash_v2().unwrap();
    assert_eq!(v2.0, [0u8; 32]);
    assert_eq!(m.info_hash().0, [0u8; 20]);
}

#[test]
fn parse_hybrid_magnet() {
    let mut multihash = vec![0x12u8, 0x20];
    multihash.extend_from_slice(&[0xabu8; 32]);
    let v2hex = hex::encode(multihash);
    let v1hex = "cab507494d02ebb1178b38f2e9d7be299c86b862";
    let m = Magnet::parse(&format!("magnet:?xt=urn:btih:{v1hex}&xt=urn:btmh:{v2hex}")).unwrap();
    let v1 = m.info_hash_v1().unwrap();
    assert_eq!(v1.to_hex(), v1hex);
    assert_eq!(m.info_hash_v2().unwrap().0, [0xabu8; 32]);
    assert_eq!(m.info_hash(), v1);
}

#[test]
fn reject_btmh_wrong_multihash_code() {
    let mut bad = vec![0x11u8, 0x14];
    bad.extend_from_slice(&[0u8; 20]);
    let hex = hex::encode(bad);
    assert!(matches!(
        Magnet::parse(&format!("magnet:?xt=urn:btmh:{hex}")),
        Err(MagnetError::BadInfoHash(_)),
    ));
}

#[test]
fn so_total_is_capped() {
    let base = "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862";
    let many = ["0-99998"; 3].join(",");
    assert!(Magnet::parse(&format!("{base}&so={many}"))
        .unwrap()
        .select_only
        .is_none());
    assert!(Magnet::parse(&format!("{base}&so=0-99998"))
        .unwrap()
        .select_only
        .is_some());
}

#[test]
fn so_total_is_capped_across_repeated_fields() {
    let base = "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862";
    let m = Magnet::parse(&format!("{base}&so=0-99998&so=0-99998")).unwrap();
    assert!(m.select_only.is_none());
    let spam = "&so=0-99998".repeat(50);
    assert!(Magnet::parse(&format!("{base}{spam}"))
        .unwrap()
        .select_only
        .is_none());
}

#[test]
fn invalid_so_drops_the_selection_instead_of_rejecting_the_magnet() {
    let base = "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862";
    for so in ["abc", "0-100000", "5-2", "1,x,3", "1-", "-3"] {
        let m = Magnet::parse(&format!("{base}&so={so}")).unwrap();
        assert!(m.select_only.is_none(), "so={so}");
    }
    let m = Magnet::parse(&format!("{base}&so=1,2&so=oops&so=4")).unwrap();
    assert!(m.select_only.is_none());
    assert_eq!(m.info_hash().to_hex(), &base[20..]);
}

#[test]
fn select_only_is_sorted_and_deduplicated() {
    let base = "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862";
    let m = Magnet::parse(&format!("{base}&so=5,1-3,2,5&so=0")).unwrap();
    assert_eq!(m.select_only.as_deref(), Some(&[0usize, 1, 2, 3, 5][..]));
}

#[test]
fn urn_prefixes_match_case_insensitively() {
    let hex = "cab507494d02ebb1178b38f2e9d7be299c86b862";
    let lower = Magnet::parse(&format!("magnet:?xt=urn:btih:{hex}")).unwrap();
    let upper = Magnet::parse(&format!("magnet:?xt=urn:BTIH:{}", hex.to_uppercase())).unwrap();
    assert_eq!(upper.info_hash(), lower.info_hash());
    let mixed = Magnet::parse(&format!("magnet:?xt=Urn:BtIh:{hex}")).unwrap();
    assert_eq!(mixed.info_hash(), lower.info_hash());

    let mut multihash = vec![0x12u8, 0x20];
    multihash.extend_from_slice(&[7u8; 32]);
    let v2 = Magnet::parse(&format!("magnet:?xt=URN:BTMH:{}", hex::encode(multihash))).unwrap();
    assert_eq!(v2.info_hash_v2().unwrap().0, [7u8; 32]);
}

#[test]
fn non_ascii_xt_values_do_not_panic_the_prefix_match() {
    assert!(matches!(
        Magnet::parse("magnet:?xt=urn:bt\u{e9}h:abc"),
        Err(MagnetError::MissingInfoHash)
    ));
    assert!(matches!(
        Magnet::parse("magnet:?xt=%E2%82%AC%E2%82%AC%E2%82%AC%E2%82%AC"),
        Err(MagnetError::MissingInfoHash)
    ));
}

#[test]
fn tracker_list_is_deduplicated_and_capped() {
    let base = "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862";
    let many: String = (0..5_000)
        .map(|i| format!("&tr=udp://t{i}.example:80/announce"))
        .collect();
    let m = Magnet::parse(&format!("{base}{many}")).unwrap();
    assert_eq!(m.trackers.len(), MAX_MAGNET_TRACKERS);
    assert_eq!(m.trackers[0], "udp://t0.example:80/announce");

    let dup = Magnet::parse(&format!("{base}&tr=http://a/x&tr=http://a/x&tr=http://b/x")).unwrap();
    assert_eq!(dup.trackers, ["http://a/x", "http://b/x"]);
}

#[test]
fn ws_parameters_are_collected_deduplicated_and_capped() {
    let base = "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862";
    let m = Magnet::parse(&format!(
        "{base}&ws=http%3A%2F%2Fa.example%2Ffile&ws=http%3A%2F%2Fa.example%2Ffile&ws=&ws=https://b.example/"
    ))
    .unwrap();
    assert_eq!(m.web_seeds, ["http://a.example/file", "https://b.example/"]);

    let many: String = (0..500)
        .map(|i| format!("&ws=http://w{i}.example/"))
        .collect();
    let m = Magnet::parse(&format!("{base}{many}")).unwrap();
    assert_eq!(m.web_seeds.len(), MAX_MAGNET_WEB_SEEDS);
}

#[test]
fn comma_joined_tracker_values_count_against_the_cap() {
    let base = "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862";
    let joined = (0..5_000)
        .map(|i| format!("udp://t{i}.example:80/announce"))
        .collect::<Vec<_>>()
        .join(",");
    let m = Magnet::parse(&format!("{base}&tr={joined}")).unwrap();
    assert_eq!(m.trackers.len(), MAX_MAGNET_TRACKERS);
}

#[test]
fn repeated_so_fields_are_merged() {
    let base = "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862";
    let m = Magnet::parse(&format!("{base}&so=0,2&so=&so=5-6")).unwrap();
    assert_eq!(m.select_only.as_deref(), Some(&[0usize, 2, 5, 6][..]));
    assert!(Magnet::parse(&format!("{base}&so="))
        .unwrap()
        .select_only
        .is_none());
}
