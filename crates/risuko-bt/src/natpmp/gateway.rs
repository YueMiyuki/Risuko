use std::net::Ipv4Addr;
use std::time::Duration;

use risuko_util::sync::Mutex;

fn usable_gateway(ip: &Ipv4Addr) -> bool {
    !ip.is_unspecified() && !ip.is_loopback()
}

#[cfg(any(target_os = "linux", target_os = "android", test))]
pub(super) fn parse_proc_net_route(table: &str) -> Option<Ipv4Addr> {
    const RTF_UP: u32 = 0x1;
    const RTF_GATEWAY: u32 = 0x2;
    for line in table.lines().skip(1) {
        let mut cols = line.split_whitespace();
        let (Some(_iface), Some(dest), Some(gw), Some(flags), Some(mask)) = (
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.nth(3),
        ) else {
            continue;
        };
        if dest != "00000000" || mask != "00000000" {
            continue;
        }
        let Ok(flags) = u32::from_str_radix(flags, 16) else {
            continue;
        };
        if (flags & (RTF_UP | RTF_GATEWAY)) != (RTF_UP | RTF_GATEWAY) {
            continue;
        }
        if let Ok(raw) = u32::from_str_radix(gw, 16) {
            let ip = Ipv4Addr::from(raw.to_ne_bytes());
            if usable_gateway(&ip) {
                return Some(ip);
            }
        }
    }
    None
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn parse_macos_route_output(output: &str) -> Option<Ipv4Addr> {
    for line in output.lines() {
        if let Some(rest) = line.trim().strip_prefix("gateway:") {
            if let Ok(ip) = rest.trim().parse::<Ipv4Addr>() {
                if usable_gateway(&ip) {
                    return Some(ip);
                }
            }
        }
    }
    None
}

type GatewayCache = Mutex<Option<(std::time::Instant, Option<Ipv4Addr>)>>;

pub(crate) fn default_gateway_ipv4() -> Option<Ipv4Addr> {
    static CACHE: std::sync::OnceLock<GatewayCache> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    let now = std::time::Instant::now();
    {
        let guard = cache.lock();
        if let Some((at, ip)) = *guard {
            if now.duration_since(at) < Duration::from_secs(5) {
                return ip;
            }
        }
    }
    let detected = detect_default_gateway_ipv4();
    *cache.lock() = Some((std::time::Instant::now(), detected));
    detected
}

fn detect_default_gateway_ipv4() -> Option<Ipv4Addr> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let text = std::fs::read_to_string("/proc/net/route").ok()?;
        parse_proc_net_route(&text)
    }
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/sbin/route")
            .args(["-n", "get", "default"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        parse_macos_route_output(&text)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
        use windows_sys::Win32::NetworkManagement::IpHelper::{
            GetIpForwardTable, MIB_IPFORWARDROW, MIB_IPFORWARDTABLE,
        };
        let mut size: u32 = 0;
        // SAFETY: querying required buffer size with null pointer
        let rc = unsafe { GetIpForwardTable(std::ptr::null_mut(), &mut size, 0) };
        if (rc != ERROR_INSUFFICIENT_BUFFER && rc != NO_ERROR) || size == 0 {
            return None;
        }
        let words = (size as usize).div_ceil(std::mem::size_of::<u64>());
        let mut buf = vec![0u64; words];
        // SAFETY: buffer is 8-byte aligned and sized per GetIpForwardTable
        let rc = unsafe { GetIpForwardTable(buf.as_mut_ptr().cast(), &mut size, 0) };
        if rc != NO_ERROR {
            return None;
        }
        // SAFETY: GetIpForwardTable populated MIB_IPFORWARDTABLE header and rows
        let table = unsafe { &*(buf.as_ptr().cast::<MIB_IPFORWARDTABLE>()) };
        let count = table.dwNumEntries as usize;
        let header_size = std::mem::offset_of!(MIB_IPFORWARDTABLE, table);
        let row_size = std::mem::size_of::<MIB_IPFORWARDROW>();
        let max_rows = (size as usize).saturating_sub(header_size) / row_size;
        let rows_ptr = std::ptr::addr_of!(table.table).cast::<MIB_IPFORWARDROW>();
        for i in 0..count.min(max_rows) {
            // SAFETY: i < max_rows stays within the allocated buffer
            let row = unsafe { rows_ptr.add(i).read_unaligned() };
            if row.dwForwardDest == 0 && row.dwForwardMask == 0 {
                let ip = Ipv4Addr::from(row.dwForwardNextHop.to_ne_bytes());
                if usable_gateway(&ip) {
                    return Some(ip);
                }
            }
        }
        None
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        windows
    )))]
    {
        None
    }
}
