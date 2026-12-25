pub(super) fn is_cmd_format(text: &str) -> bool {
    text.contains("^\"")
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

pub(super) fn tokenize(command: &str) -> Option<Vec<String>> {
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
