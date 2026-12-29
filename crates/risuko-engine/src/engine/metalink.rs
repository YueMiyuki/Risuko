use super::hasher::{Algo, WholeChecksum};
use std::path::Path;

const LOWEST_PRIORITY: u32 = 999_999;

#[derive(Debug)]
struct RawHash {
    kind: String,
    value: Option<String>,
}

#[derive(Debug)]
struct RawUrl {
    priority: Option<u32>,
    preference: Option<u32>,
    kind: Option<String>,
    value: String,
}

#[derive(Debug)]
struct RawFile {
    name: String,
    urls: Vec<RawUrl>,
    hashes: Vec<RawHash>,
}

#[derive(Debug, Clone)]
pub struct MetalinkFile {
    pub name: String,
    pub uris: Vec<String>,
    pub checksum: Option<WholeChecksum>,
}

fn url_scheme(v: &str) -> String {
    v.split_once(':')
        .map(|(s, _)| s.to_ascii_lowercase())
        .unwrap_or_default()
}

fn is_http_url(v: &str) -> bool {
    matches!(url_scheme(v).as_str(), "http" | "https")
}

fn is_file_transfer_url(v: &str) -> bool {
    matches!(url_scheme(v).as_str(), "ftp" | "ftps" | "sftp")
}

fn keep_fetchable(uris: Vec<String>) -> Vec<String> {
    if uris.iter().any(|u| is_http_url(u)) {
        uris.into_iter().filter(|u| is_http_url(u)).collect()
    } else {
        uris.into_iter()
            .filter(|u| is_file_transfer_url(u))
            .collect()
    }
}

fn xml_unescape(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    raw.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn xml_local_name(tag: &str) -> &str {
    tag.rsplit_once(':').map_or(tag, |(_, name)| name)
}

fn parse_xml_attr(attrs: &str, name: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        if i == key_start {
            i += 1;
            continue;
        }
        let key = &attrs[key_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let quote = bytes[i];
        if quote != b'"' && quote != b'\'' {
            let start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' {
                i += 1;
            }
            if i == start {
                i += 1;
            }
            continue;
        }
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        let val = &attrs[val_start..i];
        if i < bytes.len() {
            i += 1;
        }
        if xml_local_name(key) == name {
            return Some(xml_unescape(val));
        }
    }
    None
}

fn extract_elements<'a>(xml: &'a str, target: &str) -> Vec<(&'a str, &'a str)> {
    let mut out = Vec::new();
    let mut rest = xml;
    // Looking again for an end that is not there would make many open tags quadratic
    let mut has_no_end = false;
    while let Some(open) = rest.find('<') {
        rest = &rest[open + 1..];
        if rest.starts_with("!--") {
            if let Some(end) = rest.find("-->") {
                rest = &rest[end + 3..];
                continue;
            }
            break;
        }
        let Some(close) = rest.find('>') else {
            break;
        };
        let header = rest[..close].trim();
        rest = &rest[close + 1..];
        if header.starts_with('/') || header.starts_with('!') || header.starts_with('?') {
            continue;
        }
        let self_closing = header.ends_with('/');
        let clean = header.trim_end_matches('/').trim();
        let (name, attrs) = match clean.find(char::is_whitespace) {
            Some(idx) => (&clean[..idx], clean[idx..].trim()),
            None => (clean, ""),
        };
        if xml_local_name(name) != target {
            continue;
        }
        if self_closing {
            out.push((attrs, ""));
            continue;
        }
        if has_no_end {
            continue;
        }
        match split_at_end_tag(rest, target) {
            Some((body, after)) => {
                out.push((attrs, body));
                rest = after;
            }
            None => has_no_end = true,
        }
    }
    out
}

fn split_at_end_tag<'a>(xml: &'a str, target: &str) -> Option<(&'a str, &'a str)> {
    let mut scan = xml;
    while let Some(end_open) = scan.find("</") {
        let after = &scan[end_open + 2..];
        let end_close = after.find('>')?;
        if xml_local_name(after[..end_close].trim()) == target {
            let len = xml.len() - scan.len() + end_open;
            return Some((&xml[..len], &after[end_close + 1..]));
        }
        scan = &after[end_close + 1..];
    }
    None
}

fn extract_raw_hashes(section: &str) -> Vec<RawHash> {
    extract_elements(section, "hash")
        .into_iter()
        .filter_map(|(h_attrs, h_body)| {
            let kind = parse_xml_attr(h_attrs, "type")?;
            Some(RawHash {
                kind,
                value: Some(xml_unescape(h_body)),
            })
        })
        .collect()
}

fn extract_raw_urls(section: &str) -> Vec<RawUrl> {
    extract_elements(section, "url")
        .into_iter()
        .filter_map(|(u_attrs, u_body)| {
            let val = xml_unescape(u_body).trim().to_string();
            if val.is_empty() {
                return None;
            }
            Some(RawUrl {
                priority: parse_xml_attr(u_attrs, "priority").and_then(|s| s.trim().parse().ok()),
                preference: parse_xml_attr(u_attrs, "preference")
                    .and_then(|s| s.trim().parse().ok()),
                kind: parse_xml_attr(u_attrs, "type"),
                value: val,
            })
        })
        .collect()
}

