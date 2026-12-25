use risuko_util::{is_invisible_format_char, is_windows_device_name};

pub(crate) const MAX_COMPONENT: usize = 120;
// Leaves room below the 255 byte limit for numbering and the partial file suffix
pub(crate) const MAX_COMPONENT_BYTES: usize = 200;

pub fn sanitize_component(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control()
                || is_invisible_format_char(c)
                || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_end_matches(['.', ' ']);
    if matches!(cleaned, "" | "." | "..") {
        return "_".into();
    }
    let capped = cap_length(&cap_by(cleaned, MAX_COMPONENT, |_| 1), MAX_COMPONENT_BYTES);
    if is_windows_device_name(&capped) {
        format!("_{capped}")
    } else {
        capped
    }
}

pub fn cap_length(name: &str, max_bytes: usize) -> String {
    let capped = cap_by(name, max_bytes, char::len_utf8);
    if is_windows_device_name(&capped) {
        cap_by(&format!("_{capped}"), max_bytes, char::len_utf8)
    } else {
        capped
    }
}

// Shortens the stem, so that a short extension survives
fn cap_by(name: &str, max: usize, measure: fn(char) -> usize) -> String {
    let size = |text: &str| text.chars().map(measure).sum::<usize>();
    if size(name) <= max {
        return name.to_string();
    }
    let (stem, extension) = match name.rfind('.') {
        Some(at) if at > 0 && name[at..].chars().count() <= 12 && size(&name[at..]) < max => {
            name.split_at(at)
        }
        Some(_) | None => (name, ""),
    };
    let mut left = max.saturating_sub(size(extension));
    let stem: String = stem
        .chars()
        .take_while(|c| match left.checked_sub(measure(*c)) {
            Some(rest) => {
                left = rest;
                true
            }
            None => false,
        })
        .collect();
    let capped = format!("{}{extension}", stem.trim_end_matches(['.', ' ']));
    if capped.is_empty() {
        "_".into()
    } else {
        capped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_are_safe_on_windows_and_unix() {
        for (input, expected) in [
            ("..", "_"),
            (".", "_"),
            ("", "_"),
            ("a:b*c?.mp3", "a_b_c_.mp3"),
            ("name. . ", "name"),
            ("CON", "_CON"),
            ("nul.txt", "_nul.txt"),
            ("Com1.flac", "_Com1.flac"),
            ("COM0", "COM0"),
            ("console", "console"),
            ("..\\..\\evil", ".._.._evil"),
            ("a\u{202e}fdp.exe", "a_fdp.exe"),
        ] {
            assert_eq!(sanitize_component(input), expected, "{input}");
        }
        let long = format!("{}.flac", "x".repeat(400));
        let capped = sanitize_component(&long);
        assert_eq!(capped.chars().count(), MAX_COMPONENT);
        assert!(capped.ends_with(".flac"));
        let multibyte = "\u{e9}".repeat(300);
        assert_eq!(
            sanitize_component(&multibyte).chars().count(),
            MAX_COMPONENT_BYTES / 2
        );
        let wide = format!("{}.flac", "\u{97f3}".repeat(300));
        let capped = sanitize_component(&wide);
        assert!(capped.len() <= MAX_COMPONENT_BYTES, "{}", capped.len());
        assert!(capped.ends_with("\u{97f3}.flac"));
        assert!(cap_length(&wide, 8).len() <= 8);
        let truncated_reserved = cap_length("CON_longname.flac", 8);
        assert!(truncated_reserved.len() <= 8, "{truncated_reserved}");
        assert!(!is_windows_device_name(&truncated_reserved));
    }
}
