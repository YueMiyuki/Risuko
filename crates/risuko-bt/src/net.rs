use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use tokio::net::UdpSocket;

pub(crate) fn canonical_addr(addr: SocketAddr) -> SocketAddr {
    SocketAddr::new(addr.ip().to_canonical(), addr.port())
}

pub(crate) fn ip_from_bytes(bytes: &[u8]) -> Option<IpAddr> {
    match bytes.len() {
        4 => <[u8; 4]>::try_from(bytes).ok().map(IpAddr::from),
        16 => <[u8; 16]>::try_from(bytes).ok().map(IpAddr::from),
        _ => None,
    }
}

pub(crate) fn host_prefix(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(ip) => IpAddr::V4(ip),
        IpAddr::V6(ip) => {
            let mut octets = ip.octets();
            octets[8..].fill(0);
            IpAddr::V6(Ipv6Addr::from(octets))
        }
    }
}

pub(crate) fn is_lan(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unicast_link_local() || ip.is_unique_local(),
    }
}

pub(crate) fn is_shared_cgnat(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 100 && octets[1] & 0xc0 == 0x40
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Reach {
    Global,
    Private,
    Loopback,
}

pub(crate) fn reach(ip: IpAddr) -> Reach {
    let ip = ip.to_canonical();
    let unrouted = match ip {
        IpAddr::V4(v4) => v4.octets()[0] == 0 || is_shared_cgnat(v4),
        IpAddr::V6(v6) => v6.is_unspecified(),
    };
    if ip.is_loopback() {
        Reach::Loopback
    } else if unrouted || is_lan(ip) {
        Reach::Private
    } else {
        Reach::Global
    }
}

pub(crate) fn ipv4_mask(prefix: u8) -> u32 {
    match prefix {
        0 => 0,
        p => !0u32 << (32 - p.min(32)),
    }
}

pub(crate) fn ipv6_mask(prefix: u8) -> u128 {
    match prefix {
        0 => 0,
        p => !0u128 << (128 - p.min(128)),
    }
}

pub(crate) fn port_unavailable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied
    )
}

pub(crate) async fn bind_first_available<T, Fut>(
    label: &str,
    ports: &[u16],
    bind: impl Fn(u16) -> Fut,
) -> io::Result<T>
where
    Fut: Future<Output = io::Result<T>>,
{
    let mut last = io::Error::from(io::ErrorKind::InvalidInput);
    for (i, &port) in ports.iter().enumerate() {
        match bind(port).await {
            Ok(bound) => return Ok(bound),
            Err(e) if port_unavailable(&e) => {
                if i + 1 < ports.len() {
                    tracing::warn!("{label}/{port} unavailable ({e}); trying the next port");
                }
                last = e;
            }
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

#[derive(Clone, Debug)]
pub(crate) struct LocalIfaceAddr {
    pub ip: IpAddr,
    pub netmask: Option<IpAddr>,
    pub index: u32,
}

#[cfg(unix)]
pub(crate) fn local_interfaces() -> Vec<LocalIfaceAddr> {
    use std::ptr;

    struct IfAddrsGuard(*mut libc::ifaddrs);
    impl Drop for IfAddrsGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: pointer was allocated by libc::getifaddrs
                unsafe { libc::freeifaddrs(self.0) };
            }
        }
    }

    let mut head: *mut libc::ifaddrs = ptr::null_mut();
    // SAFETY: head is a valid writable out-pointer for getifaddrs
    if unsafe { libc::getifaddrs(&mut head) } != 0 || head.is_null() {
        return Vec::new();
    }
    let _guard = IfAddrsGuard(head);
    let mut out = Vec::new();
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: linked list nodes remain valid until freeifaddrs in _guard
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;
        if ifa.ifa_addr.is_null() {
            continue;
        }
        // SAFETY: ifa_addr is non-null and points to a sockaddr header
        let family = unsafe { (*ifa.ifa_addr).sa_family } as libc::c_int;
        let index = if ifa.ifa_name.is_null() {
            0
        } else {
            // SAFETY: ifa_name is a NUL-terminated C string from getifaddrs
            unsafe { libc::if_nametoindex(ifa.ifa_name) }
        };
        if family == libc::AF_INET {
            // SAFETY: sa_family == AF_INET guarantees sockaddr_in layout
            let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
            let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
            let netmask = if ifa.ifa_netmask.is_null() {
                None
            } else {
                // SAFETY: netmask for an AF_INET entry has sockaddr_in layout
                let nm = unsafe { &*(ifa.ifa_netmask as *const libc::sockaddr_in) };
                Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(nm.sin_addr.s_addr))))
            };
            out.push(LocalIfaceAddr {
                ip: IpAddr::V4(ip),
                netmask,
                index,
            });
        } else if family == libc::AF_INET6 {
            // SAFETY: sa_family == AF_INET6 guarantees sockaddr_in6 layout
            let sin6 = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
            let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
            let netmask = if ifa.ifa_netmask.is_null() {
                None
            } else {
                // SAFETY: netmask for an AF_INET6 entry has sockaddr_in6 layout
                let nm = unsafe { &*(ifa.ifa_netmask as *const libc::sockaddr_in6) };
                Some(IpAddr::V6(Ipv6Addr::from(nm.sin6_addr.s6_addr)))
            };
            out.push(LocalIfaceAddr {
                ip: IpAddr::V6(ip),
                netmask,
                index,
            });
        }
    }
    out
}