fn extract_raw_files(section: &str, v3: bool) -> Vec<RawFile> {
    extract_elements(section, "file")
        .into_iter()
        .map(|(attrs, body)| {
            let name = parse_xml_attr(attrs, "name").unwrap_or_default();
            let (hashes, urls) = if v3 {
                let hashes = extract_elements(body, "verification")
                    .into_iter()
                    .flat_map(|(_, inner)| extract_raw_hashes(inner))
                    .collect();
                let urls = extract_elements(body, "resources")
                    .into_iter()
                    .flat_map(|(_, inner)| extract_raw_urls(inner))
                    .collect();
                (hashes, urls)
            } else {
                (extract_raw_hashes(body), extract_raw_urls(body))
            };
            RawFile { name, urls, hashes }
        })
        .collect()
}

pub fn parse(xml: &str) -> Result<Vec<MetalinkFile>, String> {
    let metalinks = extract_elements(xml, "metalink");
    let Some((root_attrs, root_body)) = metalinks.first() else {
        return Err("metalink parse error: missing <metalink> root".into());
    };
    let is_v3 = parse_xml_attr(root_attrs, "version").is_some_and(|v| v.trim().starts_with('3'))
        || !extract_elements(root_body, "files").is_empty();
    if is_v3 {
        parse_v3(root_body)
    } else {
        parse_v4(root_body)
    }
}

fn parse_v4(body: &str) -> Result<Vec<MetalinkFile>, String> {
    let files: Vec<MetalinkFile> = extract_raw_files(body, false)
        .into_iter()
        .map(|f| {
            let mut urls: Vec<(u32, String)> = f
                .urls
                .into_iter()
                .map(|u| (u.priority.unwrap_or(LOWEST_PRIORITY), u.value))
                .collect();
            urls.sort_by_key(|(p, _)| *p);
            MetalinkFile {
                name: sanitize_name(&f.name),
                uris: keep_fetchable(urls.into_iter().map(|(_, v)| v).collect()),
                checksum: pick_strongest(&f.hashes),
            }
        })
        .filter(|f| !f.uris.is_empty())
        .collect();

    if files.is_empty() {
        return Err("metalink has no downloadable <url> entries".into());
    }
    Ok(files)
}

fn parse_v3(body: &str) -> Result<Vec<MetalinkFile>, String> {
    let files_section = extract_elements(body, "files")
        .into_iter()
        .next()
        .map_or(body, |(_, inner)| inner);
    let files: Vec<MetalinkFile> = extract_raw_files(files_section, true)
        .into_iter()
        .map(|f| {
            let mut urls: Vec<(i64, String)> = f
                .urls
                .into_iter()
                .filter_map(|u| {
                    let typed_http = u.kind.as_deref().is_none_or(|k| {
                        matches!(
                            k.trim().to_ascii_lowercase().as_str(),
                            "http" | "https" | ""
                        )
                    });
                    (typed_http && is_http_url(&u.value))
                        .then_some((-(u.preference.unwrap_or(0) as i64), u.value))
                })
                .collect();
            urls.sort_by_key(|(k, _)| *k);
            MetalinkFile {
                name: sanitize_name(&f.name),
                uris: keep_fetchable(urls.into_iter().map(|(_, v)| v).collect()),
                checksum: pick_strongest(&f.hashes),
            }
        })
        .filter(|f| !f.uris.is_empty())
        .collect();

    if files.is_empty() {
        return Err("metalink v3 has no downloadable <url> entries".into());
    }
    Ok(files)
}

pub fn url_hints_metalink(uri: &str) -> bool {
    let path = uri.split(['?', '#']).next().unwrap_or(uri);
    let last = path.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
    last.ends_with(".meta4") || last.ends_with(".metalink") || last == "metalink"
}

fn sanitize_name(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    crate::engine::util::safe_filename(&base, "download")
}

