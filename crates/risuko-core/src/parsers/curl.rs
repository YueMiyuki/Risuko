use std::collections::HashMap;

use base64::Engine as _;
use risuko_http::Url;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CurlHeaders {
    pub cookie: Option<String>,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    pub authorization: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedCurlCommand {
    pub uri: String,
    pub out: Option<String>,
    pub proxy: Option<String>,
    pub headers: CurlHeaders,
}

const VALUE_SHORT_OPTIONS: &str = "AbcCdDeEFHKmoPQrtTuUwxXyYz";

fn is_value_long_option(name: &str) -> bool {
    matches!(
        name,
        "abstract-unix-socket"
            | "aws-sigv4"
            | "cacert"
            | "capath"
            | "cert"
            | "cert-type"
            | "ciphers"
            | "config"
            | "connect-timeout"
            | "connect-to"
            | "continue-at"
            | "cookie"
            | "cookie-jar"
            | "data"
            | "data-ascii"
            | "data-binary"
            | "data-raw"
            | "data-urlencode"
            | "dns-servers"
            | "doh-url"
            | "dump-header"
            | "form"
            | "form-string"
            | "ftp-port"
            | "header"
            | "interface"
            | "json"
            | "key"
            | "key-type"
            | "limit-rate"
            | "local-port"
            | "max-filesize"
            | "max-redirs"
            | "max-time"
            | "noproxy"
            | "oauth2-bearer"
            | "output"
            | "output-dir"
            | "pass"
            | "pinnedpubkey"
            | "preproxy"
            | "proto"
            | "proto-default"
            | "proto-redir"
            | "proxy"
            | "proxy-header"
            | "proxy-user"
            | "quote"
            | "range"
            | "referer"
            | "request"
            | "resolve"
            | "retry"
            | "retry-delay"
            | "retry-max-time"
            | "socks4"
            | "socks4a"
            | "socks5"
            | "socks5-hostname"
            | "speed-limit"
            | "speed-time"
            | "time-cond"
            | "tls-max"
            | "unix-socket"
            | "upload-file"
            | "url"
            | "user"
            | "user-agent"
            | "write-out"
    )
}

fn short_to_long(flag: char) -> &'static str {
    match flag {
        'A' => "user-agent",
        'b' => "cookie",
        'e' => "referer",
        'H' => "header",
        'o' => "output",
        'u' => "user",
        'x' => "proxy",
        _ => "",
    }
}

pub fn is_curl_command(line: &str) -> bool {
    let trimmed = line.trim_start();
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("curl.exe") {
        rest.chars().next().is_some_and(char::is_whitespace)
    } else if let Some(rest) = lower.strip_prefix("curl") {
        rest.chars().next().is_some_and(char::is_whitespace)
    } else {
        false
    }
}

fn is_cmd_format(text: &str) -> bool {
    text.contains("^\"")
}

pub fn join_curl_lines(text: &str) -> String {
    let has_curl_line = text.lines().any(is_curl_command);
    if !has_curl_line {
        return text.to_string();
    }
    let joined = text
        .replace("\\\r\n", " ")
        .replace("\\\r", " ")
        .replace("\\\n", " ");
    if is_cmd_format(&joined) {
        joined.replace("^\r\n", " ").replace("^\n", " ")
    } else {
        joined
    }
}

