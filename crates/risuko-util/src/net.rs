use std::net::Ipv4Addr;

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
