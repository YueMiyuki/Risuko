use super::*;

#[test]
fn overlong_filenames_are_truncated_on_a_char_boundary() {
    assert_eq!(sanitize_filename("report.pdf"), "report.pdf");
    let long = format!("{}.mkv", "\u{6f22}".repeat(120));
    let name = sanitize_filename(&long);
    assert!(name.len() <= MAX_FILENAME_BYTES);
    assert!(name.ends_with(".mkv"));
    assert!(name.starts_with('\u{6f22}'));
    let no_ext = sanitize_filename(&"a".repeat(400));
    if cfg!(windows) {
        assert!(no_ext.len() <= MAX_FILENAME_BYTES);
    } else {
        assert_eq!(no_ext.len(), MAX_FILENAME_BYTES);
    }
}

#[test]
fn control_characters_never_reach_a_file_name() {
    for (name, ext) in [
        ("a\u{0}b.zip", ".zip"),
        ("line\nbreak\r.txt", ".txt"),
        ("esc\u{1b}[31m.bin", ".bin"),
    ] {
        let sanitized = sanitize_filename(name);
        assert!(
            !sanitized.chars().any(char::is_control),
            "control character kept in {sanitized:?}"
        );
        assert!(sanitized.ends_with(ext), "extension lost in {sanitized:?}");
    }
    assert_eq!(sanitize_filename("report.pdf"), "report.pdf");
}

#[test]
fn filename_from_quoted_attachment() {
    let headers = h(&[(
        "content-disposition",
        "attachment; filename=\"StoragePeek.jar\"",
    )]);
    assert_eq!(
        filename_from_content_disposition(&headers).as_deref(),
        Some("StoragePeek.jar")
    );
}

#[test]
fn filename_from_unquoted_attachment() {
    let headers = h(&[("content-disposition", "attachment; filename=Build_v2.zip")]);
    assert_eq!(
        filename_from_content_disposition(&headers).as_deref(),
        Some("Build_v2.zip")
    );
}

#[test]
fn filename_from_rfc5987() {
    let headers = h(&[(
        "content-disposition",
        "attachment; filename*=UTF-8''Storage%20Peek.jar",
    )]);
    assert_eq!(
        filename_from_content_disposition(&headers).as_deref(),
        Some("Storage Peek.jar")
    );
}

#[test]
fn filename_from_rfc5987_utf8_multibyte() {
    let headers = h(&[(
        "content-disposition",
        "attachment; filename*=UTF-8''%E4%B8%AD.txt",
    )]);
    assert_eq!(
        filename_from_content_disposition(&headers).as_deref(),
        Some("\u{4e2d}.txt")
    );
}

#[test]
fn filename_strips_path_traversal() {
    let headers = h(&[(
        "content-disposition",
        "attachment; filename=\"../../etc/passwd\"",
    )]);
    let got = filename_from_content_disposition(&headers).unwrap();
    assert!(!got.contains('/'));
    assert!(!got.contains('\\'));
}

#[test]
fn filename_absent_returns_none() {
    let headers = h(&[("content-type", "application/zip")]);
    assert_eq!(filename_from_content_disposition(&headers), None);
}

#[test]
fn content_type_adds_extension_to_extensionless_filename() {
    assert_eq!(
        filename_with_content_type_extension("download", Some("image/png")).as_deref(),
        Some("download.png")
    );
    assert_eq!(
        filename_with_content_type_extension("download.part", Some("image/png")).as_deref(),
        Some("download.png")
    );
}

#[test]
fn content_type_does_not_replace_existing_extension() {
    assert_eq!(
        filename_with_content_type_extension("photo.jpg", Some("image/png")),
        None
    );
}

#[test]
fn content_type_ignores_unknown_mime() {
    assert_eq!(
        filename_with_content_type_extension("download", Some("application/octet-stream")),
        None
    );
}

#[test]
fn byte_range_resume_requires_matching_strong_etags() {
    assert!(etags_strongly_equal("\"abc\"", "\"abc\""));
    assert!(!etags_strongly_equal("\"abc\"", "\"xyz\""));
    assert!(!etags_strongly_equal("W/\"abc\"", "\"abc\""));
    assert!(!etags_strongly_equal("W/\"abc\"", "W/\"abc\""));
    assert!(!etags_strongly_equal("abc", "abc"));
}

