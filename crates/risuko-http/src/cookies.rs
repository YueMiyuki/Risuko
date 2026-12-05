use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http::HeaderValue;
use url::{Host, Url};

const MAX_COOKIE_LIFETIME_SECS: u64 = 400 * 86_400;

struct StoredCookie {
    name: String,
    value: String,
    domain: String,
    host_only: bool,
    path: String,
    secure: bool,
    expires_at: Option<SystemTime>,
}

#[derive(Default)]
pub struct Jar {
    inner: Mutex<Vec<StoredCookie>>,
}

impl Jar {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load_netscape<R: Read>(&self, reader: R) -> std::io::Result<usize> {
        let mut parsed = Vec::new();
        let now_secs = now_unix_secs();
        let mut buf = BufReader::new(reader);
        let mut line = String::new();
        while buf.read_line(&mut line)? > 0 {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                let payload = if let Some(rest) = trimmed.strip_prefix("#HttpOnly_") {
                    Some(rest)
                } else if let Some(rest) = trimmed.strip_prefix("# HttpOnly_") {
                    Some(rest)
                } else if trimmed.starts_with('#') {
                    None
                } else {
                    Some(trimmed)
                };
                if let Some(payload) = payload {
                    let mut cols = payload.split('\t');
                    let fields = (
                        cols.next(),
                        cols.next(),
                        cols.next(),
                        cols.next(),
                        cols.next(),
                        cols.next(),
                        cols.next(),
                    );
                    if let (
                        Some(domain_field),
                        Some(subdomains_raw),
                        Some(path),
                        Some(secure_raw),
                        Some(expires_col),
                        Some(name),
                        Some(value),
                    ) = fields
                    {
                        if !name.is_empty() {
                            let include_subdomains = subdomains_raw.eq_ignore_ascii_case("TRUE");
                            let secure = secure_raw.eq_ignore_ascii_case("TRUE");
                            let expires_raw = expires_col.trim();
                            let mut expired = false;
                            let expires_at = if expires_raw.is_empty() || expires_raw == "0" {
                                None
                            } else {
                                match expires_raw.parse::<i64>() {
                                    Ok(v) if v <= now_secs => {
                                        expired = true;
                                        None
                                    }
                                    Ok(v) => {
                                        let max_secs = (now_secs.max(0) as u64)
                                            .saturating_add(MAX_COOKIE_LIFETIME_SECS);
                                        UNIX_EPOCH.checked_add(Duration::from_secs(
                                            (v as u64).min(max_secs),
                                        ))
                                    }
                                    Err(_) => None,
                                }
                            };
                            if !expired {
                                let bare_domain =
                                    domain_field.trim().trim_matches('.').to_ascii_lowercase();
                                if !bare_domain.is_empty() {
                                    let cookie_path = if path.starts_with('/') {
                                        path.to_string()
                                    } else {
                                        "/".to_string()
                                    };
                                    parsed.push(StoredCookie {
                                        name: name.to_string(),
                                        value: value.to_string(),
                                        domain: bare_domain,
                                        host_only: !include_subdomains,
                                        path: cookie_path,
                                        secure,
                                        expires_at,
                                    });
                                }
                            }
                        }
                    } else {
                        let col_count = payload.bytes().filter(|&b| b == b'\t').count() + 1;
                        if col_count > 1 {
                            tracing::warn!(
                                "cookies.txt: skipping malformed line ({col_count} tab-separated fields, need 7)"
                            );
                        }
                    }
                }
            }
            line.clear();
        }
        let count = parsed.len();
        if let Ok(mut store) = self.inner.lock() {
            for cookie in parsed {
                upsert_cookie(&mut store, cookie);
            }
        }
        Ok(count)
    }

    pub fn set_cookies(&self, cookies: &mut dyn Iterator<Item = &HeaderValue>, url: &Url) {
        let Some(req_host) = url.host_str().map(normalize_host) else {
            return;
        };
        let now = SystemTime::now();
        let Ok(mut store) = self.inner.lock() else {
            return;
        };
        store.retain(|c| c.expires_at.is_none_or(|exp| exp > now));
        for hv in cookies {
            let Ok(raw) = hv.to_str() else { continue };
            let Some((entry, remove)) = parse_set_cookie(raw, url, &req_host, now) else {
                continue;
            };
            if remove {
                store.retain(|c| {
                    !(c.name == entry.name && c.domain == entry.domain && c.path == entry.path)
                });
            } else {
                upsert_cookie(&mut store, entry);
            }
        }
    }

    pub fn cookies(&self, url: &Url) -> Option<HeaderValue> {
        let req_host = normalize_host(url.host_str()?);
        let req_path = url.path();
        let is_secure = matches!(url.scheme(), "https" | "wss");
        let now = SystemTime::now();
        let store = self.inner.lock().ok()?;
        let mut matched: Vec<&StoredCookie> = store
            .iter()
            .filter(|c| {
                !c.expires_at.is_some_and(|exp| exp <= now)
                    && (!c.secure || is_secure)
                    && domain_matches(&req_host, &c.domain, c.host_only)
                    && path_matches(req_path, &c.path)
            })
            .collect();
        if matched.is_empty() {
            return None;
        }
        matched.sort_by_key(|a| std::cmp::Reverse(a.path.len()));
        let mut s = String::new();
        for c in matched {
            if !s.is_empty() {
                s.push_str("; ");
            }
            s.push_str(&c.name);
            s.push('=');
            s.push_str(&c.value);
        }
        HeaderValue::from_str(&s).ok()
    }
}

