use risuko_util::sync::Mutex;

use super::gateway::{parse_macos_route_output, parse_proc_net_route};
use super::packet::*;
use super::*;

#[test]
fn renewal_is_half_the_shorter_lease_within_bounds() {
    let hours = |h: u64| Duration::from_secs(h * 3600);
    let secs = Duration::from_secs;
    assert_eq!(renewal_after(hours(2), hours(2)), hours(1));
    assert_eq!(renewal_after(secs(u64::from(u32::MAX)), hours(2)), hours(1));
    assert_eq!(renewal_after(secs(60), hours(2)), secs(30));
    assert_eq!(renewal_after(secs(10), hours(2)), MIN_RENEWAL);
    assert_eq!(renewal_after(hours(2), secs(600)), secs(300));
    assert_eq!(renewal_after(hours(48), hours(48)), MAX_RENEWAL);
}

#[derive(Clone, Copy)]
enum Mode {
    Pcp { port_shift: u16 },
    NatPmpOnly,
    Silent,
}

struct FakeGateway {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<Vec<u8>>>>,
}

async fn fake_gateway(mode: Mode) -> FakeGateway {
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = sock.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    tokio::spawn(async move {
        let mut buf = [0u8; 1100];
        loop {
            let Ok((n, from)) = sock.recv_from(&mut buf).await else {
                return;
            };
            let req = buf[..n].to_vec();
            seen.lock().push(req.clone());
            if let Some(resp) = respond(mode, &req) {
                let _ = sock.send_to(&resp, from).await;
            }
        }
    });
    FakeGateway { addr, requests }
}

fn respond(mode: Mode, req: &[u8]) -> Option<Vec<u8>> {
    match mode {
        Mode::Silent => None,
        Mode::Pcp { port_shift } => {
            let mut resp = vec![0u8; PCP_MAP_LEN];
            resp[0] = PCP_VERSION;
            resp[1] = RESPONSE_BIT | req[1];
            let requested = u32::from_be_bytes(req[4..8].try_into().unwrap());
            resp[4..8].copy_from_slice(&requested.min(120).to_be_bytes());
            resp[24..42].copy_from_slice(&req[24..42]);
            let internal = u16::from_be_bytes([req[40], req[41]]);
            resp[42..44].copy_from_slice(&(internal + port_shift).to_be_bytes());
            resp[44..60].copy_from_slice(&Ipv4Addr::new(10, 0, 0, 1).to_ipv6_mapped().octets());
            Some(resp)
        }
        Mode::NatPmpOnly => {
            if req[0] != NATPMP_VERSION {
                return Some(vec![0, RESPONSE_BIT | req[1], 0, 1, 0, 0, 0, 9]);
            }
            if req[1] == NATPMP_OPCODE_EXTERNAL {
                return Some(vec![0, RESPONSE_BIT, 0, 0, 0, 0, 0, 9, 10, 0, 0, 1]);
            }
            let mut resp = vec![0, RESPONSE_BIT | req[1], 0, 0, 0, 0, 0, 9];
            resp.extend_from_slice(&req[4..6]);
            resp.extend_from_slice(&req[4..6]);
            let requested = u32::from_be_bytes(req[8..12].try_into().unwrap());
            resp.extend_from_slice(&requested.min(120).to_be_bytes());
            Some(resp)
        }
    }
}

fn ports() -> Vec<(u16, MapProto)> {
    vec![(41_000, MapProto::Tcp), (41_000, MapProto::Udp)]
}

fn mapper_for(ports: Vec<(u16, MapProto)>) -> Mapper {
    Mapper::new(ports, Duration::from_secs(300), Arc::new(|| None))
}

fn mapper() -> Mapper {
    mapper_for(ports())
}

