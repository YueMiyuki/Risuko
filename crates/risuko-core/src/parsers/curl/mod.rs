mod options;
mod words;

use base64::Engine as _;
use risuko_http::Url;
use serde::{Deserialize, Serialize};

use options::collect_options;
use words::{is_cmd_format, tokenize};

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

pub fn join_curl_lines(text: &str) -> String {
    let joined = text
        .replace("\\\r\n", " ")
        .replace("\\\r", " ")
        .replace("\\\n", " ");
    if text.lines().any(is_curl_command) && is_cmd_format(&joined) {
        joined.replace("^\r\n", " ").replace("^\n", " ")
    } else {
        joined
    }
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