#[test]
fn content_range_parsing() {
    assert_eq!(
        parse_content_range("bytes 5-9/20"),
        Some(ContentRange {
            start: 5,
            end: 9,
            total: Some(20)
        })
    );
    assert_eq!(
        parse_content_range("bytes 0-0/*"),
        Some(ContentRange {
            start: 0,
            end: 0,
            total: None
        })
    );
    assert!(parse_content_range("items 0-1/2").is_none());
    assert!(parse_content_range("bytes 9-5/20").is_none());
    assert!(parse_content_range("bytes */20").is_none());
    assert!(parse_content_range("garbage").is_none());
}

#[test]
fn only_quick_or_temporary_probe_failures_are_tried_again() {
    let quick = std::time::Duration::from_millis(100);
    let slow = PROBE_QUICK_FAILURE;
    assert!(worth_one_more_probe(
        "Range probe HTTP error: 503",
        slow,
        true
    ));
    assert!(!worth_one_more_probe(
        "Range probe HTTP error: 404",
        quick,
        false
    ));
    assert!(worth_one_more_probe(
        "Range probe request failed: reset",
        quick,
        false
    ));
    assert!(!worth_one_more_probe(
        "Range probe request failed: reset",
        slow,
        false
    ));
    assert!(!worth_one_more_probe(
        "Range probe request failed: reset",
        quick,
        true
    ));
    assert!(!worth_one_more_probe("Range probe timed out", quick, false));
    let delays: Vec<u64> = (1..=6).map(|n| reconnect_delay(n).as_secs()).collect();
    assert_eq!(delays, [2, 4, 8, 16, 30, 30]);
}

#[test]
fn unsatisfied_range_total_parses_star_form() {
    let headers = h(&[("content-range", "bytes */1234")]);
    assert_eq!(unsatisfied_range_total(&headers), Some(1234));
    assert_eq!(
        unsatisfied_range_total(&h(&[("content-range", "bytes 0-1/5")])),
        None
    );
}

#[test]
fn the_first_part_path_follows_the_name_or_the_link() {
    assert_eq!(
        initial_part_path("/d", "", "http://h/a/file.bin"),
        Path::new("/d/file.bin.part")
    );
    assert_eq!(
        initial_part_path("/d", "named.iso", "http://h/a/file.bin"),
        Path::new("/d/named.iso.part")
    );
}

#[test]
fn adopt_suggested_filename_proceeds_when_finalized_target_exists() {
    let dir = tempfile::tempdir().unwrap();
    let dir_path = dir.path();
    let current_part = dir_path.join("download.part");
    std::fs::write(&current_part, b"").unwrap();
    std::fs::write(dir_path.join("Report.pdf"), b"existing").unwrap();

    let (name, new_part) =
        adopt_suggested_filename("Report.pdf", "download", &current_part, dir_path).unwrap();
    assert_eq!(name, "Report.pdf");
    assert_eq!(new_part, dir_path.join("Report.pdf.part"));
}

#[test]
fn adopt_suggested_filename_skips_when_other_part_in_progress() {
    let dir = tempfile::tempdir().unwrap();
    let dir_path = dir.path();
    let current_part = dir_path.join("download.part");
    std::fs::write(&current_part, b"").unwrap();
    std::fs::write(dir_path.join("Report.pdf.part"), b"halfway").unwrap();

    let result = adopt_suggested_filename("Report.pdf", "download", &current_part, dir_path);
    assert!(
        result.is_none(),
        "must not adopt when another .part is mid-flight"
    );
}

#[test]
fn adopt_suggested_filename_proceeds_when_target_clear() {
    let dir = tempfile::tempdir().unwrap();
    let dir_path = dir.path();
    let current_part = dir_path.join("download.part");
    std::fs::write(&current_part, b"").unwrap();

    let (name, new_part) =
        adopt_suggested_filename("Report.pdf", "download", &current_part, dir_path).unwrap();
    assert_eq!(name, "Report.pdf");
    assert_eq!(new_part, dir_path.join("Report.pdf.part"));
}