#[test]
fn pcp_map_request_layout() {
    let nonce = [7u8; 12];
    let req = pcp_map_request(
        &nonce,
        MapProto::Udp,
        6881,
        Ipv4Addr::new(192, 168, 1, 9),
        300,
    );
    assert_eq!(req.len(), 60);
    assert_eq!(&req[..4], &[2, 1, 0, 0]);
    assert_eq!(&req[4..8], &300u32.to_be_bytes());
    assert_eq!(
        &req[8..24],
        &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 192, 168, 1, 9]
    );
    assert_eq!(&req[24..36], &nonce);
    assert_eq!(&req[36..40], &[17, 0, 0, 0]);
    assert_eq!(&req[40..44], &[0x1a, 0xe1, 0x1a, 0xe1]);
    assert_eq!(
        &req[44..60],
        &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 0, 0, 0, 0]
    );
    let delete = pcp_map_request(&nonce, MapProto::Tcp, 6881, Ipv4Addr::LOCALHOST, 0);
    assert_eq!(&delete[4..8], &[0, 0, 0, 0]);
    assert_eq!(delete[36], 6);
    assert_eq!(&delete[42..44], &[0, 0]);
}

#[test]
fn natpmp_map_request_layout() {
    assert_eq!(
        natpmp_map_request(MapProto::Tcp, 6881, 6881, 7200),
        [0, 2, 0, 0, 0x1a, 0xe1, 0x1a, 0xe1, 0, 0, 0x1c, 0x20]
    );
    assert_eq!(
        natpmp_map_request(MapProto::Udp, 6881, 0, 0),
        [0, 1, 0, 0, 0x1a, 0xe1, 0, 0, 0, 0, 0, 0]
    );
}

#[test]
fn pcp_responses_must_echo_the_request() {
    let nonce = [3u8; 12];
    let req = pcp_map_request(&nonce, MapProto::Tcp, 6881, Ipv4Addr::LOCALHOST, 300);
    let ok = respond(Mode::Pcp { port_shift: 0 }, &req).unwrap();
    assert_eq!(
        parse_pcp_map_response(&ok, &nonce, MapProto::Tcp, 6881),
        Some(Reply::Granted(Granted {
            external_port: 6881,
            lifetime: 120,
            external_ip: Some(Ipv4Addr::new(10, 0, 0, 1)),
        }))
    );
    assert_eq!(
        parse_pcp_map_response(&ok, &[4u8; 12], MapProto::Tcp, 6881),
        None
    );
    assert_eq!(
        parse_pcp_map_response(&ok, &nonce, MapProto::Udp, 6881),
        None
    );
    assert_eq!(
        parse_pcp_map_response(&ok, &nonce, MapProto::Tcp, 6882),
        None
    );
    assert_eq!(
        parse_pcp_map_response(&ok[..40], &nonce, MapProto::Tcp, 6881),
        None
    );
    let mut refused = ok.clone();
    refused[3] = 2;
    assert_eq!(
        parse_pcp_map_response(&refused, &nonce, MapProto::Tcp, 6881),
        Some(Reply::Refused(2))
    );
    assert_eq!(
        parse_pcp_map_response(&[0, 0x81, 0, 1, 0, 0, 0, 0], &nonce, MapProto::Tcp, 6881),
        Some(Reply::Downgrade)
    );
}

#[test]
fn natpmp_responses_must_match_the_opcode_and_port() {
    let req = natpmp_map_request(MapProto::Udp, 6881, 6881, 300);
    let ok = respond(Mode::NatPmpOnly, &req).unwrap();
    assert_eq!(
        parse_natpmp_map_response(&ok, MapProto::Udp, 6881),
        Some(Reply::Granted(Granted {
            external_port: 6881,
            lifetime: 120,
            external_ip: None,
        }))
    );
    assert_eq!(parse_natpmp_map_response(&ok, MapProto::Tcp, 6881), None);
    assert_eq!(parse_natpmp_map_response(&ok, MapProto::Udp, 6882), None);
    assert_eq!(
        parse_natpmp_map_response(&[0, 0x81, 0, 2, 0, 0, 0, 0], MapProto::Udp, 6881),
        Some(Reply::Refused(2))
    );
    assert_eq!(
        parse_natpmp_external_response(&[0, 0x80, 0, 0, 0, 0, 0, 1, 203, 0, 113, 7]),
        Some(Some(Ipv4Addr::new(203, 0, 113, 7)))
    );
    assert_eq!(
        parse_natpmp_external_response(&[0, 0x80, 0, 3, 0, 0, 0, 1]),
        Some(None)
    );
}