fn upsert_cookie(store: &mut Vec<StoredCookie>, cookie: StoredCookie) {
    if let Some(existing) = store
        .iter_mut()
        .find(|c| c.name == cookie.name && c.domain == cookie.domain && c.path == cookie.path)
    {
        *existing = cookie;
    } else {
        store.push(cookie);
    }
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_matches('.')
        .to_ascii_lowercase()
}

fn default_path(url_path: &str) -> String {
    if url_path.is_empty() || !url_path.starts_with('/') {
        return "/".to_string();
    }
    match url_path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(idx) => url_path[..idx].to_string(),
    }
}

fn domain_matches(req_host: &str, cookie_domain: &str, host_only: bool) -> bool {
    if req_host == cookie_domain {
        return true;
    }
    if host_only || req_host.parse::<std::net::IpAddr>().is_ok() {
        return false;
    }
    req_host.len() > cookie_domain.len()
        && req_host.ends_with(cookie_domain)
        && req_host.as_bytes()[req_host.len() - cookie_domain.len() - 1] == b'.'
}

fn path_matches(req_path: &str, cookie_path: &str) -> bool {
    let req = if req_path.is_empty() { "/" } else { req_path };
    if req == cookie_path {
        return true;
    }
    if req.starts_with(cookie_path) {
        if cookie_path.ends_with('/') {
            return true;
        }
        return req.as_bytes().get(cookie_path.len()) == Some(&b'/');
    }
    false
}

fn parse_set_cookie(
    raw: &str,
    url: &Url,
    req_host: &str,
    now: SystemTime,
) -> Option<(StoredCookie, bool)> {
    let mut parts = raw.split(';');
    let pair = parts.next()?.trim();
    let (name, value) = pair.split_once('=')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let value = value.trim();

    let mut domain_attr: Option<String> = None;
    let mut path_attr: Option<String> = None;
    let mut secure = false;
    let mut max_age: Option<i64> = None;
    let mut expires_at: Option<SystemTime> = None;

    for attr in parts {
        let attr = attr.trim();
        if attr.is_empty() {
            continue;
        }
        let (k, v) = match attr.split_once('=') {
            Some((k, v)) => (k.trim(), Some(v.trim())),
            None => (attr, None),
        };
        if k.eq_ignore_ascii_case("domain") {
            if let Some(val) = v {
                let cleaned = val.trim_start_matches('.').trim().to_ascii_lowercase();
                if !cleaned.is_empty() {
                    domain_attr = Some(cleaned);
                }
            }
        } else if k.eq_ignore_ascii_case("path") {
            if let Some(val) = v {
                if val.starts_with('/') {
                    path_attr = Some(val.to_string());
                }
            }
        } else if k.eq_ignore_ascii_case("secure") {
            secure = true;
        } else if k.eq_ignore_ascii_case("max-age") {
            if let Some(val) = v {
                if let Ok(secs) = val.parse::<i64>() {
                    max_age = Some(secs);
                }
            }
        } else if k.eq_ignore_ascii_case("expires") {
            if let Some(val) = v {
                if let Some(ts) = parse_cookie_date(val) {
                    expires_at = Some(ts);
                }
            }
        }
    }

    let (domain, host_only) = match domain_attr {
        Some(dom) => {
            if is_host_only_domain(&dom) {
                if dom == req_host {
                    (req_host.to_string(), true)
                } else {
                    return None;
                }
            } else if !domain_matches(req_host, &dom, false) {
                return None;
            } else {
                (dom, false)
            }
        }
        None => (req_host.to_string(), true),
    };

    let path = path_attr.unwrap_or_else(|| default_path(url.path()));
    let (final_expires, remove) = match max_age {
        Some(secs) if secs <= 0 => (None, true),
        Some(secs) => {
            let clamped = (secs as u64).min(MAX_COOKIE_LIFETIME_SECS);
            (now.checked_add(Duration::from_secs(clamped)), false)
        }
        None => match expires_at {
            Some(ts) if ts <= now => (Some(ts), true),
            other => (other, false),
        },
    };

    Some((
        StoredCookie {
            name: name.to_string(),
            value: value.to_string(),
            domain,
            host_only,
            path,
            secure,
            expires_at: final_expires,
        },
        remove,
    ))
}

