use std::collections::HashSet;
use std::io::Read;
use std::sync::LazyLock;

use url::Host;

// The public suffix list with its `*.` and `!` marks, non-ASCII rules in punycode
static RULES: LazyLock<HashSet<Box<str>>> = LazyLock::new(|| {
    let compressed = include_bytes!(concat!(env!("OUT_DIR"), "/psl.bin"));
    let mut list = String::new();
    if let Err(error) = flate2::read::ZlibDecoder::new(&compressed[..]).read_to_string(&mut list) {
        tracing::warn!("could not read the public suffix list: {error}");
    }
    list.lines().filter_map(normalize).collect()
});

fn normalize(rule: &str) -> Option<Box<str>> {
    let (mark, name) = ["*.", "!"]
        .iter()
        .find_map(|mark| rule.strip_prefix(mark).map(|name| (*mark, name)))
        .unwrap_or(("", rule));
    let name = name.trim_matches('.');
    if name.is_empty() {
        return None;
    }
    let name = if name.is_ascii() {
        name.to_ascii_lowercase()
    } else {
        match Host::parse(name).ok()? {
            Host::Domain(domain) => domain,
            _ => return None,
        }
    };
    Some(format!("{mark}{name}").into_boxed_str())
}

fn is_public_suffix(domain: &str) -> bool {
    let has = |rule: String| RULES.contains(rule.as_str());
    !has(format!("!{domain}"))
        && (RULES.contains(domain)
            || domain
                .split_once('.')
                .is_some_and(|(_, parent)| has(format!("*.{parent}"))))
}

// Whether a Domain attribute naming `domain` must not reach beyond that very host
pub(super) fn is_host_only(domain: &str) -> bool {
    let domain = domain.trim_matches('.').to_ascii_lowercase();
    !domain.contains('.') || domain.parse::<std::net::IpAddr>().is_ok() || is_public_suffix(&domain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bundled_list_covers_shared_hosting_wildcard_and_exception_rules() {
        for domain in [
            "github.io",
            "co.uk",
            "pvt.k12.ma.us",
            "anything.ck",
            "COM.",
            "intranet",
        ] {
            assert!(is_host_only(domain), "{domain}");
        }
        for domain in [
            "mallory.github.io",
            "example.co.uk",
            "www.ck",
            "example.com",
        ] {
            assert!(!is_host_only(domain), "{domain}");
        }
    }
}