#[tokio::test]
async fn pcp_gateway_maps_and_renews_at_half_the_granted_lifetime() {
    let gw = fake_gateway(Mode::Pcp { port_shift: 0 }).await;
    let mut mapper = mapper();
    let renewal = mapper.pass(gw.addr).await.unwrap();
    assert_eq!(renewal, Some(Duration::from_secs(60)));
    assert_eq!(mapper.dialect, Some(Dialect::Pcp));
    assert_eq!(mapper.mapped, 2);
    let first: Vec<Vec<u8>> = gw.requests.lock().clone();
    mapper.pass(gw.addr).await.unwrap();
    let second: Vec<Vec<u8>> = gw.requests.lock()[2..].to_vec();
    assert_eq!(first.len(), 2);
    assert_eq!(first[0][24..36], second[0][24..36]);
    assert_eq!(first[1][24..36], second[1][24..36]);
    assert_ne!(first[0][24..36], first[1][24..36]);
}

#[tokio::test]
async fn natpmp_only_gateway_is_used_after_a_version_downgrade() {
    let gw = fake_gateway(Mode::NatPmpOnly).await;
    let mut mapper = mapper();
    let renewal = mapper.pass(gw.addr).await.unwrap();
    assert_eq!(renewal, Some(Duration::from_secs(60)));
    assert_eq!(mapper.dialect, Some(Dialect::NatPmp));
    assert_eq!(mapper.mapped, 2);
    let requests = gw.requests.lock().clone();
    assert_eq!(requests[0][0], PCP_VERSION);
    assert!(requests[1..].iter().all(|r| r[0] == NATPMP_VERSION));
    assert_eq!(requests.last().unwrap(), &vec![0, 0]);
}

#[tokio::test]
async fn a_different_external_port_is_released() {
    let gw = fake_gateway(Mode::Pcp { port_shift: 1 }).await;
    let mut mapper = mapper_for(vec![(41_000, MapProto::Tcp)]);
    assert_eq!(mapper.pass(gw.addr).await.unwrap(), None);
    assert!(mapper.held.is_empty());
    let requests = gw.requests.lock().clone();
    assert_eq!(requests.len(), 2);
    assert_eq!(&requests[1][4..8], &[0, 0, 0, 0]);
    assert_eq!(requests[0][24..36], requests[1][24..36]);
}

