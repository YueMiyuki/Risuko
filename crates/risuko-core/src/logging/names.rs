pub fn extract_log_date(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("risuko.")?;
    let date = rest
        .strip_suffix(".log")
        .or_else(|| rest.strip_prefix("log."))?;
    is_iso_date(date).then_some(date)
}

// Only these names are read, so a caller cannot name a path
pub fn is_valid_log_filename(name: &str) -> bool {
    extract_log_date(name).is_some() || name == "risuko.log"
}

pub(super) fn is_iso_date(text: &str) -> bool {
    text.len() == 10
        && text.bytes().enumerate().all(|(i, c)| match i {
            4 | 7 => c == b'-',
            _ => c.is_ascii_digit(),
        })
        && text >= "1970"
        && chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_daily_log_names() {
        assert!(is_valid_log_filename("risuko.2026-12-04.log"));
        assert!(is_valid_log_filename("risuko.log.2026-12-04"));
        assert!(is_valid_log_filename("risuko.log"));
        assert!(!is_valid_log_filename("risuko.2026-99-99.log"));
        assert!(!is_valid_log_filename("risuko.2026-02-29.log"));
        assert!(is_valid_log_filename("risuko.2024-02-29.log"));
        assert!(!is_valid_log_filename("../risuko.2026-12-04.log"));
        assert!(!is_valid_log_filename("other.log"));
    }
}
