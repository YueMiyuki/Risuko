use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicU32, Ordering};

// Stays below the ephemeral range, so a test process binding port 0 cannot take the port first
#[doc(hidden)]
pub fn free_test_port() -> u16 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    loop {
        let offset = NEXT.fetch_add(1, Ordering::Relaxed);
        let slot = std::process::id().wrapping_mul(7919).wrapping_add(offset) % 20_000;
        let port = 10_000 + slot as u16;
        if !tcp_port_taken(port) && UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).is_ok() {
            return port;
        }
    }
}

fn tcp_port_taken(port: u16) -> bool {
    let local = (Ipv4Addr::LOCALHOST, port);
    // A child process forked while this listened would inherit the socket and keep the port taken
    if cfg!(unix) {
        TcpStream::connect(local).is_ok()
    } else {
        TcpListener::bind(local).is_err()
    }
}

pub fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] != 0
        && !ip.is_unspecified()
        && !ip.is_loopback()
        && !ip.is_private()
        && !ip.is_link_local()
        && !ip.is_broadcast()
        && !ip.is_multicast()
        && !ip.is_documentation()
        && !(octets[0] == 100 && (64..=127).contains(&octets[1]))
        && !(octets[0] == 192
            && ((octets[1] == 0 && octets[2] == 0)
                || (octets[1] == 31 && octets[2] == 196)
                || (octets[1] == 52 && octets[2] == 193)
                || (octets[1] == 88 && octets[2] == 99)
                || (octets[1] == 175 && octets[2] == 48)))
        && !(octets[0] == 198 && (18..=19).contains(&octets[1]))
        && octets[0] < 240
}
