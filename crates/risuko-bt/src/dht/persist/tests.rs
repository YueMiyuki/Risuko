use std::io::Write;
use std::net::SocketAddr;
use std::time::Duration;

use crate::core::Id20;
use crate::dht::maintenance::{ROUTING_PERSIST_INTERVAL, ROUTING_REFRESH_INTERVAL};
use crate::dht::persist::{load_routing_state_file, save_routing_state_file, SavedIds};
use crate::dht::{Dht, DhtOptions};

#[test]
fn routing_state_file_round_trips_and_ignores_invalid_entries() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested/dht-routing.state");
    let first = Id20::from_slice(&[1u8; 20]).unwrap();
    let second = Id20::from_slice(&[2u8; 20]).unwrap();
    let contacts = vec![
        (first, "8.8.8.8:6881".parse().unwrap()),
        (second, "[2001:4860:4860::8888]:6881".parse().unwrap()),
    ];
    assert_eq!(
        save_routing_state_file(&path, &contacts, &SavedIds::default()).unwrap(),
        2
    );
    let private = [
        "127.0.0.1:6881",
        "10.1.2.3:6881",
        "192.168.1.9:6881",
        "[::1]:6881",
        "[fd00::1]:6881",
        "[::ffff:8.8.4.4]:6881",
    ];
    let mut extra = String::from("not-a-contact\n0011\t0.0.0.0:1\n");
    for addr in private {
        extra.push_str(&format!("{}\t{addr}\n", Id20([3u8; 20]).to_hex()));
    }
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(extra.as_bytes())
        .unwrap();

    assert_eq!(load_routing_state_file(&path).unwrap().contacts, contacts);
}

#[tokio::test]
async fn configured_routing_state_loads_and_saves_on_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dht-routing.state");
    let first = Id20::from_slice(&[1u8; 20]).unwrap();
    let addr: SocketAddr = "8.8.8.8:6881".parse().unwrap();
    save_routing_state_file(&path, &[(first, addr)], &SavedIds::default()).unwrap();

    let dht = Dht::spawn_with_routing_state(path.clone()).await.unwrap();
    assert_eq!(dht.routing_table_len(), 1);
    let second = Id20::from_slice(&[2u8; 20]).unwrap();
    dht.add_bootstrap_nodes([(second, "[2001:4860:4860::8888]:6881".parse().unwrap())]);
    dht.shutdown().await;
    let restored = load_routing_state_file(&path).unwrap().contacts;
    assert!(restored.contains(&(first, addr)));
    assert!(restored.iter().any(|(id, _)| *id == second));
}

#[tokio::test(start_paused = true)]
async fn routing_state_is_saved_periodically() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dht-routing.state");
    let options = DhtOptions {
        routing_state_path: Some(path.clone()),
        ..Default::default()
    };
    let dht = Dht::spawn_with_options(None, options).await.unwrap();
    dht.add_bootstrap_nodes([(
        Id20::from_slice(&[2u8; 20]).unwrap(),
        "8.8.8.8:6881".parse().unwrap(),
    )]);
    assert!(!path.exists());

    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(ROUTING_PERSIST_INTERVAL + ROUTING_REFRESH_INTERVAL).await;
    for _ in 0..500 {
        if path.exists() {
            break;
        }
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(path.exists());
    assert_eq!(load_routing_state_file(&path).unwrap().contacts.len(), 1);
    drop(dht);
}

#[tokio::test]
async fn empty_routing_table_does_not_overwrite_saved_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dht-routing.state");
    let contact = (
        Id20::from_slice(&[1u8; 20]).unwrap(),
        "8.8.8.8:6881".parse::<SocketAddr>().unwrap(),
    );
    save_routing_state_file(&path, &[contact], &SavedIds::default()).unwrap();
    let before = std::fs::read(&path).unwrap();

    let dht = Dht::spawn_with_routing_state(path.clone()).await.unwrap();
    dht.table(false).lock().buckets[0].nodes.clear();
    dht.table(true).lock().buckets[0].nodes.clear();
    dht.shutdown().await;
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[tokio::test]
async fn corrupt_routing_state_does_not_prevent_startup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dht-routing.state");
    std::fs::write(&path, [0xff, 0xfe, 0x00, 0x9f]).unwrap();
    let dht = Dht::spawn_with_routing_state(path).await.unwrap();
    assert_eq!(dht.routing_table_len(), 0);
    dht.shutdown().await;
}

#[test]
fn routing_state_round_trips_the_node_ids_under_the_v1_header() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dht-routing.state");
    let contact = (
        Id20([1u8; 20]),
        "8.8.8.8:6881".parse::<SocketAddr>().unwrap(),
    );
    let ids = SavedIds {
        v4: Some(Id20([0xa1; 20])),
        v6: Some(Id20([0xb2; 20])),
    };
    save_routing_state_file(&path, &[contact], &ids).unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.lines().next(), Some("risuko-dht-routing-v1"));
    let restored = load_routing_state_file(&path).unwrap();
    assert_eq!(restored.ids, ids);
    assert_eq!(restored.contacts, vec![contact]);
}

#[test]
fn routing_state_without_node_ids_loads_with_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dht-routing.state");
    let contact = (
        Id20([1u8; 20]),
        "8.8.8.8:6881".parse::<SocketAddr>().unwrap(),
    );
    save_routing_state_file(&path, &[contact], &SavedIds::default()).unwrap();
    std::fs::write(
        &path,
        format!(
            "risuko-dht-routing-v1\nnode-id4\tnot-hex\nnode-id6\t00\n{}\t{}\n",
            contact.0.to_hex(),
            contact.1
        ),
    )
    .unwrap();

    let restored = load_routing_state_file(&path).unwrap();
    assert_eq!(restored.ids, SavedIds::default());
    assert_eq!(restored.contacts, vec![contact]);
}
