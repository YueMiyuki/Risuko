pub fn normalize_level(value: &str) -> Option<&'static str> {
    let value = value
        .trim()
        .trim_matches(|c: char| !c.is_ascii_alphabetic());
    const LEVELS: [(&str, &str); 8] = [
        ("trace", "trace"),
        ("debug", "debug"),
        ("info", "info"),
        ("warn", "warn"),
        ("warning", "warn"),
        ("error", "error"),
        ("err", "error"),
        ("unknown", "unknown"),
    ];
    LEVELS
        .iter()
        .find(|(name, _)| value.eq_ignore_ascii_case(name))
        .map(|(_, level)| *level)
}

pub fn scan_log_line(raw: &str) -> (Option<&str>, &'static str, Option<usize>) {
    let mut timestamp = None;
    let mut level = "unknown";
    let mut level_end = None;
    let mut tokens = raw.split_whitespace();
    let first = tokens.next();
    if first.is_some_and(|value| {
        value.len() >= 10
            && value.as_bytes().get(4) == Some(&b'-')
            && value.as_bytes().get(7) == Some(&b'-')
    }) {
        timestamp = first;
    }

    let level_token = if timestamp.is_some() {
        tokens.next()
    } else {
        first
    };
    if let Some(token) = level_token {
        if let Some(parsed) = normalize_level(token) {
            level = parsed;
            let start = token.as_ptr() as usize - raw.as_ptr() as usize;
            level_end = Some(start + token.len());
        }
    }
    (timestamp, level, level_end)
}

pub fn parse_log_line(raw: &str) -> (Option<String>, String, String) {
    let (timestamp, level, level_end) = scan_log_line(raw);
    let message = level_end
        .and_then(|end| raw.get(end..))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(raw)
        .to_string();
    (timestamp.map(str::to_string), level.to_string(), message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tracing_subscriber_double_spaced_lines_and_unknown() {
        let (ts, lvl, msg) =
            parse_log_line("2026-12-07T10:00:00.123Z  INFO risuko: no error found");
        assert_eq!(ts.as_deref(), Some("2026-12-07T10:00:00.123Z"));
        assert_eq!(lvl, "info");
        assert_eq!(msg, "risuko: no error found");

        let (ts2, lvl2, msg2) = parse_log_line("2026-12-07T10:00:01Z  WARN retrying");
        assert_eq!(ts2.as_deref(), Some("2026-12-07T10:00:01Z"));
        assert_eq!(lvl2, "warn");
        assert_eq!(msg2, "retrying");

        let (ts3, lvl3, msg3) = parse_log_line("plain continuation line with error word");
        assert_eq!(ts3, None);
        assert_eq!(lvl3, "unknown");
        assert_eq!(msg3, "plain continuation line with error word");
    }
}
