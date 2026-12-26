pub(super) enum Token<'a> {
    Open(&'a str, Vec<(&'a str, String)>),
    Text(String),
    Close,
}

pub(super) struct Xml<'a> {
    rest: &'a str,
    open: Vec<&'a str>,
    closes_itself: bool,
}

fn local_name(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

fn unescape(raw: &str) -> Result<String, String> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let (entity, after) = rest[start + 1..]
            .split_once(';')
            .ok_or("unterminated XML entity")?;
        let ch = match entity {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => match entity.strip_prefix('#') {
                Some(number) => match number.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => number.parse().ok(),
                }
                .and_then(char::from_u32),
                None => None,
            },
        };
        out.push(ch.ok_or_else(|| format!("unsupported XML entity &{entity};"))?);
        rest = after;
    }
    out.push_str(rest);
    Ok(out)
}

// A DOCTYPE may quote a ">" or hold one inside its internal subset
fn declaration_length(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut quote = None;
    for (at, byte) in text.bytes().enumerate() {
        match (quote, byte) {
            (Some(open), _) if byte == open => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(byte),
            (None, b'[') => depth += 1,
            (None, b']') => depth = depth.saturating_sub(1),
            (None, b'>') if depth == 0 => return Some(at + 1),
            _ => {}
        }
    }
    None
}

impl<'a> Xml<'a> {
    pub(super) fn new(input: &'a str) -> Self {
        Self {
            rest: input.strip_prefix('\u{feff}').unwrap_or(input),
            open: Vec::new(),
            closes_itself: false,
        }
    }

    pub(super) fn next(&mut self) -> Result<Option<Token<'a>>, String> {
        if std::mem::take(&mut self.closes_itself) {
            return Ok(Some(Token::Close));
        }
        loop {
            let rest = self.rest;
            if rest.is_empty() {
                return match self.open.pop() {
                    Some(name) => Err(format!("unclosed XML tag <{name}>")),
                    None => Ok(None),
                };
            }
            if !rest.starts_with('<') {
                let end = rest.find('<').unwrap_or(rest.len());
                self.rest = &rest[end..];
                return Ok(Some(Token::Text(unescape(&rest[..end])?)));
            }
            if let Some(body) = rest.strip_prefix("<![CDATA[") {
                let (text, after) = body.split_once("]]>").ok_or("unterminated CDATA section")?;
                self.rest = after;
                return Ok(Some(Token::Text(text.to_string())));
            }
            if let Some(body) = rest.strip_prefix("<!--") {
                self.rest = body.split_once("-->").ok_or("unterminated XML comment")?.1;
            } else if let Some(body) = rest.strip_prefix("<?") {
                let parts = body.split_once("?>");
                self.rest = parts.ok_or("unterminated XML processing instruction")?.1;
            } else if rest.starts_with("<!") {
                let length = declaration_length(rest).ok_or("unterminated XML declaration")?;
                self.rest = &rest[length..];
            } else if let Some(body) = rest.strip_prefix("</") {
                let (name, after) = body.split_once('>').ok_or("unterminated closing tag")?;
                let name = local_name(name.trim());
                if self.open.pop() != Some(name) {
                    return Err(format!("mismatched closing tag </{name}>"));
                }
                self.rest = after;
                return Ok(Some(Token::Close));
            } else {
                return self.element(&rest[1..]).map(Some);
            }
        }
    }

    fn element(&mut self, body: &'a str) -> Result<Token<'a>, String> {
        let name_end = |c: char| c.is_ascii_whitespace() || c == '>' || c == '/';
        let end = body.find(name_end).ok_or("unterminated tag")?;
        if end == 0 {
            return Err("empty XML tag name".into());
        }
        let name = local_name(&body[..end]);
        let mut rest = &body[end..];
        let mut attributes = Vec::new();
        loop {
            rest = rest.trim_start();
            if let Some(after) = rest.strip_prefix('>') {
                self.open.push(name);
                self.rest = after;
                break;
            }
            if let Some(after) = rest.strip_prefix("/>") {
                self.closes_itself = true;
                self.rest = after;
                break;
            }
            let (key, value) = rest
                .split_once('=')
                .ok_or_else(|| format!("unterminated tag <{name}>"))?;
            let key = key.trim_end();
            if key.is_empty() || key.contains(name_end) {
                return Err(format!("invalid attribute in <{name}>"));
            }
            let value = value.trim_start();
            let quote = value
                .chars()
                .next()
                .filter(|c| matches!(c, '"' | '\''))
                .ok_or_else(|| format!("unquoted attribute value for {key}"))?;
            let (value, after) = value[1..]
                .split_once(quote)
                .ok_or_else(|| format!("unterminated attribute value for {key}"))?;
            attributes.push((local_name(key), unescape(value)?));
            rest = after;
        }
        Ok(Token::Open(name, attributes))
    }
}
