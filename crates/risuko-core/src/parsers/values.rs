// A speed like 500K or 2.5M in bytes a second; zero means no limit
pub fn speed_limit(text: &str) -> Option<u64> {
    let text = text.trim();
    let (number, unit) = match text.char_indices().next_back()? {
        (at, 'k' | 'K') => (&text[..at], 1u64 << 10),
        (at, 'm' | 'M') => (&text[..at], 1 << 20),
        (at, 'g' | 'G') => (&text[..at], 1 << 30),
        _ => (text, 1),
    };
    let number: f64 = number.trim_end().parse().ok()?;
    let is_speed = number.is_finite() && number >= 0.0;
    is_speed.then_some((number * unit as f64) as u64)
}

pub fn is_checksum(text: &str) -> bool {
    let Some((algorithm, digest)) = text.trim().split_once([':', '=']) else {
        return false;
    };
    let length = match algorithm
        .trim()
        .to_ascii_lowercase()
        .replace('-', "")
        .as_str()
    {
        "md5" => 32,
        "sha1" => 40,
        "sha256" => 64,
        _ => return false,
    };
    let digest = digest.trim();
    digest.len() == length && digest.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_the_engine_can_read_passes() {
        assert_eq!(speed_limit("500K"), Some(512_000));
        assert_eq!(speed_limit(" 1.5m "), Some(1_572_864));
        assert_eq!(speed_limit("0"), Some(0));
        for text in ["500KB", "2MB/s", "-1", "fast", ""] {
            assert_eq!(speed_limit(text), None, "{text}");
        }
        assert!(is_checksum(&format!("sha-256={}", "a".repeat(64))));
        assert!(is_checksum(&format!("MD5:{}", "0".repeat(32))));
        assert!(!is_checksum(&"a".repeat(64)));
        assert!(!is_checksum("sha-1:1234"));
    }
}
