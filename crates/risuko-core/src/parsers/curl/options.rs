use std::collections::HashMap;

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

pub(super) fn collect_options(tokens: &[String]) -> (Vec<String>, HashMap<String, Vec<String>>) {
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