fn unescape_cmd(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut chars = command.chars();
    while let Some(ch) = chars.next() {
        if ch == '^' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn read_ansi_c(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut i = start;
    while i < chars.len() && chars[i] != '\'' {
        if chars[i] != '\\' || i + 1 >= chars.len() {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let next = chars[i + 1];
        if next == 'x' || next == 'u' {
            let max_digits = if next == 'x' { 2 } else { 4 };
            let mut hex = String::new();
            let mut j = i + 2;
            while j < chars.len() && hex.len() < max_digits && chars[j].is_ascii_hexdigit() {
                hex.push(chars[j]);
                j += 1;
            }
            if !hex.is_empty() {
                if let Ok(code) = u32::from_str_radix(&hex, 16) {
                    if let Some(c) = char::from_u32(code) {
                        out.push(c);
                        i = j;
                        continue;
                    }
                }
            }
        }
        let mapped = match next {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'a' => '\x07',
            'b' => '\x08',
            'f' => '\x0c',
            'v' => '\x0b',
            'e' => '\x1b',
            other => other,
        };
        out.push(mapped);
        i += 2;
    }
    if i >= chars.len() {
        return None;
    }
    Some((out, i + 1))
}

fn tokenize(command: &str) -> Option<Vec<String>> {
    let normalized = if is_cmd_format(command) {
        unescape_cmd(command)
    } else {
        command.to_string()
    };
    let chars: Vec<char> = normalized.chars().collect();
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut open = false;
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            if open {
                tokens.push(std::mem::take(&mut current));
                open = false;
            }
            i += 1;
        } else if ch == '\'' {
            let mut end = i + 1;
            while end < chars.len() && chars[end] != '\'' {
                end += 1;
            }
            if end >= chars.len() {
                return None;
            }
            for c in &chars[i + 1..end] {
                current.push(*c);
            }
            open = true;
            i = end + 1;
        } else if ch == '$' && i + 1 < chars.len() && chars[i + 1] == '\'' {
            let (text, next) = read_ansi_c(&chars, i + 2)?;
            current.push_str(&text);
            open = true;
            i = next;
        } else if ch == '"' {
            i += 1;
            let mut closed = false;
            while i < chars.len() {
                if chars[i] == '"' {
                    closed = true;
                    i += 1;
                    break;
                }
                if chars[i] == '\\'
                    && i + 1 < chars.len()
                    && matches!(chars[i + 1], '"' | '\\' | '$' | '`')
                {
                    current.push(chars[i + 1]);
                    i += 2;
                } else {
                    current.push(chars[i]);
                    i += 1;
                }
            }
            if !closed {
                return None;
            }
            open = true;
        } else if ch == '\\' && i + 1 < chars.len() {
            current.push(chars[i + 1]);
            open = true;
            i += 2;
        } else {
            current.push(ch);
            open = true;
            i += 1;
        }
    }
    if open {
        tokens.push(current);
    }
    Some(tokens)
}

fn collect_options(tokens: &[String]) -> (Vec<String>, HashMap<String, Vec<String>>) {
    let mut positional = Vec::new();
    let mut options: HashMap<String, Vec<String>> = HashMap::new();
    let mut i = 0;
    while i < tokens.len() {
        let token = &tokens[i];
        if let Some(rest) = token.strip_prefix("--") {
            if !rest.is_empty() {
                let (name, attached) = match rest.split_once('=') {
                    Some((n, v)) => (n, Some(v)),
                    None => (rest, None),
                };
                if is_value_long_option(name) {
                    if let Some(v) = attached {
                        options
                            .entry(name.to_string())
                            .or_default()
                            .push(v.to_string());
                    } else if i + 1 < tokens.len() {
                        i += 1;
                        options
                            .entry(name.to_string())
                            .or_default()
                            .push(tokens[i].clone());
                    }
                }
            }
        } else if token.starts_with('-') && token.len() > 1 {
            let chars: Vec<char> = token.chars().collect();
            let mut j = 1;
            while j < chars.len() {
                let flag = chars[j];
                if VALUE_SHORT_OPTIONS.contains(flag) {
                    let attached: String = chars[j + 1..].iter().collect();
                    let val = if !attached.is_empty() {
                        attached
                    } else if i + 1 < tokens.len() {
                        i += 1;
                        tokens[i].clone()
                    } else {
                        String::new()
                    };
                    let mapped = short_to_long(flag);
                    let key = if mapped.is_empty() {
                        flag.to_string()
                    } else {
                        mapped.to_string()
                    };
                    options.entry(key).or_default().push(val);
                    break;
                }
                j += 1;
            }
        } else {
            positional.push(token.clone());
        }
        i += 1;
    }
    (positional, options)
}

fn has_scheme(s: &str) -> bool {
    let Some((scheme, _)) = s.split_once("://") else {
        return false;
    };
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
}

fn resolve_uri(positional: &[String], explicit: Option<&str>) -> Option<String> {
    let candidate = explicit
        .or_else(|| {
            positional
                .iter()
                .find(|v| has_scheme(v))
                .map(String::as_str)
        })
        .or_else(|| positional.first().map(String::as_str))?;
    let uri = if has_scheme(candidate) {
        candidate.to_string()
    } else if !candidate.is_empty() {
        format!("http://{candidate}")
    } else {
        return None;
    };
    let parsed = Url::parse(&uri).ok()?;
    if !matches!(parsed.scheme(), "http" | "https" | "ftp" | "ftps" | "sftp") {
        return None;
    }
    Some(uri)
}

pub fn parse_curl_command(line: &str) -> Option<ParsedCurlCommand> {
    if !is_curl_command(line) {
        return None;
    }
    let joined = join_curl_lines(line);
    let tokens = tokenize(joined.trim())?;
    if tokens.len() < 2 {
        return None;
    }
    let (positional, options) = collect_options(&tokens[1..]);
    let explicit = options
        .get("url")
        .and_then(|v| v.first())
        .map(String::as_str);
    let uri = resolve_uri(&positional, explicit)?;

    let mut headers = CurlHeaders::default();
    let mut cookies = Vec::new();
    if let Some(hdrs) = options.get("header") {
        for header in hdrs {
            if let Some((name, value)) = header.split_once(':') {
                let name = name.trim().to_ascii_lowercase();
                let value = value.trim();
                if value.is_empty() {
                    continue;
                }
                match name.as_str() {
                    "cookie" => cookies.push(value.to_string()),
                    "referer" => headers.referer = Some(value.to_string()),
                    "user-agent" => headers.user_agent = Some(value.to_string()),
                    "authorization" => headers.authorization = Some(value.to_string()),
                    _ => {}
                }
            }
        }
    }
    if let Some(cookie_opts) = options.get("cookie") {
        for cookie in cookie_opts {
            if cookie.contains('=') {
                cookies.push(cookie.trim().to_string());
            }
        }
    }
    if !cookies.is_empty() {
        headers.cookie = Some(cookies.join("; "));
    }
    if let Some(ua) = options.get("user-agent").and_then(|v| v.last()) {
        if !ua.is_empty() {
            headers.user_agent = Some(ua.clone());
        }
    }
    if let Some(referer) = options.get("referer").and_then(|v| v.last()) {
        let cleaned = referer.strip_suffix(";auto").unwrap_or(referer);
        if !cleaned.is_empty() {
            headers.referer = Some(cleaned.to_string());
        }
    }
    if headers.authorization.is_none() {
        if let Some(bearer) = options.get("oauth2-bearer").and_then(|v| v.last()) {
            if !bearer.is_empty() {
                headers.authorization = Some(format!("Bearer {bearer}"));
            }
        } else if let Some(user) = options.get("user").and_then(|v| v.last()) {
            let lower = uri.to_ascii_lowercase();
            if !user.is_empty() && (lower.starts_with("http:") || lower.starts_with("https:")) {
                let encoded = base64::engine::general_purpose::STANDARD.encode(user.as_bytes());
                headers.authorization = Some(format!("Basic {encoded}"));
            }
        }
    }

    let out = options
        .get("output")
        .and_then(|v| v.last())
        .filter(|o| !o.is_empty() && !o.contains('/') && !o.contains('\\') && o.as_str() != "-")
        .cloned();
    let proxy = options
        .get("proxy")
        .and_then(|v| v.last())
        .filter(|p| !p.trim().is_empty())
        .cloned();

    Some(ParsedCurlCommand {
        uri,
        out,
        proxy,
        headers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_browser_copied_curl_with_headers_and_ansi_c() {
        let cmd = r#"curl 'https://example.com/file.zip' \
  -H 'User-Agent: TestBot/1.0' \
  -H 'Referer: https://example.com/page' \
  -b $'sid=123; tok=\x41\x42' \
  -o 'archive.zip'"#;
        let parsed = parse_curl_command(cmd).unwrap();
        assert_eq!(parsed.uri, "https://example.com/file.zip");
        assert_eq!(parsed.out.as_deref(), Some("archive.zip"));
        assert_eq!(parsed.headers.user_agent.as_deref(), Some("TestBot/1.0"));
        assert_eq!(
            parsed.headers.referer.as_deref(),
            Some("https://example.com/page")
        );
        assert_eq!(parsed.headers.cookie.as_deref(), Some("sid=123; tok=AB"));
    }

    #[test]
    fn parses_basic_auth_and_cmd_format() {
        let cmd = "curl ^\"https://cdn.example.com/a.bin^\" -u alice:secret";
        let parsed = parse_curl_command(cmd).unwrap();
        assert_eq!(parsed.uri, "https://cdn.example.com/a.bin");
        assert_eq!(
            parsed.headers.authorization.as_deref(),
            Some("Basic YWxpY2U6c2VjcmV0")
        );
    }
}
