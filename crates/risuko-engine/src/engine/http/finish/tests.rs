use super::*;
use crate::engine::resume_meta::ResumeMeta;
use crate::engine::CHUNK_META_SUFFIX;

#[test]
fn relocate_partial_moves_part_and_chunks_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let old_dir = dir.path().join("old");
    let new_dir = dir.path().join("new");
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::create_dir_all(&new_dir).unwrap();

    let old_part = old_dir.join("file.bin.part");
    let old_meta = {
        let mut p = old_part.as_os_str().to_owned();
        p.push(CHUNK_META_SUFFIX);
        std::path::PathBuf::from(p)
    };
    std::fs::write(&old_part, b"partial-bytes").unwrap();
    std::fs::write(&old_meta, b"{\"version\":2}").unwrap();

    let moved = relocate_partial(
        old_dir.to_str().unwrap(),
        "file.bin",
        new_dir.to_str().unwrap(),
        "renamed.bin",
    )
    .expect("relocate");
    assert!(moved);
    assert!(!old_part.exists());
    assert!(!old_meta.exists());
    let new_part = new_dir.join("renamed.bin.part");
    let new_meta = {
        let mut p = new_part.as_os_str().to_owned();
        p.push(CHUNK_META_SUFFIX);
        std::path::PathBuf::from(p)
    };
    assert!(new_part.exists());
    assert!(new_meta.exists());
    assert_eq!(std::fs::read(&new_part).unwrap(), b"partial-bytes");
}

#[test]
fn relocate_partial_noop_when_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let moved = relocate_partial(
        dir.path().to_str().unwrap(),
        "a.bin",
        dir.path().to_str().unwrap(),
        "a.bin",
    )
    .unwrap();
    assert!(!moved);
}

#[test]
fn relocate_partial_strips_path_separators_from_output_names() {
    let dir = tempfile::tempdir().unwrap();
    let old_dir = dir.path().join("old");
    let new_dir = dir.path().join("new");
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::create_dir_all(&new_dir).unwrap();
    std::fs::write(old_dir.join("safe.bin.part"), b"partial").unwrap();

    let moved = relocate_partial(
        old_dir.to_str().unwrap(),
        "../safe.bin",
        new_dir.to_str().unwrap(),
        "subdir/renamed.bin",
    )
    .expect("relocate sanitized names");
    assert!(moved);
    assert!(new_dir.join("renamed.bin.part").exists());
    assert!(!new_dir.join("subdir").exists());
    assert!(!dir.path().join("safe.bin.part").exists());
}

#[test]
fn relocate_partial_rejects_orphan_chunks_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let old_dir = dir.path().join("old");
    let new_dir = dir.path().join("new");
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::create_dir_all(&new_dir).unwrap();
    std::fs::write(old_dir.join("file.bin.part"), b"partial").unwrap();
    let dest_part = new_dir.join("file.bin.part");
    let mut dest_meta = dest_part.as_os_str().to_owned();
    dest_meta.push(CHUNK_META_SUFFIX);
    std::fs::write(std::path::PathBuf::from(dest_meta), b"{}").unwrap();

    let err = relocate_partial(
        old_dir.to_str().unwrap(),
        "file.bin",
        new_dir.to_str().unwrap(),
        "file.bin",
    )
    .expect_err("orphan sidecar");
    assert!(err.contains("already exists"));
    assert!(old_dir.join("file.bin.part").exists());
}

#[test]
fn relocate_partial_moves_the_resume_record() {
    let dir = tempfile::tempdir().unwrap();
    let old_dir = dir.path().join("old");
    let new_dir = dir.path().join("new");
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::create_dir_all(&new_dir).unwrap();
    let old_part = old_dir.join("file.bin.part");
    std::fs::write(&old_part, b"partial-bytes").unwrap();
    let record = ResumeMeta {
        etag: Some("\"v1\"".to_string()),
        ..Default::default()
    };
    resume_meta::save(&old_part, &record);

    let moved = relocate_partial(
        old_dir.to_str().unwrap(),
        "file.bin",
        new_dir.to_str().unwrap(),
        "renamed.bin",
    )
    .expect("relocate");

    assert!(moved);
    assert!(!resume_meta::path(&old_part).exists());
    assert_eq!(
        resume_meta::load(&new_dir.join("renamed.bin.part")),
        Some(record)
    );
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
