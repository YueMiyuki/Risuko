use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;

use crate::bencode::decode_all;
use crate::core::Id20;
use crate::dht::krpc::{build_get_peers, Want};
use crate::dht::node_id::{node_id_valid, IdPlan};
use crate::dht::persist::{load_routing_state_file, save_routing_state_file, SavedIds};
use crate::dht::shared::SHARED;
use crate::dht::table::RoutingTable;
use crate::dht::test_support::ip;
use crate::dht::{node_id, Dht, DhtOptions, K};
use crate::external_ip::{ExternalAddresses, ExternalIp, Route, Source};
use crate::test_util::eventually;

#[test]
fn get_peers_wants_v6_only_when_usable() {
    let id = Id20::from_slice(&[7u8; 20]).unwrap();
    let want_of = |v6: bool| {
        let want = if v6 { Want::Both } else { Want::V4 };
        let pkt = build_get_peers(b"ab", &id, &id, want, false);
        let msg = decode_all(&pkt).unwrap();
        let list = msg
            .get(b"a")
            .unwrap()
            .get(b"want")
            .unwrap()
            .as_list()
            .unwrap();
        list.iter()
            .filter_map(|v| v.as_bytes().map(<[u8]>::to_vec))
            .collect::<Vec<_>>()
    };
    assert_eq!(want_of(true), vec![b"n4".to_vec(), b"n6".to_vec()]);
    assert_eq!(want_of(false), vec![b"n4".to_vec()]);
}

static SHARED_TEST_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();

async fn reset_shared_state() {
    let previous = {
        let mut state = SHARED.lock().await;
        state.proxy_requested = None;
        state.options = DhtOptions::default();
        state.dht.take()
    };
    if let Some(previous) = previous {
        previous.shutdown().await;
    }
}

async fn shared_dht() -> Option<Arc<Dht>> {
    if let Some(dht) = Dht::current_shared().await {
        return Some(dht);
    }
    if SHARED.lock().await.proxy_requested == Some(true) {
        return None;
    }
    Dht::shared_with_proxy(None, DhtOptions::default()).await
}

async fn replace_shared_with_proxy(proxy: Option<risuko_http::ProxyConnector>) -> Option<Arc<Dht>> {
    let swap = Dht::prepare_shared_with_proxy(proxy, DhtOptions::default())
        .await
        .ok()?;
    let next = swap.next();
    swap.commit().await;
    next
}

async fn within_shared_test(test: impl std::future::Future<Output = ()>) {
    tokio::time::timeout(Duration::from_secs(10), test)
        .await
        .expect("shared DHT test timed out");
}

#[tokio::test]
async fn proxied_dht_failure_blocks_implicit_direct_creation() {
    let lock = SHARED_TEST_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = lock.lock().await;
    reset_shared_state().await;

    let proxy = risuko_http::ProxyConnector::from_proxy(
        risuko_http::Proxy::all("http://127.0.0.1:8080").unwrap(),
    );
    assert!(replace_shared_with_proxy(Some(proxy)).await.is_none());
    assert!(Dht::current_shared().await.is_none());
    assert!(shared_dht().await.is_none());

    reset_shared_state().await;
}

