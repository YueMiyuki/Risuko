use super::*;
use crate::engine::part_file::finalize;
use crate::engine::resume_meta::ResumeMeta;

fn old_and_new_part(root: &Path) -> (PathBuf, PathBuf) {
    let part = root.join("old/file.bin.part");
    std::fs::create_dir_all(root.join("old")).unwrap();
    std::fs::write(&part, b"partial-bytes").unwrap();
    (part, root.join("new/renamed.bin.part"))
}

#[test]
fn a_partial_moves_with_its_records() {
    let dir = tempfile::tempdir().unwrap();
    let (from, to) = old_and_new_part(dir.path());
    std::fs::write(sidecar::path(&from), b"{\"version\":2}").unwrap();
    let record = ResumeMeta {
        etag: Some("\"v1\"".to_string()),
        ..Default::default()
    };
    resume_meta::save(&from, &record);

    assert_eq!(relocate_partial(&from, &to), Ok(true));
    assert_eq!(std::fs::read(&to).unwrap(), b"partial-bytes");
    assert!(sidecar::path(&to).exists());
    assert_eq!(resume_meta::load(&to), Some(record));
    assert!(!from.exists() && !sidecar::path(&from).exists());
    assert!(!resume_meta::path(&from).exists());

    assert_eq!(relocate_partial(&from, &to), Ok(false));
}

#[test]
fn a_partial_does_not_move_beside_the_record_of_another() {
    let dir = tempfile::tempdir().unwrap();
    let (from, to) = old_and_new_part(dir.path());
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    std::fs::write(sidecar::path(&to), b"{}").unwrap();

    let refused = relocate_partial(&from, &to).unwrap_err();
    assert!(refused.contains("already exists"));
    assert!(from.exists());
}

#[test]
fn detects_cross_device_rename_errors() {
    #[cfg(unix)]
    {
        let err = std::io::Error::from_raw_os_error(18);
        assert!(is_cross_device_error(&err));
    }
    #[cfg(windows)]
    {
        let err = std::io::Error::from_raw_os_error(17);
        assert!(is_cross_device_error(&err));
    }
    let other = std::io::Error::other("permission denied");
    assert!(!is_cross_device_error(&other));
}

#[test]
fn finalize_dedups_when_target_exists() {
    let dir = tempfile::tempdir().unwrap();
    let dir_path = dir.path();
    std::fs::write(dir_path.join("Report.pdf"), b"original").unwrap();
    let part = dir_path.join("Report.pdf.part");
    std::fs::write(&part, b"second download").unwrap();

    let final_path = finalize(&part, "Report.pdf", dir_path, true).unwrap();

    assert_eq!(final_path, dir_path.join("Report.1.pdf"));
    assert_eq!(
        std::fs::read(dir_path.join("Report.pdf")).unwrap(),
        b"original"
    );
    assert_eq!(std::fs::read(&final_path).unwrap(), b"second download");
}

#[test]
fn finalize_overwrites_when_renaming_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let dir_path = dir.path();
    std::fs::write(dir_path.join("Report.pdf"), b"original").unwrap();
    let part = dir_path.join("Report.pdf.part");
    std::fs::write(&part, b"second download").unwrap();

    let final_path = finalize(&part, "Report.pdf", dir_path, false).unwrap();

    assert_eq!(final_path, dir_path.join("Report.pdf"));
    assert_eq!(std::fs::read(&final_path).unwrap(), b"second download");
}

#[test]
fn apply_remote_file_time_sets_last_modified() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("download.bin");
    std::fs::write(&path, b"content").unwrap();

    let last_modified = "Sun, 06 Nov 1994 08:49:37 GMT";
    let expected = parse_http_date(last_modified).unwrap();
    apply_remote_file_time(&path, last_modified);

    let actual = std::fs::metadata(&path).unwrap().modified().unwrap();
    let difference = actual
        .duration_since(expected)
        .unwrap_or_else(|error| error.duration());
    assert!(
        difference <= std::time::Duration::from_secs(2),
        "expected mtime {expected:?}, got {actual:?}"
    );
}

#[test]
fn apply_remote_file_time_ignores_set_time_errors() {
    let dir = tempfile::tempdir().unwrap();
    let missing_path = dir.path().join("missing.bin");

    apply_remote_file_time(&missing_path, "Sun, 06 Nov 1994 08:49:37 GMT");

    assert!(!missing_path.exists());
}
