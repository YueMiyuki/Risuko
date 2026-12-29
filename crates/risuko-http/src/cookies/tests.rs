use std::io::Read;
use std::sync::Arc;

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

#[test]
fn an_empty_or_non_ascii_value_does_not_cost_the_cookie() {
    let jar = Jar::new();
    let file = ".example.com\tTRUE\t/\tFALSE\t0\tblank\t\r\n.example.com\tTRUE\t/\tFALSE\t0\tname\tcaf\u{e9}\n";
    assert_eq!(jar.load_netscape(file.as_bytes()).unwrap(), 2);
    let url = Url::parse("http://example.com/").unwrap();
    assert_eq!(
        jar.cookies(&url).unwrap().as_bytes(),
        "blank=; name=caf\u{e9}".as_bytes()
    );
}
