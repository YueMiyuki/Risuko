use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use risuko_util::sync::Mutex;
use socket2::SockRef;
use tokio::net::UdpSocket;
use tokio::time::Instant;

use super::{LSD_V4, LSD_V6};

const NETS_RESCAN_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LocalNet {
    addr: IpAddr,
    prefix: u8,
}

#[derive(Default)]
struct Scanned {
    nets: Vec<LocalNet>,
    at: Option<Instant>,
}

#[derive(Default)]
pub(super) struct SourceFilter(Mutex<Scanned>);

impl SourceFilter {
    pub(super) fn set(&self, nets: Vec<LocalNet>) {
        let at = Some(Instant::now());
        *self.0.lock() = Scanned { nets, at };
    }

    pub(super) fn accepts(&self, ip: IpAddr) -> bool {
        is_local_source(ip, &self.0.lock().nets)
    }

    fn claim_rescan(&self, ip: IpAddr) -> bool {
        let mut scanned = self.0.lock();
        let now = Instant::now();
        if is_local_source(ip, &scanned.nets)
            || scanned
                .at
                .is_some_and(|at| now.duration_since(at) < NETS_RESCAN_INTERVAL)
        {
            return false;
        }
        scanned.at = Some(now);
        true
    }

    pub(super) async fn rescan_for(&self, ip: IpAddr) {
        if !self.claim_rescan(ip) {
            return;
        }
        if let Ok(found) = tokio::task::spawn_blocking(LanInterfaces::scan).await {
            self.set(found.nets);
        }
    }
}

#[derive(Default)]
pub(super) struct LanInterfaces {
    pub(super) v4: Vec<Ipv4Addr>,
    pub(super) v6: Vec<u32>,
    pub(super) nets: Vec<LocalNet>,
}

impl LanInterfaces {
    fn scan() -> Self {
        let mut found = Self::default();
        for iface in crate::net::local_interfaces() {
            if iface.ip.is_loopback() {
                continue;
            }
            let prefix = match (iface.ip, iface.netmask) {
                (IpAddr::V4(ip), mask) => {
                    if !found.v4.contains(&ip) {
                        found.v4.push(ip);
                    }
                    match mask {
                        Some(IpAddr::V4(mask)) => u32::from(mask).leading_ones(),
                        _ => 0,
                    }
                }
                (IpAddr::V6(_), mask) => {
                    if iface.index != 0 && !found.v6.contains(&iface.index) {
                        found.v6.push(iface.index);
                    }
                    match mask {
                        Some(IpAddr::V6(mask)) => u128::from(mask).leading_ones(),
                        _ => 0,
                    }
                }
            };
            found.nets.extend(local_net(iface.ip, prefix));
        }
        found
    }

    pub(super) fn refresh(&mut self, v4: Option<&UdpSocket>, v6: Option<&UdpSocket>) {
        let found = Self::scan();
        if let Some(sock) = v4.map(SockRef::from) {
            for ip in found.v4.iter().filter(|ip| !self.v4.contains(ip)) {
                let _ = sock.join_multicast_v4(&LSD_V4, ip);
            }
        }
        if let Some(sock) = v6.map(SockRef::from) {
            for index in found.v6.iter().filter(|index| !self.v6.contains(index)) {
                let _ = sock.join_multicast_v6(&LSD_V6, *index);
            }
        }
        *self = found;
    }
}

fn local_net(addr: IpAddr, prefix: u32) -> Option<LocalNet> {
    (!addr.is_unspecified() && prefix > 0).then_some(LocalNet {
        addr,
        prefix: prefix as u8,
    })
}

fn in_subnet(ip: IpAddr, net: &LocalNet) -> bool {
    use crate::net::{ipv4_mask, ipv6_mask};
    match (ip, net.addr) {
        _ if net.prefix == 0 => false,
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            (u32::from(a) ^ u32::from(b)) & ipv4_mask(net.prefix) == 0
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            (u128::from(a) ^ u128::from(b)) & ipv6_mask(net.prefix) == 0
        }
        _ => false,
    }
}