#[tokio::test(start_paused = true)]
async fn a_silent_gateway_fails_the_pass() {
    let gw = fake_gateway(Mode::Silent).await;
    let mut mapper = mapper();
    let err = mapper.pass(gw.addr).await.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    assert_eq!(mapper.dialect, None);
    for _ in 0..100 {
        if gw.requests.lock().len() == 2 * ATTEMPTS as usize {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
        tokio::task::yield_now().await;
    }
    assert_eq!(gw.requests.lock().len(), 2 * ATTEMPTS as usize);
}

#[tokio::test]
async fn dropping_the_handle_deletes_the_mappings() {
    let gw = fake_gateway(Mode::Pcp { port_shift: 0 }).await;
    let addr = gw.addr;
    let handle = spawn_with(
        ports(),
        Duration::from_secs(300),
        Arc::new(move || Some(addr)),
        None,
    );
    for _ in 0..100 {
        if handle.mapping_count() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(handle.mapping_count(), 2);
    assert_eq!(handle.attempts(), 1);
    drop(handle);
    for _ in 0..100 {
        if gw.requests.lock().len() == 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let requests = gw.requests.lock().clone();
    assert_eq!(requests.len(), 4);
    assert!(requests[2..].iter().all(|r| r[4..8] == [0, 0, 0, 0]));
    assert_eq!(requests[0][24..36], requests[2][24..36]);
    assert_eq!(requests[1][24..36], requests[3][24..36]);
}

#[tokio::test]
async fn closing_the_handle_returns_after_the_mappings_are_deleted() {
    let gw = fake_gateway(Mode::Pcp { port_shift: 0 }).await;
    let addr = gw.addr;
    let handle = spawn_with(
        ports(),
        Duration::from_secs(300),
        Arc::new(move || Some(addr)),
        None,
    );
    wait_for(|| handle.mapping_count() == 2).await;
    handle.close().await;
    assert_eq!(gw.requests.lock().len(), 4);
}

async fn wait_for(mut done: impl FnMut() -> bool) {
    for _ in 0..250 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_gateway_that_stops_answering_counts_nothing_but_is_still_released() {
    let gw = fake_gateway(Mode::Silent).await;
    let mut mapper = mapper();
    mapper.gateway = Some(gw.addr);
    mapper.dialect = Some(Dialect::Pcp);
    mapper.held = ports()
        .into_iter()
        .map(|(port, proto)| Held {
            port,
            proto,
            nonce: [0; 12],
            dialect: Dialect::Pcp,
        })
        .collect();
    mapper.mapped = 2;
    assert!(mapper.pass(gw.addr).await.is_err());
    assert_eq!(mapper.mapped, 0);
    assert_eq!(mapper.held.len(), 2);
}

#[tokio::test]
async fn a_new_gateway_gets_the_mappings_after_the_old_one_releases_them() {
    let old = fake_gateway(Mode::Pcp { port_shift: 0 }).await;
    let new = fake_gateway(Mode::Pcp { port_shift: 0 }).await;
    let mut mapper = mapper();
    mapper.pass(old.addr).await.unwrap();
    mapper.pass(new.addr).await.unwrap();
    let released = old.requests.lock().clone();
    assert_eq!(released.len(), 4);
    assert!(released[2..].iter().all(|r| r[4..8] == [0, 0, 0, 0]));
    assert_eq!(new.requests.lock().len(), 2);
    assert_eq!(mapper.mapped, 2);
}

#[tokio::test]
async fn a_replacement_forwarder_maps_only_after_the_old_one_released() {
    let gw = fake_gateway(Mode::Pcp { port_shift: 0 }).await;
    let addr = gw.addr;
    let lookup: GatewayLookup = Arc::new(move || Some(addr));
    let first = spawn_with(ports(), Duration::from_secs(300), lookup.clone(), None);
    wait_for(|| first.mapping_count() == 2).await;
    let second = spawn_with(ports(), Duration::from_secs(300), lookup, first.retire());
    wait_for(|| second.mapping_count() == 2).await;
    assert_eq!(second.mapping_count(), 2);
    let lifetimes: Vec<u32> = gw
        .requests
        .lock()
        .iter()
        .map(|r| u32::from_be_bytes(r[4..8].try_into().unwrap()))
        .collect();
    assert_eq!(lifetimes, [300, 300, 0, 0, 300, 300]);
}

#[test]
fn parses_linux_and_macos_default_gateways() {
    let proc_table =
        "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
                      eth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
                      eth0\t0001A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0\n";
    let expected_le = Ipv4Addr::from(0x0101_A8C0u32.to_ne_bytes());
    assert_eq!(parse_proc_net_route(proc_table), Some(expected_le));
    assert_eq!(parse_proc_net_route("Iface\tDestination\n"), None);

    let mac_route = "   route to: default\n\
                     destination: default\n\
                            mask: default\n\
                         gateway: 192.168.1.1\n\
                       interface: en0\n";
    assert_eq!(
        parse_macos_route_output(mac_route),
        Some(Ipv4Addr::new(192, 168, 1, 1))
    );
    assert_eq!(parse_macos_route_output("gateway: 127.0.0.1\n"), None);
}

#[test]
fn proc_net_route_skips_vpn_half_routes_and_malformed_lines() {
    let proc_table =
        "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
         \n\
         malformed short line\n\
         tun0\t00000000\t0100000A\t0003\t0\t0\t50\t00000080\t0\t0\t0\n\
         eth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n";
    let expected = Ipv4Addr::from(0x0101_A8C0u32.to_ne_bytes());
    assert_eq!(parse_proc_net_route(proc_table), Some(expected));
}
