use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicU32, Ordering};

// Stays below the ephemeral range, so a test process binding port 0 cannot take the port first
#[doc(hidden)]
pub fn free_test_port() -> std::io::Result<u16> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    for _ in 0..TEST_PORT_TRIES {
        let offset = NEXT.fetch_add(1, Ordering::Relaxed);
        let slot = std::process::id().wrapping_mul(7919).wrapping_add(offset) % 20_000;
        let port = 10_000 + slot as u16;
        if tcp_port_taken(port) {
            continue;
        }
        match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)) {
            Ok(_) => return Ok(port),
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {}
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AddrInUse,
        "no free test port",
    ))
}

const TEST_PORT_TRIES: usize = 512;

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

#[cfg(test)]
mod tests {
    #[test]
    fn a_free_test_port_is_below_the_ephemeral_range_and_not_handed_out_twice() {
        let first = super::free_test_port().unwrap();
        let second = super::free_test_port().unwrap();
        assert!((10_000..30_000).contains(&first) && (10_000..30_000).contains(&second));
        assert_ne!(first, second);
    }
}