fn is_local_source(ip: IpAddr, nets: &[LocalNet]) -> bool {
    if ip.is_loopback() {
        return true;
    }
    let mut family_nets = nets
        .iter()
        .filter(|net| net.prefix > 0 && net.addr.is_ipv4() == ip.is_ipv4())
        .peekable();
    if family_nets.peek().is_some() {
        return family_nets.any(|net| in_subnet(ip, net));
    }
    crate::net::is_lan(ip)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net(addr: &str, prefix: u8) -> LocalNet {
        LocalNet {
            addr: addr.parse().unwrap(),
            prefix,
        }
    }

    #[test]
    fn local_source_check_accepts_on_link_hosts_only() {
        let nets = [net("192.168.1.5", 24), net("2001:db8:1::5", 64)];
        for ip in ["192.168.1.20", "127.0.0.1", "2001:db8:1::99", "::1"] {
            assert!(is_local_source(ip.parse().unwrap(), &nets), "rejected {ip}");
        }
        for ip in [
            "169.254.9.9",
            "fe80::1",
            "10.1.2.3",
            "192.168.2.20",
            "fd00::1",
            "8.8.8.8",
            "203.0.113.7",
            "2001:db8:2::1",
            "2606:4700::1111",
        ] {
            assert!(
                !is_local_source(ip.parse().unwrap(), &nets),
                "accepted {ip}"
            );
        }
        assert!(is_local_source(
            "203.0.113.7".parse().unwrap(),
            &[net("203.0.113.9", 24)]
        ));
        assert!(!is_local_source(
            "203.0.114.7".parse().unwrap(),
            &[net("203.0.113.9", 24)]
        ));
        assert!(is_local_source(
            "203.0.113.7".parse().unwrap(),
            &[net("203.0.113.7", 32)]
        ));
        assert!(!is_local_source(
            "203.0.113.8".parse().unwrap(),
            &[net("203.0.113.7", 32)]
        ));
    }

    #[test]
    fn link_local_sources_must_share_a_known_interface_subnet() {
        let metadata = "169.254.169.254".parse().unwrap();
        assert!(!is_local_source(metadata, &[net("192.168.1.5", 24)]));
        assert!(!is_local_source(
            metadata,
            &[net("192.168.1.5", 24), net("fe80::5", 64)]
        ));
        assert!(is_local_source(metadata, &[net("169.254.7.7", 16)]));
        assert!(is_local_source(
            "169.254.1.1".parse().unwrap(),
            &[net("192.168.1.5", 24), net("169.254.7.7", 16)]
        ));
        let spoofed = "fe80::1".parse().unwrap();
        assert!(!is_local_source(spoofed, &[net("2001:db8:1::5", 64)]));
        assert!(!is_local_source(
            spoofed,
            &[net("2001:db8:1::5", 64), net("fe80:0:0:7::5", 64)]
        ));
        assert!(is_local_source(spoofed, &[net("fe80::5", 64)]));
        assert!(is_local_source(
            "::1".parse().unwrap(),
            &[net("fe80::5", 64)]
        ));
        assert!(is_local_source(
            "127.0.0.1".parse().unwrap(),
            &[net("192.168.1.5", 24)]
        ));
    }

    #[test]
    fn private_ranges_are_trusted_only_for_a_family_without_interface_data() {
        for ip in [
            "10.1.2.3",
            "172.16.0.9",
            "192.168.5.5",
            "fd00::1",
            "fe80::2",
            "169.254.9.9",
        ] {
            assert!(is_local_source(ip.parse().unwrap(), &[]), "rejected {ip}");
        }
        for ip in ["8.8.8.8", "2606:4700::1111"] {
            assert!(!is_local_source(ip.parse().unwrap(), &[]), "accepted {ip}");
        }
        let v6_only = [net("2001:db8:1::5", 64)];
        assert!(is_local_source("10.1.2.3".parse().unwrap(), &v6_only));
        assert!(!is_local_source("fd00::1".parse().unwrap(), &v6_only));
        let v4_only = [net("192.168.1.5", 24)];
        assert!(is_local_source("fd00::1".parse().unwrap(), &v4_only));
        assert!(!is_local_source("10.1.2.3".parse().unwrap(), &v4_only));
    }

    #[test]
    fn interfaces_without_a_usable_prefix_never_widen_the_source_filter() {
        let any = net("0.0.0.0", 0);
        assert!(!in_subnet("8.8.8.8".parse().unwrap(), &any));
        assert!(!is_local_source("8.8.8.8".parse().unwrap(), &[any]));
        assert_eq!(local_net("0.0.0.0".parse().unwrap(), 24), None);
        assert_eq!(local_net("::".parse().unwrap(), 64), None);
        assert_eq!(local_net("192.168.1.5".parse().unwrap(), 0), None);
        assert_eq!(
            local_net("192.168.1.5".parse().unwrap(), 24),
            Some(net("192.168.1.5", 24))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_off_link_source_triggers_a_rate_limited_rescan_of_the_local_networks() {
        let filter = SourceFilter::default();
        let new_lan = "10.0.0.7".parse().unwrap();
        filter.set(vec![net("192.168.1.5", 24)]);
        assert!(!filter.claim_rescan(new_lan));
        tokio::time::sleep(NETS_RESCAN_INTERVAL).await;
        assert!(filter.claim_rescan(new_lan));
        filter.set(vec![net("10.0.0.2", 24)]);
        assert!(filter.accepts(new_lan));
        assert!(!filter.claim_rescan(new_lan));
        let public = "8.8.8.8".parse().unwrap();
        tokio::time::sleep(NETS_RESCAN_INTERVAL).await;
        assert!(filter.claim_rescan(public));
        assert!(!filter.claim_rescan(public));
        assert!(!filter.accepts(public));
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_off_link_source_scans_without_waiting() {
        let filter = SourceFilter::default();
        assert!(filter.claim_rescan("8.8.8.8".parse().unwrap()));
    }
}