fn pick_strongest(hashes: &[RawHash]) -> Option<WholeChecksum> {
    fn rank(a: Algo) -> u8 {
        match a {
            Algo::Sha256 => 3,
            Algo::Sha1 => 2,
            Algo::Md5 => 1,
        }
    }
    let mut best: Option<WholeChecksum> = None;
    for h in hashes {
        let Some(algo) = Algo::parse(&h.kind) else {
            continue;
        };
        let Some(hex) = h.value.as_ref().map(|v| v.trim().to_ascii_lowercase()) else {
            continue;
        };
        if hex.len() != algo.hex_len() || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        if best.as_ref().is_none_or(|b| rank(algo) > rank(b.algo)) {
            best = Some(WholeChecksum { algo, hex });
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<metalink xmlns="urn:ietf:params:xml:ns:metalink">
  <file name="../../etc/evil.iso">
    <size>14471447</size>
    <hash type="md5">a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6</hash>
    <hash type="sha-256">e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855</hash>
    <url priority="2">http://b.example/evil.iso</url>
    <url priority="1">http://a.example/evil.iso</url>
    <url>http://c.example/evil.iso</url>
  </file>
  <file name="notes.txt">
    <url>ftp://mirror.example/notes.txt</url>
  </file>
</metalink>"#;

    #[test]
    fn parses_priority_hash_and_name() {
        let files = parse(SAMPLE).unwrap();
        assert_eq!(files.len(), 2);

        let f0 = &files[0];

        assert_eq!(f0.name, "evil.iso");

        assert_eq!(
            f0.uris,
            vec![
                "http://a.example/evil.iso",
                "http://b.example/evil.iso",
                "http://c.example/evil.iso",
            ]
        );
        let c = f0.checksum.as_ref().unwrap();
        assert_eq!(c.algo, Algo::Sha256);

        assert_eq!(files[1].uris, vec!["ftp://mirror.example/notes.txt"]);
        assert!(files[1].checksum.is_none());
    }

    #[test]
    fn rejects_when_no_urls() {
        let xml = r#"<metalink><file name="x"><size>1</size></file></metalink>"#;
        assert!(parse(xml).is_err());
    }

    #[test]
    fn parses_v3_files_resources_and_preference() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<metalink version="3.0" xmlns="http://www.metalinker.org/">
  <files>
    <file name="Fedora.iso">
      <verification>
        <hash type="md5">a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6</hash>
        <hash type="sha256">e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855</hash>
      </verification>
      <resources>
        <url protocol="https" preference="50">https://b/Fedora.iso</url>
        <url protocol="https" preference="100">https://a/Fedora.iso</url>
        <url protocol="ftp">ftp://c/Fedora.iso</url>
      </resources>
    </file>
  </files>
</metalink>"#;
        let files = parse(xml).unwrap();
        assert_eq!(files.len(), 1);
        let f = &files[0];
        assert_eq!(f.name, "Fedora.iso");

        assert_eq!(
            f.uris,
            vec!["https://a/Fedora.iso", "https://b/Fedora.iso",]
        );
        assert_eq!(f.checksum.as_ref().unwrap().algo, Algo::Sha256);
    }

    #[test]
    fn url_hints() {
        assert!(url_hints_metalink("https://x/foo.meta4"));
        assert!(url_hints_metalink("https://x/foo.metalink?a=b"));

        assert!(url_hints_metalink(
            "https://mirrors.fedoraproject.org/metalink?repo=fedora-40&arch=x86_64"
        ));

        assert!(!url_hints_metalink("https://x/metalink.zip"));
        assert!(!url_hints_metalink("https://x/big.iso"));
    }

    #[test]
    fn drops_non_http_mirrors() {
        let v4 = r#"<metalink xmlns="urn:ietf:params:xml:ns:metalink"><file name="a.bin">
            <url priority="1">rsync://h/a.bin</url><url priority="2">ftp://h/a.bin</url>
            <url priority="3">magnet:?xt=urn:btih:abc</url><url priority="4">https://h/a.bin</url>
            </file></metalink>"#;
        let files = parse(v4).unwrap();
        assert_eq!(files[0].uris, vec!["https://h/a.bin".to_string()]);

        let v3 = r#"<metalink version="3.0"><files><file name="a.bin"><resources>
            <url type="bittorrent" preference="100">http://h/a.torrent</url>
            <url type="ftp" preference="90">ftp://h/a.bin</url>
            <url type="http" preference="10">http://h/a.bin</url>
            </resources></file></files></metalink>"#;
        let files = parse(v3).unwrap();
        assert_eq!(files[0].uris, vec!["http://h/a.bin".to_string()]);
    }

    #[test]
    fn malformed_xml_attributes_terminate_cleanly() {
        for xml in [
            "<metalink / >",
            "<metalink><file a/b></file></metalink>",
            "<metalink xmlns=http://example.com></metalink>",
        ] {
            assert!(parse(xml).is_err(), "{xml}");
        }
        assert_eq!(
            parse_xml_attr(r#"a/b name="ok.bin""#, "name").as_deref(),
            Some("ok.bin")
        );
        assert_eq!(
            parse_xml_attr(r#"xmlns=http://example.com version="3.0""#, "version").as_deref(),
            Some("3.0")
        );
        assert_eq!(parse_xml_attr("/ = /", "name"), None);
    }

    #[test]
    fn v3_ignores_publisher_url_and_unscoped_hashes() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<metalink version="3.0" xmlns="http://www.metalinker.org/">
  <files>
    <file name="distro.iso">
      <publisher>
        <name>Distro Project</name>
        <url>https://publisher.example/</url>
      </publisher>
      <hash type="sha256">ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff</hash>
      <verification>
        <hash type="sha256">e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855</hash>
      </verification>
      <resources>
        <url type="https" preference="100">https://mirror.example/distro.iso</url>
      </resources>
    </file>
  </files>
</metalink>"#;
        let files = parse(xml).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].uris, vec!["https://mirror.example/distro.iso"]);
        assert_eq!(
            files[0].checksum.as_ref().unwrap().hex,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
