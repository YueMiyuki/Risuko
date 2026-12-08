use chrono::{DateTime, Datelike as _, Duration, Local, NaiveDate, TimeZone as _, Timelike as _};

use crate::i18n::I18n;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalDateTimeParts {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CalendarCell {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub in_month: bool,
    pub is_past: bool,
}

pub fn format_local_datetime(epoch_secs: u64) -> String {
    let Some(utc) = DateTime::from_timestamp(epoch_secs as i64, 0) else {
        return String::new();
    };
    utc.with_timezone(&Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

pub fn format_local_datetime_with_secs(epoch_ms: u64) -> String {
    let secs = (epoch_ms / 1000) as i64;
    let Some(utc) = DateTime::from_timestamp(secs, 0) else {
        return String::new();
    };
    utc.with_timezone(&Local)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

pub fn current_year() -> i32 {
    Local::now().year()
}

pub fn epoch_to_year_month(epoch_secs: i64) -> String {
    let Some(utc) = DateTime::from_timestamp(epoch_secs, 0) else {
        return String::new();
    };
    let local = utc.with_timezone(&Local);
    format!("{:04}-{:02}", local.year(), local.month())
}

pub fn format_short_date_time(epoch_secs: i64) -> String {
    let Some(utc) = DateTime::from_timestamp(epoch_secs, 0) else {
        return String::new();
    };
    utc.with_timezone(&Local).format("%b %-d %H:%M").to_string()
}

pub fn local_parts_from_epoch(epoch_secs: u64) -> Option<LocalDateTimeParts> {
    let local = DateTime::from_timestamp(epoch_secs as i64, 0)?.with_timezone(&Local);
    Some(LocalDateTimeParts {
        year: local.year(),
        month: local.month(),
        day: local.day(),
        hour: local.hour(),
        minute: local.minute(),
    })
}

pub fn now_local_parts() -> LocalDateTimeParts {
    let local = Local::now();
    LocalDateTimeParts {
        year: local.year(),
        month: local.month(),
        day: local.day(),
        hour: local.hour(),
        minute: local.minute(),
    }
}

pub fn epoch_from_local_parts(p: LocalDateTimeParts) -> Option<u64> {
    let date = NaiveDate::from_ymd_opt(p.year, p.month, p.day)?;
    let naive = date.and_hms_opt(p.hour.min(23), p.minute.min(59), 0)?;
    let dt = Local
        .from_local_datetime(&naive)
        .earliest()
        .or_else(|| Local.from_local_datetime(&naive).latest())?;
    u64::try_from(dt.timestamp()).ok()
}

pub fn next_two_am_epoch() -> u64 {
    let now = Local::now();
    let today = now.date_naive();
    let candidate = today
        .and_hms_opt(2, 0, 0)
        .and_then(|n| Local.from_local_datetime(&n).earliest());
    if let Some(dt) = candidate {
        if dt > now {
            return dt.timestamp().max(0) as u64;
        }
    }
    let tomorrow = today + Duration::days(1);
    tomorrow
        .and_hms_opt(2, 0, 0)
        .and_then(|n| Local.from_local_datetime(&n).earliest())
        .map(|dt| dt.timestamp().max(0) as u64)
        .unwrap_or_else(|| (now.timestamp().max(0) as u64) + 3600)
}

pub fn default_schedule_epoch() -> u64 {
    let now = Local::now();
    let secs = (now.timestamp() / 60 + 1) * 60;
    secs.max(0) as u64
}

pub fn shift_month(year: i32, month: u32, delta: i32) -> (i32, u32) {
    let total = year * 12 + (month as i32 - 1) + delta;
    let next_year = total.div_euclid(12);
    let next_month = (total.rem_euclid(12) + 1) as u32;
    (next_year, next_month)
}

pub fn format_month_year(year: i32, month: u32) -> String {
    NaiveDate::from_ymd_opt(year, month, 1)
        .map(|d| d.format("%B %Y").to_string())
        .unwrap_or_else(|| format!("{year}-{month:02}"))
}

pub fn format_local_picker_label(epoch_secs: u64, hour24: bool) -> String {
    let Some(utc) = DateTime::from_timestamp(epoch_secs as i64, 0) else {
        return String::new();
    };
    let fmt = if hour24 {
        "%b %-d, %Y, %H:%M"
    } else {
        "%b %-d, %Y, %I:%M %p"
    };
    utc.with_timezone(&Local).format(fmt).to_string()
}

pub fn month_calendar_grid(year: i32, month: u32, allow_past: bool) -> Vec<CalendarCell> {
    let Some(first) = NaiveDate::from_ymd_opt(year, month, 1) else {
        return Vec::new();
    };
    let offset = i64::from(first.weekday().num_days_from_sunday());
    let start = first - Duration::days(offset);
    let today = Local::now().date_naive();
    (0..42)
        .map(|i| {
            let d = start + Duration::days(i);
            CalendarCell {
                year: d.year(),
                month: d.month(),
                day: d.day(),
                in_month: d.month() == month && d.year() == year,
                is_past: !allow_past && d < today,
            }
        })
        .collect()
}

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

pub fn bytes_to_size_precision(bytes: u64, precision: usize) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB", "PB"];
    if bytes == 0 {
        return "0 KB".to_string();
    }
    let mut val = bytes as f64;
    let mut unit = 0;
    while val >= 1024.0 && unit + 1 < UNITS.len() {
        val /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{val:.precision$} {}", UNITS[unit])
    }
}

pub fn format_speed(bytes_per_sec: u64) -> String {
    format!("{}/s", bytes_to_size(bytes_per_sec))
}

pub fn format_speed_precision(bytes_per_sec: u64, precision: usize) -> String {
    format!("{}/s", bytes_to_size_precision(bytes_per_sec, precision))
}

pub fn format_progress_percent(total: u64, completed: u64) -> String {
    let pct = calc_progress(total, completed);
    let rounded = (pct * 10.0).round() / 10.0;
    if (rounded - rounded.round()).abs() < 1e-6 {
        format!("{:.0}%", rounded.round())
    } else {
        format!("{rounded:.1}%")
    }
}

pub fn format_eta(remaining_bytes: u64, download_speed: u64) -> String {
    if download_speed == 0 || remaining_bytes == 0 {
        return "--".to_string();
    }
    let secs = remaining_bytes.div_ceil(download_speed);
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

pub fn format_eta_localized(remaining_bytes: u64, download_speed: u64, t: &I18n) -> String {
    if download_speed == 0 || remaining_bytes == 0 {
        return String::new();
    }
    let secs = remaining_bytes.div_ceil(download_speed);
    format_duration_localized(secs, t)
}

pub fn format_duration_localized(secs: u64, t: &I18n) -> String {
    if secs >= 86_400 {
        return t.t("app.gt1d");
    }
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let rem_s = secs % 60;
    let mut parts = Vec::new();
    if hours > 0 {
        parts.push(format!("{hours}{}", t.t("app.hour")));
    }
    if mins > 0 {
        parts.push(format!("{mins}{}", t.t("app.minute")));
    }
    if rem_s > 0 || parts.is_empty() {
        parts.push(format!("{rem_s}{}", t.t("app.second")));
    }
    parts.join("")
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

pub fn build_magnet_link(info_hash: &str, name: Option<&str>) -> String {
    let hash = info_hash.trim();
    let mut link = format!("magnet:?xt=urn:btih:{hash}");
    if let Some(raw_name) = name {
        let trimmed = raw_name.trim();
        if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case(hash) {
            let encoded = percent_encoding::utf8_percent_encode(trimmed, RPC_SECRET_ENCODE_SET);
            link.push_str("&dn=");
            link.push_str(&encoded.to_string());
        }
    }
    link
}

pub fn heat_level_for_percent(pct: f64) -> u8 {
    if pct <= 0.0 {
        0
    } else if pct < 25.0 {
        1
    } else if pct < 50.0 {
        2
    } else if pct < 75.0 {
        3
    } else {
        4
    }
}

pub fn parse_bitfield_grid(bitfield_hex: &str, num_pieces: usize, cells: usize) -> Vec<u8> {
    let cells = cells.max(1);
    if bitfield_hex.is_empty() || num_pieces == 0 {
        return Vec::new();
    }
    let bytes: Vec<u8> = (0..bitfield_hex.len())
        .step_by(2)
        .filter_map(|i| bitfield_hex.get(i..i + 2))
        .filter_map(|pair| u8::from_str_radix(pair, 16).ok())
        .collect();
    if bytes.is_empty() {
        return Vec::new();
    }
    let bucket_count = cells.min(num_pieces).max(1);
    let mut out = vec![0u8; bucket_count];
    for (cell_idx, slot) in out.iter_mut().enumerate() {
        let start = (cell_idx * num_pieces) / bucket_count;
        let end = (((cell_idx + 1) * num_pieces) / bucket_count)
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
        } else {
            let pct = (done as f64 / count as f64) * 100.0;
            heat_level_for_percent(pct)
        };
    }
    out
}

pub fn parse_bitfield_percents(bitfield_hex: &str, num_pieces: usize, buckets: usize) -> Vec<u8> {
    if bitfield_hex.is_empty() || num_pieces == 0 || buckets == 0 {
        return Vec::new();
    }
    let bytes: Vec<u8> = (0..bitfield_hex.len())
        .step_by(2)
        .filter_map(|i| bitfield_hex.get(i..i + 2))
        .filter_map(|pair| u8::from_str_radix(pair, 16).ok())
        .collect();
    if bytes.is_empty() {
        return Vec::new();
    }
    let bucket_count = buckets.min(num_pieces).max(1);
    let mut out = vec![0u8; bucket_count];
    for (idx, slot) in out.iter_mut().enumerate() {
        let start = (idx * num_pieces) / bucket_count;
        let end = (((idx + 1) * num_pieces) / bucket_count)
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
        *slot = if count == 0 {
            0
        } else {
            ((done as f64 / count as f64) * 100.0)
                .round()
                .clamp(0.0, 100.0) as u8
        };
    }
    out
}

pub fn chunk_progress_to_grid(chunk_percents: &[u8]) -> Vec<u8> {
    chunk_percents
        .iter()
        .map(|&p| heat_level_for_percent(f64::from(p)))
        .collect()
}

fn json_u64(v: &serde_json::Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_f64().map(|f| f.max(0.0).round() as u64))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

fn chunk_entry_percent(v: &serde_json::Value) -> Option<u8> {
    if let Some(obj) = v.as_object() {
        let total = obj.get("totalLength").and_then(json_u64).unwrap_or(0);
        let completed = obj.get("completedLength").and_then(json_u64).unwrap_or(0);
        return Some(calc_progress(total, completed).round().clamp(0.0, 100.0) as u8);
    }
    json_u64(v).map(|n| n.min(100) as u8)
}

fn is_bt_task_value(task: &serde_json::Value) -> bool {
    task.get("bittorrent").is_some_and(|v| !v.is_null())
        || task
            .get("infoHash")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        || task
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|k| k == "torrent" || k == "bt")
}

pub fn build_task_piece_grid(task: &serde_json::Value, default_split: usize) -> Vec<u8> {
    let target_cells = default_split.clamp(1, 128);
    let is_bt = is_bt_task_value(task);
    let total = task.get("totalLength").and_then(json_u64).unwrap_or(0);
    let completed = task.get("completedLength").and_then(json_u64).unwrap_or(0);
    let status = task
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let is_fully_completed = status == "complete" || (total > 0 && completed >= total);
    if is_bt && is_fully_completed {
        return vec![4; target_cells];
    }
    let bitfield = task
        .get("bitfield")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let num_pieces = task.get("numPieces").and_then(json_u64).unwrap_or(0) as usize;
    if !bitfield.is_empty() && num_pieces > 0 {
        return parse_bitfield_grid(bitfield, num_pieces, target_cells);
    }
    if let Some(arr) = task
        .get("chunkProgress")
        .and_then(serde_json::Value::as_array)
    {
        let percents: Vec<u8> = arr.iter().filter_map(chunk_entry_percent).collect();
        if percents.len() > 1 {
            return chunk_progress_to_grid(&percents);
        }
    }
    Vec::new()
}

pub fn build_task_split_progress(
    task: &serde_json::Value,
    default_split: usize,
) -> Vec<(String, u8)> {
    let is_bt = is_bt_task_value(task);
    let total = task.get("totalLength").and_then(json_u64).unwrap_or(0);
    let completed = task.get("completedLength").and_then(json_u64).unwrap_or(0);
    let status = task
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let buckets = default_split.clamp(1, 128);
    if !is_bt {
        if let Some(arr) = task
            .get("chunkProgress")
            .and_then(serde_json::Value::as_array)
        {
            let percents: Vec<u8> = arr.iter().filter_map(chunk_entry_percent).collect();
            if percents.len() > 1 {
                return percents
                    .into_iter()
                    .enumerate()
                    .map(|(i, p)| (format!("T{}", i + 1), p))
                    .collect();
            }
        }
        return Vec::new();
    }
    if status == "complete" || (total > 0 && completed >= total) {
        return (0..buckets).map(|i| (format!("S{}", i + 1), 100)).collect();
    }
    let bitfield = task
        .get("bitfield")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let num_pieces = task.get("numPieces").and_then(json_u64).unwrap_or(0) as usize;
    if !bitfield.is_empty() && num_pieces > 0 {
        return parse_bitfield_percents(bitfield, num_pieces, buckets)
            .into_iter()
            .enumerate()
            .map(|(i, p)| (format!("S{}", i + 1), p))
            .collect();
    }
    Vec::new()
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
        assert_eq!(format_eta(5, 10), "1s");
        assert_eq!(format_progress_percent(1000, 425), "42.5%");
        assert_eq!(format_speed_precision(0, 1), "0 KB/s");
        assert_eq!(format_speed_precision(1536, 1), "1.5 KB/s");
        let seeding_bt = serde_json::json!({
            "status": "active",
            "infoHash": "0123456789abcdef0123456789abcdef01234567",
            "totalLength": "1000",
            "completedLength": "1000",
        });
        assert_eq!(build_task_piece_grid(&seeding_bt, 32), vec![4u8; 32]);
        assert_eq!(build_task_split_progress(&seeding_bt, 32).len(), 32);
        assert_eq!(format_progress_percent(1000, 1000), "100%");
        assert_eq!(
            build_rpc_url("127.0.0.1", 16800, "sec"),
            "http://token:sec@127.0.0.1:16800/jsonrpc"
        );
        let grid = parse_bitfield_grid("f0", 8, 2);
        assert_eq!(grid, vec![4, 0]);
        assert!(parse_bitfield_grid("", 0, 128).is_empty());
        assert_eq!(
            chunk_progress_to_grid(&[0, 10, 30, 60, 100]),
            vec![0, 1, 2, 3, 4]
        );
    }

    #[test]
    fn formats_localized_eta_with_ceiling() {
        let t = I18n::new("en-US");
        assert_eq!(format_eta_localized(5, 10, &t), "1s");
        assert_eq!(format_eta_localized(3661, 1, &t), "1h1m1s");
        assert_eq!(format_eta_localized(90_000, 1, &t), t.t("app.gt1d"));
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
