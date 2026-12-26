pub(super) fn elements<'a>(xml: &'a str, name: &'a str) -> impl Iterator<Item = &'a str> {
    let local = |tag: &'a str| tag.rsplit_once(':').map_or(tag, |(_, local)| local);
    let mut rest = xml;
    std::iter::from_fn(move || loop {
        rest = &rest[rest.find('<')? + 1..];
        let close = rest.find('>')?;
        let tag = rest[..close].trim();
        rest = &rest[close + 1..];
        if tag.starts_with(['/', '!', '?']) {
            continue;
        }
        let is_empty = tag.ends_with('/');
        let found = tag.trim_end_matches('/').split_whitespace().next();
        if local(found.unwrap_or_default()) != name {
            continue;
        }
        if is_empty {
            return Some("");
        }
        let mut from = 0;
        while let Some(start) = rest[from..].find("</").map(|at| from + at) {
            let end = start + rest[start..].find('>')?;
            if local(rest[start + 2..end].trim()) == name {
                let inner = rest[..start].trim();
                rest = &rest[end + 1..];
                return Some(inner);
            }
            from = end + 1;
        }
        // Nothing later can be closed either, and looking again per tag takes quadratic time
        return None;
    })
}

pub(super) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(super) fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}