#[tokio::test]
async fn dht_route_swap_surfaces_unavailable_http_udp_route() {
    let lock = SHARED_TEST_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = lock.lock().await;
    reset_shared_state().await;

    let previous = replace_shared_with_proxy(None)
        .await
        .expect("direct DHT should bind");
    let proxy = risuko_http::ProxyConnector::from_proxy(
        risuko_http::Proxy::all("http://127.0.0.1:8080").unwrap(),
    );

    let error = match Dht::prepare_shared_with_proxy(Some(proxy), DhtOptions::default()).await {
        Ok(_) => panic!("HTTP UDP limitation must fail a checked route swap"),
        Err(error) => error,
    };
    assert!(error.to_ascii_lowercase().contains("socks5 required"));
    let restored = Dht::current_shared()
        .await
        .expect("failed route preparation must preserve the old DHT");
    assert!(Arc::ptr_eq(&restored, &previous));
    assert!(shared_dht().await.is_some());
    drop(previous);

    reset_shared_state().await;
}

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("0.0.0.0:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[tokio::test]
async fn configured_port_is_bound_on_both_address_families() {
    let port = free_udp_port();
    let options = DhtOptions {
        port: Some(port),
        ..Default::default()
    };
    let dht = Dht::spawn_with_options(None, options).await.unwrap();
    assert_eq!(dht.local_port_for(false), Some(port));
    if dht.local_port_for(true).is_some() {
        assert_eq!(dht.local_port_for(true), Some(port));
    }
    dht.shutdown().await;
}

#[tokio::test]
async fn busy_configured_port_falls_back_to_an_ephemeral_one() {
    let holder = UdpSocket::bind("0.0.0.0:0").await.unwrap();
    let port = holder.local_addr().unwrap().port();
    let options = DhtOptions {
        port: Some(port),
        ..Default::default()
    };
    let dht = Dht::spawn_with_options(None, options).await.unwrap();
    let bound = dht.local_port_for(false).unwrap();
    assert_ne!(bound, port);
    assert_ne!(bound, 0);
    dht.shutdown().await;
}

#[tokio::test]
async fn shared_dht_restores_routing_state_after_a_restart() {
    let lock = SHARED_TEST_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = lock.lock().await;
    reset_shared_state().await;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dht-routing.state");
    let options = DhtOptions {
        routing_state_path: Some(path.clone()),
        ..Default::default()
    };
    let contact = (
        Id20::from_slice(&[2u8; 20]).unwrap(),
        "8.8.8.8:6881".parse::<SocketAddr>().unwrap(),
    );

    let dht = Dht::shared_with_proxy(None, options.clone()).await.unwrap();
    dht.add_bootstrap_nodes([contact]);
    dht.persist_routing_state().await;
    assert!(path.exists());
    reset_shared_state().await;

    let restarted = Dht::shared_with_proxy(None, options).await.unwrap();
    assert!(restarted.routing_snapshot().contains(&contact));
    reset_shared_state().await;
}

#[tokio::test]
async fn installing_the_shared_dht_with_other_options_rebuilds_it() {
    let lock = SHARED_TEST_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = lock.lock().await;
    reset_shared_state().await;

    let first = Dht::shared_with_proxy(None, DhtOptions::default())
        .await
        .unwrap();
    let again = Dht::shared_with_proxy(None, DhtOptions::default())
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&first, &again));
    let port = free_udp_port();
    let configured = DhtOptions {
        port: Some(port),
        ..Default::default()
    };
    let rebuilt = Dht::shared_with_proxy(None, configured).await.unwrap();
    assert!(!Arc::ptr_eq(&first, &rebuilt));
    assert_eq!(rebuilt.local_port_for(false), Some(port));
    reset_shared_state().await;
}

#[tokio::test]
async fn route_swap_keeps_the_configured_routing_state_path() {
    let lock = SHARED_TEST_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = lock.lock().await;
    reset_shared_state().await;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dht-routing.state");
    let options = DhtOptions {
        routing_state_path: Some(path.clone()),
        ..Default::default()
    };
    Dht::shared_with_proxy(None, options.clone()).await.unwrap();
    let rebuilt = DhtOptions {
        port: Some(free_udp_port()),
        ..options
    };
    let swap = Dht::prepare_shared_with_proxy(None, rebuilt.clone())
        .await
        .unwrap();
    let next = swap.next().unwrap();
    assert_eq!(next.routing_state_path.as_ref(), Some(&path));
    assert_eq!(next.local_port_for(false), rebuilt.port);
    swap.commit().await;
    reset_shared_state().await;
}

#[tokio::test]
async fn a_route_swap_prepared_before_the_session_installs_the_configured_options() {
    let lock = SHARED_TEST_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = lock.lock().await;
    reset_shared_state().await;
    within_shared_test(async {
        let dir = tempfile::tempdir().unwrap();
        let options = DhtOptions {
            port: Some(free_udp_port()),
            routing_state_path: Some(dir.path().join("dht-routing.state")),
        };
        let swap = Dht::prepare_shared_with_proxy(None, options.clone())
            .await
            .unwrap();
        swap.commit().await;

        let reused = Dht::shared_with_proxy(None, options.clone()).await.unwrap();
        assert_eq!(reused.local_port_for(false), options.port);
        assert_eq!(reused.routing_state_path, options.routing_state_path);
        assert_eq!(SHARED.lock().await.options, options);
    })
    .await;
    reset_shared_state().await;
}

