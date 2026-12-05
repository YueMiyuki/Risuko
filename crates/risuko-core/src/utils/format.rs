pub fn bytes_to_size(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB", "PB"];
    if bytes == 0 {
        return "0 B".to_string();
    }
    let mut val = bytes as f64;
    let mut unit = 0;
    while val >= 1024.0 && unit + 1 < UNITS.len() {
        val /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if val >= 100.0 {
        format!("{val:.0} {}", UNITS[unit])
    } else if val >= 10.0 {
        format!("{val:.1} {}", UNITS[unit])
    } else {
        format!("{val:.2} {}", UNITS[unit])
    }
}

pub fn format_speed(bytes_per_sec: u64) -> String {
    format!("{}/s", bytes_to_size(bytes_per_sec))
}

pub fn format_eta(remaining_bytes: u64, download_speed: u64) -> String {
    if download_speed == 0 || remaining_bytes == 0 {
        return "--".to_string();
    }
    let secs = remaining_bytes / download_speed;
    if secs >= 86_400 * 99 {
        return ">99d".to_string();
    }
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3600;
    let mins = (secs % 3600) / 60;
    let rem_s = secs % 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else if mins > 0 {
        format!("{mins}m {rem_s}s")
    } else {
        format!("{rem_s}s")
    }
}

pub fn calc_progress(total: u64, completed: u64) -> f64 {
    if total == 0 {
        return 0.0;
    }
    ((completed as f64 / total as f64) * 100.0).clamp(0.0, 100.0)
}

const RPC_SECRET_ENCODE_SET: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

pub fn build_rpc_url(host: &str, port: u16, secret: &str) -> String {
    let trimmed = host.trim();
    let unbracketed = trimmed.trim_start_matches('[').trim_end_matches(']');
    let clean_host = if unbracketed.is_empty() || unbracketed == "0.0.0.0" || unbracketed == "::" {
        "127.0.0.1".to_string()
    } else if unbracketed.contains(':') {
        format!("[{unbracketed}]")
    } else {
        unbracketed.to_string()
    };
    let trimmed_secret = secret.trim();
    if trimmed_secret.is_empty() {
        format!("http://{clean_host}:{port}/jsonrpc")
    } else {
        let encoded = percent_encoding::utf8_percent_encode(trimmed_secret, RPC_SECRET_ENCODE_SET);
        format!("http://token:{encoded}@{clean_host}:{port}/jsonrpc")
    }
}

pub fn parse_bitfield_grid(bitfield_hex: &str, num_pieces: usize, cells: usize) -> Vec<u8> {
    let cells = cells.max(1);
    if bitfield_hex.is_empty() || num_pieces == 0 {
        return vec![0; cells];
    }
    let bytes: Vec<u8> = (0..bitfield_hex.len())
        .step_by(2)
        .filter_map(|i| bitfield_hex.get(i..i + 2))
        .filter_map(|pair| u8::from_str_radix(pair, 16).ok())
        .collect();
    if bytes.is_empty() {
        return vec![0; cells];
    }
    let mut out = vec![0u8; cells];
    for (cell_idx, slot) in out.iter_mut().enumerate() {
        let start = (cell_idx * num_pieces) / cells;
        let end = (((cell_idx + 1) * num_pieces) / cells)
            .max(start + 1)
            .min(num_pieces);
        let mut done = 0usize;
        let mut count = 0usize;
        for piece in start..end {
            let byte_idx = piece / 8;
            let bit_idx = 7 - (piece % 8);
            if let Some(&b) = bytes.get(byte_idx) {
                count += 1;
                if (b >> bit_idx) & 1 == 1 {
                    done += 1;
                }
            }
        }
        *slot = if count == 0 || done == 0 {
            0
        } else if done == count {
            4
        } else {
            let ratio = done as f64 / count as f64;
            if ratio >= 0.75 {
                3
            } else if ratio >= 0.4 {
                2
            } else {
                1
            }
        };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sizes_eta_and_bitfield() {
        assert_eq!(bytes_to_size(0), "0 B");
        assert_eq!(bytes_to_size(1536), "1.50 KB");
        assert_eq!(format_speed(1024 * 1024), "1.00 MB/s");
        assert_eq!(format_eta(3661, 1), "1h 1m");
        assert_eq!(
            build_rpc_url("127.0.0.1", 16800, "sec"),
            "http://token:sec@127.0.0.1:16800/jsonrpc"
        );
        let grid = parse_bitfield_grid("f0", 8, 2);
        assert_eq!(grid, vec![4, 0]);
    }

    #[test]
    fn builds_rpc_url_for_ipv6_and_special_secret_chars() {
        assert_eq!(
            build_rpc_url("::", 16800, ""),
            "http://127.0.0.1:16800/jsonrpc"
        );
        assert_eq!(
            build_rpc_url("[::]", 16800, "  "),
            "http://127.0.0.1:16800/jsonrpc"
        );
        assert_eq!(
            build_rpc_url("::1", 16800, " sec "),
            "http://token:sec@[::1]:16800/jsonrpc"
        );
        let url = build_rpc_url("[::1]", 16800, "p@ss:w/rd#?%1-_.~");
        assert_eq!(
            url,
            "http://token:p%40ss%3Aw%2Frd%23%3F%251-_.~@[::1]:16800/jsonrpc"
        );
        let parsed = risuko_http::Url::parse(&url).unwrap();
        assert_eq!(parsed.host_str(), Some("[::1]"));
        assert_eq!(parsed.password(), Some("p%40ss%3Aw%2Frd%23%3F%251-_.~"));
    }
}
