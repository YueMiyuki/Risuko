// Links pasted into one line. An ed2k file name may hold spaces
fn starts_with_uri_scheme(s: &str) -> bool {
    const SCHEMES: &[&str] = &[
        "ed2k://",
        "slsk://",
        "http://",
        "https://",
        "ftp://",
        "ftps://",
        "sftp://",
        "magnet:",
        "thunder://",
        "qqdl://",
        "flashget://",
        "adc://",
        "adcs://",
        "dchub://",
        "nmdc://",
        "gnutella:",
        "gnet:",
        "g2:",
        "nzb://",
        "risuko://",
    ];
    SCHEMES.iter().any(|scheme| {
        s.get(..scheme.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(scheme))
    })
}

fn next_uri_boundary(line: &str) -> usize {
    let mut prev_ws = false;
    for (idx, ch) in line.char_indices() {
        if ch.is_whitespace() {
            prev_ws = true;
        } else if prev_ws {
            if starts_with_uri_scheme(&line[idx..]) {
                return idx;
            }
            prev_ws = false;
        }
    }
    line.len()
}

fn is_complete_ed2k_record(candidate: &str) -> bool {
    let Some(body) = candidate
        .get(..13)
        .is_some_and(|p| p.eq_ignore_ascii_case("ed2k://|file|"))
        .then(|| candidate[13..].strip_suffix("|/"))
        .flatten()
    else {
        return false;
    };
    let mut parts = body.split('|');
    let (Some(_name), Some(size), Some(hash)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    size.parse::<u64>().is_ok() && hash.len() == 32 && hash.chars().all(|c| c.is_ascii_hexdigit())
}

fn consume_ed2k_sources(line: &str, mut end: usize, limit: usize) -> usize {
    while line[end..limit]
        .get(..9)
        .is_some_and(|p| p.eq_ignore_ascii_case("|sources,"))
    {
        let tail = &line[end + 9..limit];
        let seg_end = tail.find(char::is_whitespace).unwrap_or(tail.len());
        end += 9 + tail[..seg_end].find("|/").map_or(seg_end, |idx| idx + 2);
    }
    end
}

fn ed2k_token_len(rest: &str) -> usize {
    let line_end = rest.find(['\r', '\n']).unwrap_or(rest.len());
    let line = &rest[..line_end];
    if let Some(first_end) = line.find("|/") {
        if is_complete_ed2k_record(&line[..first_end + 2]) {
            return consume_ed2k_sources(line, first_end + 2, line.len());
        }
    }
    let limit = next_uri_boundary(line);
    match line[..limit].find("|/") {
        Some(first_end) => consume_ed2k_sources(line, first_end + 2, limit),
        None => limit,
    }
}

pub(super) fn split_links(raw: &str) -> Vec<String> {
    let mut uris = Vec::new();
    let mut rest = raw.trim_start();
    while !rest.is_empty() {
        let len = if rest
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("ed2k://"))
        {
            ed2k_token_len(rest)
        } else {
            rest.find(char::is_whitespace).unwrap_or(rest.len())
        };
        let token = rest[..len].trim();
        if !token.is_empty() {
            uris.push(token.to_owned());
        }
        rest = rest[len..].trim_start();
    }
    uris
}

#[cfg(test)]
mod tests {
    use super::split_links;

    #[test]
    fn links_split_at_spaces_but_ed2k_names_keep_theirs() {
        let ed2k = "ed2k://|file|My File Name.zip|12345|0123456789abcdef0123456789abcdef|/";
        let ed2k_sources = "ed2k://|file|My Video.avi|14997504|965c013e991ee246d63d45ea71954c4d|/|sources,202.89.123.6:4662|/";
        let input =
            format!("{ed2k} {ed2k_sources} https://example.com/a.zip\nhttps://example.com/b.iso");
        let parsed = split_links(&input);
        assert_eq!(
            parsed,
            vec![
                ed2k.to_string(),
                ed2k_sources.to_string(),
                "https://example.com/a.zip".to_string(),
                "https://example.com/b.iso".to_string(),
            ]
        );
        let rejoined = parsed.join(" ");
        assert_eq!(split_links(&rejoined), parsed);
        let with_broken_line = format!("ed2k://|file|incomplete\n{ed2k}");
        assert_eq!(
            split_links(&with_broken_line),
            vec!["ed2k://|file|incomplete".to_string(), ed2k.to_string()]
        );
        let space_joined_failed = "ed2k://|file|bad1 ed2k://|file|bad2";
        assert_eq!(
            split_links(space_joined_failed),
            vec![
                "ed2k://|file|bad1".to_string(),
                "ed2k://|file|bad2".to_string(),
            ]
        );
        let scheme_word_in_name =
            "ed2k://|file|Guide magnet: links.zip|123|0123456789abcdef0123456789abcdef|/";
        assert_eq!(
            split_links(&format!("{scheme_word_in_name} https://example.com/c.zip")),
            vec![
                scheme_word_in_name.to_string(),
                "https://example.com/c.zip".to_string(),
            ]
        );
        assert_eq!(
            split_links("ed2k://|file|bad adc://hub.example:411/file"),
            vec![
                "ed2k://|file|bad".to_string(),
                "adc://hub.example:411/file".to_string(),
            ]
        );
    }
}