#[tokio::test]
async fn a_rolled_back_route_swap_restores_the_previous_options() {
    let lock = SHARED_TEST_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = lock.lock().await;
    reset_shared_state().await;
    within_shared_test(async {
        let original = DhtOptions {
            port: Some(free_udp_port()),
            ..Default::default()
        };
        let previous = Dht::shared_with_proxy(None, original.clone())
            .await
            .unwrap();
        let swap = Dht::prepare_shared_with_proxy(
            None,
            DhtOptions {
                port: Some(free_udp_port()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let restored = swap.rollback().await.unwrap();
        assert!(Arc::ptr_eq(&restored, &previous));
        assert_eq!(SHARED.lock().await.options, original);
    })
    .await;
    reset_shared_state().await;
}

#[tokio::test]
async fn a_direct_to_direct_route_swap_keeps_the_running_dht_and_its_port() {
    let lock = SHARED_TEST_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = lock.lock().await;
    reset_shared_state().await;
    within_shared_test(async {
        let options = DhtOptions {
            port: Some(free_udp_port()),
            ..Default::default()
        };
        let previous = Dht::shared_with_proxy(None, options.clone()).await.unwrap();
        let swap = Dht::prepare_shared_with_proxy(None, options.clone())
            .await
            .unwrap();
        let next = swap.next().unwrap();
        assert!(Arc::ptr_eq(&next, &previous));
        assert_eq!(next.local_port_for(false), options.port);
        swap.commit().await;
        assert!(!previous.shutdown.load(Ordering::Acquire));

        let swap = Dht::prepare_shared_with_proxy(None, options).await.unwrap();
        let restored = swap.rollback().await.unwrap();
        assert!(Arc::ptr_eq(&restored, &previous));
        assert!(!previous.shutdown.load(Ordering::Acquire));
        assert!(Arc::ptr_eq(
            &Dht::current_shared().await.unwrap(),
            &previous
        ));
    })
    .await;
    reset_shared_state().await;
}

#[test]
fn following_an_elected_address_regenerates_the_table_id_once_per_change() {
    let start = Instant::now();
    let interval = node_id::MIN_REGENERATION_INTERVAL;
    let mut table = RoutingTable::new(Id20([0x10; 20]));
    let first = ip("93.184.216.34");

    let plan = table.follow_external_address(Some(first), false, interval, start);
    assert!(matches!(plan, IdPlan::Replace(id) if id == table.our_id));
    assert!(node_id_valid(&table.our_id, first));
    assert_eq!(table.id_changed, Some(start));

    let derived = table.our_id;
    assert_eq!(
        table.follow_external_address(Some(first), false, interval, start),
        IdPlan::Keep
    );
    assert_eq!(table.our_id, derived);

    let second = ip("151.101.1.69");
    let soon = start + Duration::from_secs(30);
    assert!(matches!(
        table.follow_external_address(Some(second), false, interval, soon),
        IdPlan::Wait(_)
    ));
    assert_eq!(table.our_id, derived);

    let later = start + interval;
    assert!(matches!(
        table.follow_external_address(Some(second), false, interval, later),
        IdPlan::Replace(_)
    ));
    assert!(node_id_valid(&table.our_id, second));
    assert_eq!(
        table.follow_external_address(Some(second), false, interval, later),
        IdPlan::Keep
    );
}

async fn direct_dht(path: &Path, external: &ExternalIp) -> Arc<Dht> {
    direct_dht_with_interval(path, external, node_id::MIN_REGENERATION_INTERVAL).await
}

async fn direct_dht_with_interval(
    path: &Path,
    external: &ExternalIp,
    interval: Duration,
) -> Arc<Dht> {
    let options = DhtOptions {
        routing_state_path: Some(path.to_path_buf()),
        ..Default::default()
    };
    tokio::time::timeout(
        Duration::from_secs(5),
        Dht::spawn_with_external(None, options, external.clone(), interval),
    )
    .await
    .expect("spawn timed out")
    .expect("bind DHT sockets")
}

fn vote_upnp(external: &ExternalIp, address: &str, route: Route) {
    let address = ip(address);
    external.vote(address, Source::Gateway, address, route);
}

#[tokio::test]
async fn a_direct_dht_regenerates_its_node_id_and_keeps_its_nodes_on_election() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dht-routing.state");
    let external = ExternalIp::new();
    let dht = direct_dht(&path, &external).await;
    // K nodes keep the lookup that follows regeneration off the public routers
    let nodes: Vec<(Id20, SocketAddr)> = (1..=K as u8)
        .map(|index| {
            (
                Id20([index; 20]),
                SocketAddr::from(([8, 8, 8, index], 6881)),
            )
        })
        .collect();
    dht.add_bootstrap_nodes(nodes.clone());
    let before = dht.node_id(false);
    let before6 = dht.node_id(true);
    assert_eq!(dht.node_id_compliant(), None);

    vote_upnp(&external, "93.184.216.34", Route::Direct);
    eventually("a compliant node id", || {
        dht.node_id_compliant() == Some(true)
    })
    .await;

    assert_ne!(dht.node_id(false), before);
    assert_eq!(dht.node_id(true), before6);
    let snapshot = dht.routing_snapshot();
    for node in &nodes {
        assert!(snapshot.contains(node));
    }
    dht.shutdown().await;
}

#[tokio::test]
async fn the_node_id_is_persisted_and_validated_against_the_elected_address_on_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dht-routing.state");
    let external = ExternalIp::new();
    vote_upnp(&external, "93.184.216.34", Route::Direct);
    let dht = direct_dht(&path, &external).await;
    let derived = dht.node_id(false);
    assert_eq!(dht.node_id_compliant(), Some(true));
    dht.add_bootstrap_nodes([(Id20([5u8; 20]), "8.8.8.8:6881".parse().unwrap())]);
    dht.shutdown().await;
    assert_eq!(
        load_routing_state_file(&path).unwrap().ids.v4,
        Some(derived)
    );

    let same_path = dir.path().join("same.state");
    std::fs::copy(&path, &same_path).unwrap();
    let same = direct_dht(&same_path, &external).await;
    assert_eq!(same.node_id(false), derived);
    same.shutdown().await;

    let unelected_path = dir.path().join("unelected.state");
    std::fs::copy(&path, &unelected_path).unwrap();
    let unelected = direct_dht(&unelected_path, &ExternalIp::new()).await;
    assert_eq!(unelected.node_id(false), derived);
    assert_eq!(unelected.node_id_compliant(), None);
    unelected.shutdown().await;

    let moved_path = dir.path().join("moved.state");
    std::fs::copy(&path, &moved_path).unwrap();
    let moved_external = ExternalIp::new();
    vote_upnp(&moved_external, "151.101.1.69", Route::Direct);
    let moved = direct_dht(&moved_path, &moved_external).await;
    assert_ne!(moved.node_id(false), derived);
    assert_eq!(moved.node_id_compliant(), Some(true));
    moved.shutdown().await;
}

#[tokio::test]
async fn a_changed_election_regenerates_after_the_interval_without_a_second_event() {
    let interval = Duration::from_secs(1);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dht-routing.state");
    let external = ExternalIp::new();
    let dht = direct_dht_with_interval(&path, &external, interval).await;

    vote_upnp(&external, "93.184.216.34", Route::Direct);
    eventually("a compliant node id", || {
        dht.node_id_compliant() == Some(true)
    })
    .await;
    let derived = dht.node_id(false);
    let first_change = dht
        .table(false)
        .lock()
        .id_changed
        .expect("first regeneration");

    vote_upnp(&external, "151.101.1.69", Route::Direct);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(dht.node_id(false), derived);

    eventually("a compliant node id", || {
        dht.node_id_compliant() == Some(true)
    })
    .await;
    assert_ne!(dht.node_id(false), derived);
    let second_change = dht
        .table(false)
        .lock()
        .id_changed
        .expect("second regeneration");
    assert!(second_change.duration_since(first_change) >= interval);
    dht.shutdown().await;
}

#[tokio::test]
async fn following_the_election_reports_which_families_were_regenerated() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dht-routing.state");
    let dht = direct_dht(&path, &ExternalIp::new()).await;
    let v4 = Ipv4Addr::new(93, 184, 216, 34);
    let v6 = "2001:db8::1".parse::<Ipv6Addr>().unwrap();
    let before = (dht.node_id(false), dht.node_id(true));

    let only_v6 = dht.follow_external(
        ExternalAddresses {
            v4: None,
            v6: Some(v6),
        },
        Instant::now(),
    );
    assert!(only_v6.regenerated_v6 && !only_v6.regenerated_v4);
    assert_eq!(dht.node_id(false), before.0);
    assert_ne!(dht.node_id(true), before.1);
    assert!(node_id_valid(&dht.node_id(true), IpAddr::V6(v6)));

    let only_v4 = dht.follow_external(
        ExternalAddresses {
            v4: Some(v4),
            v6: Some(v6),
        },
        Instant::now(),
    );
    assert!(only_v4.regenerated_v4 && !only_v4.regenerated_v6);
    assert!(node_id_valid(&dht.node_id(false), IpAddr::V4(v4)));
    dht.shutdown().await;
}