fn parse_cookie_date(input: &str) -> Option<SystemTime> {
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

fn parse_month(s: &str) -> Option<u32> {
    match s.to_ascii_lowercase().as_str() {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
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

struct PslRules {
    exact: HashSet<Box<str>>,
    wildcard: HashSet<Box<str>>,
    exception: HashSet<Box<str>>,
}

impl PslRules {
    fn parse(raw: &str) -> Self {
        let mut exact = HashSet::new();
        let mut wildcard = HashSet::new();
        let mut exception = HashSet::new();
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with("//") {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix('!') {
                if let Some(norm) = normalize_psl_rule(rest) {
                    exception.insert(norm.into_boxed_str());
                }
            } else if let Some(rest) = trimmed.strip_prefix("*.") {
                if let Some(norm) = normalize_psl_rule(rest) {
                    wildcard.insert(norm.into_boxed_str());
                }
            } else if let Some(norm) = normalize_psl_rule(trimmed) {
                exact.insert(norm.into_boxed_str());
            }
        }
        Self {
            exact,
            wildcard,
            exception,
        }
    }

    fn is_public_suffix(&self, domain: &str) -> bool {
        if self.exception.contains(domain) {
            return false;
        }
        if self.exact.contains(domain) {
            return true;
        }
        if let Some((_, parent)) = domain.split_once('.') {
            if !parent.is_empty() && self.wildcard.contains(parent) {
                return true;
            }
        }
        false
    }
}

fn normalize_psl_rule(rule: &str) -> Option<String> {
    let trimmed = rule.trim().trim_matches('.');
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.is_ascii() {
        return Some(trimmed.to_ascii_lowercase());
    }
    match Host::parse(trimmed).ok()? {
        Host::Domain(d) => Some(d),
        _ => None,
    }
}

static PUBLIC_SUFFIXES: LazyLock<Option<PslRules>> = LazyLock::new(|| {
    let compressed = include_bytes!(concat!(env!("OUT_DIR"), "/psl.bin"));
    let mut decoder = flate2::read::ZlibDecoder::new(&compressed[..]);
    let mut raw = String::new();
    decoder.read_to_string(&mut raw).ok()?;
    Some(PslRules::parse(&raw))
});

fn is_host_only_domain(domain: &str) -> bool {
    let domain = domain.trim_matches('.').to_ascii_lowercase();
    if domain.is_empty() || !domain.contains('.') || domain.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    PUBLIC_SUFFIXES
        .as_ref()
        .is_some_and(|rules| rules.is_public_suffix(&domain))
}

#[cfg(test)]
fn spans_unrelated_sites(domain: &str, url: &Url) -> bool {
    let domain = domain.trim_matches('.').to_ascii_lowercase();
    if url
        .host_str()
        .is_some_and(|host| normalize_host(host) == domain)
    {
        return false;
    }
    is_host_only_domain(&domain)
}

pub(crate) type SharedJar = Arc<Jar>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_simple_cookie() {
        let jar = Jar::new();
        let url = Url::parse("https://example.com/").unwrap();
        let header = HeaderValue::from_static("session=abc; Path=/; Domain=example.com");
        jar.set_cookies(&mut std::iter::once(&header), &url);
        let header = jar.cookies(&url).expect("cookie should match");
        assert_eq!(header.to_str().unwrap(), "session=abc");
    }

    #[test]
    fn response_cookies_cannot_claim_a_whole_registry() {
        let jar = Jar::new();
        let origin = Url::parse("https://a.example.com/").unwrap();
        let set = |value: &'static str, url: &Url| {
            let header = HeaderValue::from_static(value);
            jar.set_cookies(&mut std::iter::once(&header), url);
        };
        set("wide=1; Domain=com", &origin);
        set("ok=1; Domain=example.com", &origin);
        let other = Url::parse("https://victim.com/").unwrap();
        assert!(jar.cookies(&other).is_none());
        let sibling = Url::parse("https://b.example.com/").unwrap();
        assert_eq!(jar.cookies(&sibling).unwrap(), "ok=1");

        let uk = Url::parse("https://shop.co.uk/").unwrap();
        set("wide=1; Domain=co.uk", &uk);
        assert!(jar
            .cookies(&Url::parse("https://bank.co.uk/").unwrap())
            .is_none());

        let local = Url::parse("http://localhost/").unwrap();
        set("dev=1; Domain=localhost", &local);
        assert_eq!(jar.cookies(&local).unwrap(), "dev=1");
    }

    #[test]
    fn the_bundled_suffix_list_covers_shared_hosting_and_wildcard_rules() {
        assert!(PUBLIC_SUFFIXES.is_some());
        let page = Url::parse("https://mallory.github.io/").unwrap();
        for domain in ["github.io", "co.uk", "pvt.k12.ma.us", "anything.ck", "COM."] {
            assert!(spans_unrelated_sites(domain, &page), "{domain}");
        }
        for domain in [
            "mallory.github.io",
            "example.co.uk",
            "www.ck",
            "example.com",
        ] {
            assert!(!spans_unrelated_sites(domain, &page), "{domain}");
        }
        let apex = Url::parse("https://github.io/").unwrap();
        assert!(!spans_unrelated_sites("github.io", &apex));
        assert!(spans_unrelated_sites("intranet", &page));
    }

    #[test]
    fn netscape_format_loads() {
        let txt = "# Netscape HTTP Cookie File\n\
                   .example.com\tTRUE\t/\tFALSE\t0\tfoo\tbar\n\
                   #HttpOnly_.example.com\tTRUE\t/\tFALSE\t0\thid\tval\n";
        let jar = Jar::new();
        let n = jar.load_netscape(txt.as_bytes()).unwrap();
        assert_eq!(n, 2);
        let url = Url::parse("http://example.com/").unwrap();
        let header = jar.cookies(&url).expect("cookie should match");
        let s = header.to_str().unwrap();
        assert!(s.contains("foo=bar"));
        assert!(s.contains("hid=val"));
    }

    #[test]
    fn secure_cookie_not_sent_over_http() {
        let jar = Jar::new();
        let https = Url::parse("https://example.com/").unwrap();
        let header = HeaderValue::from_static("k=v; Path=/; Domain=example.com; Secure");
        jar.set_cookies(&mut std::iter::once(&header), &https);
        let http = Url::parse("http://example.com/").unwrap();
        assert!(jar.cookies(&http).is_none());
        assert!(jar.cookies(&https).is_some());
    }

    #[test]
    fn host_only_path_and_max_age_follow_rfc6265() {
        let jar = Jar::new();
        let url = Url::parse("https://a.example.com/app/page").unwrap();
        let h1 = HeaderValue::from_static("hostonly=1");
        jar.set_cookies(&mut std::iter::once(&h1), &url);
        assert_eq!(
            jar.cookies(&Url::parse("https://a.example.com/app/other").unwrap())
                .unwrap(),
            "hostonly=1"
        );
        assert!(jar
            .cookies(&Url::parse("https://sub.a.example.com/app/other").unwrap())
            .is_none());
        assert!(jar
            .cookies(&Url::parse("https://a.example.com/app2/other").unwrap())
            .is_none());

        let del = HeaderValue::from_static("hostonly=; Path=/app; Max-Age=0");
        jar.set_cookies(&mut std::iter::once(&del), &url);
        assert!(jar.cookies(&url).is_none());
    }

    #[test]
    fn load_netscape_does_not_hold_lock_while_reading() {
        struct BlockingReader {
            entered: Option<std::sync::mpsc::Sender<()>>,
            release: Option<std::sync::mpsc::Receiver<()>>,
            data: std::io::Cursor<&'static [u8]>,
        }

        impl Read for BlockingReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if let Some(tx) = self.entered.take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = self.release.take() {
                    let _ = rx.recv();
                }
                self.data.read(buf)
            }
        }

        let jar = Arc::new(Jar::new());
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let reader = BlockingReader {
            entered: Some(entered_tx),
            release: Some(release_rx),
            data: std::io::Cursor::new(b".example.com\tTRUE\t/\tFALSE\t0\tloaded\t1\n"),
        };

        let loader_jar = Arc::clone(&jar);
        let loader = std::thread::spawn(move || loader_jar.load_netscape(reader));
        entered_rx.recv().unwrap();

        let url = Url::parse("http://example.com/").unwrap();
        let live = HeaderValue::from_static("live=yes; Path=/; Domain=example.com");
        jar.set_cookies(&mut std::iter::once(&live), &url);
        assert_eq!(jar.cookies(&url).unwrap().to_str().unwrap(), "live=yes");

        release_tx.send(()).unwrap();
        assert_eq!(loader.join().unwrap().unwrap(), 1);
        let merged = jar.cookies(&url).unwrap();
        let merged = merged.to_str().unwrap();
        assert!(merged.contains("live=yes"));
        assert!(merged.contains("loaded=1"));
    }

    #[test]
    fn huge_max_age_and_netscape_expiry_do_not_overflow() {
        let jar = Jar::new();
        let url = Url::parse("https://example.com/").unwrap();
        let header = HeaderValue::from_static("huge=1; Max-Age=9223372036854775807");
        jar.set_cookies(&mut std::iter::once(&header), &url);
        assert_eq!(jar.cookies(&url).unwrap().to_str().unwrap(), "huge=1");

        let netscape = ".example.com\tTRUE\t/\tFALSE\t9223372036854775807\tnet\t2\n";
        let jar2 = Jar::new();
        assert_eq!(jar2.load_netscape(netscape.as_bytes()).unwrap(), 1);
        assert_eq!(jar2.cookies(&url).unwrap().to_str().unwrap(), "net=2");
    }

    #[test]
    fn public_suffix_domain_matching_request_host_stays_host_only() {
        let jar = Jar::new();
        let apex = Url::parse("https://github.io/").unwrap();
        let header = HeaderValue::from_static("sid=secret; Domain=github.io; Path=/");
        jar.set_cookies(&mut std::iter::once(&header), &apex);
        assert_eq!(jar.cookies(&apex).unwrap().to_str().unwrap(), "sid=secret");
        let sub = Url::parse("https://attacker.github.io/").unwrap();
        assert!(jar.cookies(&sub).is_none());

        let local = Url::parse("http://localhost/").unwrap();
        let h_local = HeaderValue::from_static("dev=1; Domain=localhost; Path=/");
        jar.set_cookies(&mut std::iter::once(&h_local), &local);
        assert_eq!(jar.cookies(&local).unwrap().to_str().unwrap(), "dev=1");
        assert!(jar
            .cookies(&Url::parse("http://sub.localhost/").unwrap())
            .is_none());
    }

    #[test]
    fn cookies_are_ordered_longest_path_first() {
        let jar = Jar::new();
        let url = Url::parse("https://example.com/a/b/c").unwrap();
        for raw in ["root=1; Path=/", "deep=3; Path=/a/b", "mid=2; Path=/a"] {
            let header = HeaderValue::from_static(raw);
            jar.set_cookies(&mut std::iter::once(&header), &url);
        }
        assert_eq!(
            jar.cookies(&url).unwrap().to_str().unwrap(),
            "deep=3; mid=2; root=1"
        );
    }
}
