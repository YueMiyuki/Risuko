use std::io::{BufRead, BufReader, Read};
use std::sync::{Arc, LazyLock, Mutex};

use http::HeaderValue;
use publicsuffix::Psl;
use url::Url;

pub struct Jar {
    inner: Mutex<cookie_store::CookieStore>,
}

impl Default for Jar {
    fn default() -> Self {
        Self {
            inner: Mutex::new(cookie_store::CookieStore::default()),
        }
    }
}

impl Jar {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load_netscape<R: Read>(&self, reader: R) -> std::io::Result<usize> {
        let mut count = 0usize;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let mut buf = BufReader::new(reader);
        let mut line = String::new();
        let mut url_str = String::with_capacity(128);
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
                            let expires_epoch: Option<i64> =
                                if expires_raw.is_empty() || expires_raw == "0" {
                                    None
                                } else {
                                    match expires_raw.parse::<i64>() {
                                        Ok(v) if v <= now => {
                                            expired = true;
                                            None
                                        }
                                        Ok(v) => Some(v),
                                        Err(_) => None,
                                    }
                                };
                            if !expired {
                                let bare_domain = domain_field.trim_start_matches('.');
                                url_str.clear();
                                url_str.push_str(if secure { "https://" } else { "http://" });
                                url_str.push_str(bare_domain);
                                url_str.push_str(path);
                                if let Ok(url) = Url::parse(&url_str) {
                                    let mut builder =
                                        cookie::Cookie::build((name, value)).path(path);
                                    if include_subdomains {
                                        builder = builder.domain(bare_domain);
                                    }
                                    if secure {
                                        builder = builder.secure(true);
                                    }
                                    if let Some(epoch) = expires_epoch {
                                        builder = builder.expires(
                                            cookie::time::OffsetDateTime::from_unix_timestamp(
                                                epoch,
                                            )
                                            .ok(),
                                        );
                                    }
                                    let built = builder.build();
                                    if let Ok(mut store) = self.inner.lock() {
                                        let _ = store.insert_raw(&built, &url);
                                    }
                                    count += 1;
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
        Ok(count)
    }

    pub fn set_cookies(&self, cookies: &mut dyn Iterator<Item = &HeaderValue>, url: &Url) {
        let Ok(mut store) = self.inner.lock() else {
            return;
        };
        for hv in cookies {
            let Ok(s) = hv.to_str() else { continue };
            let Ok(parsed) = cookie::Cookie::parse(s) else {
                continue;
            };
            if parsed
                .domain()
                .is_some_and(|domain| spans_unrelated_sites(domain, url))
            {
                continue;
            }
            let _ = store.insert_raw(&parsed, url);
        }
    }

    pub fn cookies(&self, url: &Url) -> Option<HeaderValue> {
        let store = self.inner.lock().ok()?;
        let mut s = String::new();
        for c in store.matches(url) {
            if !s.is_empty() {
                s.push_str("; ");
            }
            s.push_str(c.name());
            s.push('=');
            s.push_str(c.value());
        }
        if s.is_empty() {
            return None;
        }
        HeaderValue::from_str(&s).ok()
    }
}

static PUBLIC_SUFFIXES: LazyLock<Option<publicsuffix::List>> =
    LazyLock::new(|| include_str!("../data/public_suffix_list.dat").parse().ok());

fn spans_unrelated_sites(domain: &str, url: &Url) -> bool {
    let domain = domain.trim_matches('.').to_ascii_lowercase();
    if url
        .host_str()
        .is_some_and(|host| host.eq_ignore_ascii_case(&domain))
    {
        return false;
    }
    if !domain.contains('.') {
        return true;
    }
    PUBLIC_SUFFIXES.as_ref().is_some_and(|list| {
        list.suffix(domain.as_bytes())
            .is_some_and(|suffix| suffix.is_known() && suffix.as_bytes() == domain.as_bytes())
    })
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
}
