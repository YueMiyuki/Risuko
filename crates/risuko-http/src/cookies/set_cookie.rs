use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{domain_matches, suffix, StoredCookie, MAX_LIFETIME_SECS};

const MAX_PAIR_BYTES: usize = 4096;

// A deleted cookie comes back already expired
pub(super) fn parse(
    raw: &str,
    url_path: &str,
    host: &str,
    now: SystemTime,
) -> Option<StoredCookie> {
    let mut parts = raw.split(';');
    let (name, value) = parts.next()?.split_once('=')?;
    let (name, value) = (name.trim(), value.trim());
    if name.is_empty() || name.len() + value.len() > MAX_PAIR_BYTES {
        return None;
    }

    let mut domain = None;
    let mut path = None;
    let mut secure = false;
    let mut max_age = None;
    let mut expires = None;
    for attribute in parts {
        let (key, value) = attribute.split_once('=').unwrap_or((attribute, ""));
        let (key, value) = (key.trim(), value.trim());
        match key.to_ascii_lowercase().as_str() {
            "domain" => {
                let cleaned = value.trim_start_matches('.').trim().to_ascii_lowercase();
                if !cleaned.is_empty() {
                    domain = Some(cleaned);
                }
            }
            "path" if value.starts_with('/') => path = Some(value.to_string()),
            "secure" => secure = true,
            "max-age" => max_age = value.parse::<i64>().ok().or(max_age),
            "expires" => expires = parse_date(value).or(expires),
            _ => {}
        }
    }

    let (domain, host_only) = match domain {
        None => (host.to_string(), true),
        // A public suffix may only name the host itself, and then only for that host
        Some(domain) if suffix::is_host_only(&domain) => {
            (domain == host).then_some((domain, true))?
        }
        Some(domain) => domain_matches(host, &domain, false).then_some((domain, false))?,
    };
    let expires_at = match max_age {
        Some(seconds) if seconds <= 0 => Some(UNIX_EPOCH),
        Some(seconds) => {
            now.checked_add(Duration::from_secs((seconds as u64).min(MAX_LIFETIME_SECS)))
        }
        None => expires,
    };

    Some(StoredCookie {
        name: name.to_string(),
        value: value.to_string(),
        domain,
        host_only,
        path: path.unwrap_or_else(|| default_path(url_path)),
        secure,
        expires_at,
    })
}

fn default_path(url_path: &str) -> String {
    match url_path.rfind('/') {
        Some(end) if end > 0 && url_path.starts_with('/') => url_path[..end].to_string(),
        _ => "/".to_string(),
    }
}

fn parse_date(input: &str) -> Option<SystemTime> {
    let mut time: Option<(u32, u32, u32)> = None;
    let mut day: Option<u32> = None;
    let mut month: Option<u32> = None;
    let mut year: Option<i64> = None;

    for token in input.split(|c: char| !c.is_ascii_alphanumeric() && c != ':') {
        if token.is_empty() {
            continue;
        }
        if time.is_none() && token.contains(':') {
            let mut hms = token.split(':');
            if let (Some(h), Some(m), Some(s), None) =
                (hms.next(), hms.next(), hms.next(), hms.next())
            {
                if let (Ok(h), Ok(m), Ok(s)) =
                    (h.parse::<u32>(), m.parse::<u32>(), s.parse::<u32>())
                {
                    if h <= 23 && m <= 59 && s <= 59 {
                        time = Some((h, m, s));
                        continue;
                    }
                }
            }
        }
        if month.is_none() && token.len() >= 3 {
            if let Some(m) = parse_month(&token[..3]) {
                month = Some(m);
                continue;
            }
        }
        if token.bytes().all(|b| b.is_ascii_digit()) {
            if day.is_none() && token.len() <= 2 {
                if let Ok(d) = token.parse::<u32>() {
                    if (1..=31).contains(&d) {
                        day = Some(d);
                        continue;
                    }
                }
            }
            if year.is_none() && (token.len() == 2 || token.len() == 4) {
                if let Ok(mut y) = token.parse::<i64>() {
                    if token.len() == 2 {
                        y += if y >= 70 { 1900 } else { 2000 };
                    }
                    if y >= 1601 {
                        year = Some(y);
                    }
                }
            }
        }
    }

    let (hour, minute, second) = time?;
    let day = day?;
    let month = month?;
    let year = year?;
    let days = days_from_civil(year, month, day)?;
    let secs = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second))?;
    if secs < 0 {
        Some(UNIX_EPOCH)
    } else {
        UNIX_EPOCH.checked_add(Duration::from_secs(secs as u64))
    }
}

fn parse_month(name: &str) -> Option<u32> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let at = MONTHS.iter().position(|m| m.eq_ignore_ascii_case(name))?;
    Some(at as u32 + 1)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}
