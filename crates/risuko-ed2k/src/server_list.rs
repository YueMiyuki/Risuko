use std::net::{Ipv4Addr, SocketAddrV4};

#[derive(Debug, Clone, Copy)]
pub struct ServerEntry {
    pub addr: SocketAddrV4,
    pub name: &'static str,
}

const DEFAULT_SERVERS: [([u8; 4], u16, &str); 5] = [
    ([176, 123, 5, 89], 4725, "eMule Sunrise"),
    ([45, 82, 80, 155], 5687, "eMule Security"),
    ([85, 239, 33, 123], 4232, "!! Sharing-Devils No.2 !!"),
    ([91, 208, 162, 87], 4232, "!! Sharing-Devils No.1 !!"),
    ([145, 239, 2, 134], 4661, "GrupoTS Server"),
];

pub fn server_list(entries: &[String]) -> Vec<ServerEntry> {
    let custom: Vec<ServerEntry> = entries
        .iter()
        .filter_map(|entry| {
            let addr = entry.parse().ok()?;
            Some(ServerEntry {
                addr,
                name: "Custom",
            })
        })
        .collect();
    if !custom.is_empty() {
        return custom;
    }
    DEFAULT_SERVERS
        .iter()
        .map(|&(ip, port, name)| ServerEntry {
            addr: SocketAddrV4::new(Ipv4Addr::from(ip), port),
            name,
        })
        .collect()
}