#[cfg(windows)]
pub(crate) fn local_interfaces() -> Vec<LocalIfaceAddr> {
    use std::ptr;
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_INCLUDE_PREFIX, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::Networking::WinSock::{
        AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6,
    };

    let mut len: u32 = 16 * 1024;
    let mut buf = vec![0u8; len as usize];
    for _ in 0..3 {
        // SAFETY: buf has capacity len bytes and receives IP_ADAPTER_ADDRESSES_LH records
        let rc = unsafe {
            GetAdaptersAddresses(
                AF_UNSPEC as u32,
                GAA_FLAG_INCLUDE_PREFIX,
                ptr::null(),
                buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
                &mut len,
            )
        };
        if rc == ERROR_SUCCESS {
            break;
        }
        if rc == ERROR_BUFFER_OVERFLOW && len > 0 {
            buf.resize(len as usize, 0);
            continue;
        }
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut adapter = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !adapter.is_null() {
        // SAFETY: adapter points inside buf populated by GetAdaptersAddresses
        let a = unsafe { &*adapter };
        // SAFETY: Anonymous1.Anonymous holds the IPv4 interface index on Windows Vista+
        let v4_index = unsafe { a.Anonymous1.Anonymous.IfIndex };
        let v6_index = a.Ipv6IfIndex;
        let mut unicast = a.FirstUnicastAddress;
        while !unicast.is_null() {
            // SAFETY: unicast node is owned by buf
            let u = unsafe { &*unicast };
            unicast = u.Next;
            let sa = u.Address.lpSockaddr;
            if sa.is_null() {
                continue;
            }
            // SAFETY: lpSockaddr points to a valid SOCKADDR header
            let family = unsafe { (*sa).sa_family };
            if family == AF_INET {
                // SAFETY: sa_family == AF_INET guarantees SOCKADDR_IN layout
                let sin = unsafe { &*(sa.cast::<SOCKADDR_IN>()) };
                // SAFETY: S_addr reads the 32-bit IPv4 address from the IN_ADDR union
                let raw = unsafe { sin.sin_addr.S_un.S_addr };
                let ip = Ipv4Addr::from(u32::from_be(raw));
                let mask = Ipv4Addr::from(ipv4_mask(u.OnLinkPrefixLength));
                out.push(LocalIfaceAddr {
                    ip: IpAddr::V4(ip),
                    netmask: Some(IpAddr::V4(mask)),
                    index: v4_index,
                });
            } else if family == AF_INET6 {
                // SAFETY: sa_family == AF_INET6 guarantees SOCKADDR_IN6 layout
                let sin6 = unsafe { &*(sa.cast::<SOCKADDR_IN6>()) };
                // SAFETY: Byte reads the 16-byte IPv6 address from the IN6_ADDR union
                let raw = unsafe { sin6.sin6_addr.u.Byte };
                let ip = Ipv6Addr::from(raw);
                let mask = Ipv6Addr::from(ipv6_mask(u.OnLinkPrefixLength));
                out.push(LocalIfaceAddr {
                    ip: IpAddr::V6(ip),
                    netmask: Some(IpAddr::V6(mask)),
                    index: v6_index,
                });
            }
        }
        adapter = a.Next;
    }
    out
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn local_interfaces() -> Vec<LocalIfaceAddr> {
    Vec::new()
}

pub(crate) fn bind_udp_v6_only(port: u16) -> io::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_only_v6(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)).into())?;
    UdpSocket::from_std(socket.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_group_ipv6_by_64_and_keep_ipv4_whole() {
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        assert_eq!(
            host_prefix(ip("2001:db8:1:2:3:4:5:6")),
            ip("2001:db8:1:2::")
        );
        assert_eq!(host_prefix(ip("192.0.2.7")), ip("192.0.2.7"));
        assert_eq!(ipv4_mask(24), 0xffff_ff00);
        assert_eq!(ipv4_mask(0), 0);
        assert_eq!(ipv4_mask(40), u32::MAX);
        assert_eq!(ipv6_mask(64), !0u128 << 64);
    }

    #[tokio::test]
    async fn binding_moves_to_the_next_port_only_when_the_port_is_unavailable() {
        use std::io::{Error, ErrorKind};
        let attempts = std::cell::RefCell::new(Vec::new());

        let bound = bind_first_available("test", &[10, 20, 0], |port| {
            attempts.borrow_mut().push(port);
            async move {
                match port {
                    10 => Err(Error::from(ErrorKind::AddrInUse)),
                    20 => Err(Error::from(ErrorKind::PermissionDenied)),
                    _ => Ok(port),
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(bound, 0);
        assert_eq!(*attempts.borrow(), vec![10, 20, 0]);

        attempts.borrow_mut().clear();
        let bound = bind_first_available("test", &[10, 20, 0], |port| {
            attempts.borrow_mut().push(port);
            async move { Ok(port) }
        })
        .await
        .unwrap();
        assert_eq!(bound, 10);
        assert_eq!(*attempts.borrow(), vec![10]);

        for kind in [ErrorKind::AddrNotAvailable, ErrorKind::Unsupported] {
            attempts.borrow_mut().clear();
            let err = bind_first_available::<u16, _>("test", &[10, 20, 0], |port| {
                attempts.borrow_mut().push(port);
                async move { Err(Error::from(kind)) }
            })
            .await
            .unwrap_err();
            assert_eq!(err.kind(), kind);
            assert_eq!(*attempts.borrow(), vec![10], "{kind:?} must not be retried");
        }

        attempts.borrow_mut().clear();
        let err = bind_first_available::<u16, _>("test", &[10, 0], |port| {
            attempts.borrow_mut().push(port);
            async move { Err(Error::from(ErrorKind::AddrInUse)) }
        })
        .await
        .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AddrInUse);
        assert_eq!(*attempts.borrow(), vec![10, 0]);
    }
}