async fn fake_socks5_association() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let relay_port = relay.local_addr().unwrap().port();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _relay = relay;
        let (mut control, _) = listener.accept().await.unwrap();
        crate::test_util::socks5_grant_udp_associate(&mut control, relay_port).await;
        let mut one = [0u8; 1];
        let _ = control.read(&mut one).await;
    });
    (proxy_addr, handle)
}

#[tokio::test]
async fn a_proxied_dht_keeps_its_random_id_after_a_upnp_only_election() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dht-routing.state");
    let elected = ip("93.184.216.34");
    let derived = node_id::generate_node_id(elected);
    let contact = (
        Id20([1u8; 20]),
        "8.8.8.8:6881".parse::<SocketAddr>().unwrap(),
    );
    let saved = SavedIds {
        v4: Some(derived),
        v6: None,
    };
    save_routing_state_file(&path, &[contact], &saved).unwrap();
    let external = ExternalIp::new();
    vote_upnp(&external, "93.184.216.34", Route::Proxied);
    assert_eq!(
        external.external_v4(),
        Some(Ipv4Addr::new(93, 184, 216, 34))
    );

    let (proxy_addr, server) = fake_socks5_association().await;
    let connector = risuko_http::ProxyConnector::from_proxy(
        risuko_http::Proxy::all(format!("socks5h://{proxy_addr}")).unwrap(),
    );
    let options = DhtOptions {
        routing_state_path: Some(path.clone()),
        ..Default::default()
    };
    let dht = tokio::time::timeout(
        Duration::from_secs(5),
        Dht::spawn_with_external(
            Some(connector),
            options,
            external.clone(),
            node_id::MIN_REGENERATION_INTERVAL,
        ),
    )
    .await
    .expect("spawn timed out")
    .expect("proxied DHT");

    let random = dht.node_id(false);
    assert_ne!(random, derived);
    assert!(!node_id_valid(&random, elected));
    assert_eq!(dht.node_id(true), random);
    assert_eq!(dht.node_id_compliant(), None);

    vote_upnp(&external, "151.101.1.69", Route::Proxied);
    let outcome = dht.follow_external(external.addresses(), Instant::now());
    assert!(!outcome.regenerated_v4 && !outcome.regenerated_v6);
    assert!(outcome.retry_after.is_none());
    assert_eq!(dht.node_id(false), random);
    assert_eq!(dht.node_id(true), random);

    dht.persist_routing_state().await;
    assert_eq!(load_routing_state_file(&path).unwrap().ids, saved);

    dht.shutdown().await;
    server.abort();
}
