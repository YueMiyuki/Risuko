use std::net::{Ipv4Addr, SocketAddrV4};

#[derive(Debug, Clone)]
pub struct Ed2kFileLink {
    pub file_name: String,
    pub file_size: u64,
    pub file_hash_bytes: [u8; 16],
    pub sources: Vec<SocketAddrV4>,
}

pub const ED2K_CHUNK_SIZE: u64 = 9_728_000;
pub const ED2K_BLOCK_SIZE: u64 = 184_320;
pub const MAX_ED2K_FILE_SIZE: u64 = 256 * 1024 * 1024 * 1024;

pub(crate) const OLD_MAX_FILE_SIZE: u64 = 4_290_048_000;
const LOW_ID_THRESHOLD: u32 = 16_777_216;

pub fn is_high_id(client_id: u32) -> bool {
    if client_id < LOW_ID_THRESHOLD {
        return false;
    }
    let ip = client_id_to_ip(client_id);
    !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast()
}

pub fn client_id_to_ip(client_id: u32) -> Ipv4Addr {
    Ipv4Addr::from(client_id.to_le_bytes())
}

pub fn part_hash_count(file_size: u64) -> u64 {
    file_size / ED2K_CHUNK_SIZE + 1
}

pub fn is_large_file(file_size: u64) -> bool {
    file_size > OLD_MAX_FILE_SIZE
}

pub fn chunk_count(file_size: u64) -> u64 {
    file_size.div_ceil(ED2K_CHUNK_SIZE)
}
