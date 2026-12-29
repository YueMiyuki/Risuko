use super::*;

#[test]
fn part_claim_refuses_a_second_writer_until_released() {
    let path = PathBuf::from("/claim-test/file.bin.part");
    let first = PartClaim::acquire(&path).unwrap();
    assert!(PartClaim::acquire(&path).is_err());
    assert!(PartClaim::acquire(&PathBuf::from("/claim-test/other.part")).is_ok());
    drop(first);
    assert!(PartClaim::acquire(&path).is_ok());
}

#[test]
fn part_claim_treats_equivalent_paths_as_one() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("downloads");
    std::fs::create_dir(&sub).unwrap();
    let direct = sub.join("file.bin.part");
    let dotted = sub.join("..").join("downloads").join("file.bin.part");
    let first = PartClaim::acquire(&direct).unwrap();
    assert!(PartClaim::acquire(&dotted).is_err());
    drop(first);
    let second = PartClaim::acquire(&dotted).unwrap();
    assert!(PartClaim::acquire(&direct).is_err());
    drop(second);
    assert!(PartClaim::acquire(&direct).is_ok());
}

#[test]
fn part_claim_folds_name_case_where_the_filesystem_does() {
    let dir = tempfile::tempdir().unwrap();
    let first = PartClaim::acquire(&dir.path().join("Setup.exe.part")).unwrap();
    let second = PartClaim::acquire(&dir.path().join("setup.exe.part"));
    assert_eq!(
        second.is_err(),
        cfg!(any(target_os = "macos", target_os = "android", windows))
    );
    drop(first);
}

#[tokio::test(start_paused = true)]
async fn a_claimed_part_is_waited_for_then_given_up_on() {
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join("file.bin.part");
    let cancel = CancellationToken::new();

    let held = PartClaim::acquire(&part).unwrap();
    let waiter = tokio::spawn({
        let (part, cancel) = (part.clone(), cancel.clone());
        async move { claim_part(&part, &cancel).await.is_ok() }
    });
    tokio::time::sleep(PART_CLAIM_WAIT / 2).await;
    drop(held);
    assert!(waiter.await.unwrap());

    let _held = PartClaim::acquire(&part).unwrap();
    assert!(claim_part(&part, &cancel).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn only_a_cancelled_holder_is_waited_for_when_renaming_is_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let dir_path = dir.path();
    let part = dir_path.join("file.bin.part");
    let holder = CancellationToken::new();
    let cancel = CancellationToken::new();
    let held = PartClaim::acquire_for(&part, &holder).unwrap();

    let started = tokio::time::Instant::now();
    let (_claim, renamed) = claim_or_rename(dir_path, "file.bin", &part, &[], true, &cancel)
        .await
        .unwrap();
    assert_eq!(renamed.unwrap().filename, "file.1.bin");
    assert_eq!(started.elapsed(), Duration::ZERO);

    holder.cancel();
    let release = tokio::spawn(async move {
        tokio::time::sleep(PART_CLAIM_WAIT / 2).await;
        drop(held);
    });
    let (_claim, renamed) = claim_or_rename(dir_path, "file.bin", &part, &[], true, &cancel)
        .await
        .unwrap();
    assert!(renamed.is_none());
    release.await.unwrap();
}

#[test]
fn a_numbered_name_skips_names_that_are_taken() {
    let dir = tempfile::tempdir().unwrap();
    let dir_path = dir.path();
    std::fs::write(dir_path.join("file.1.bin"), b"done").unwrap();
    std::fs::write(dir_path.join("file.2.bin.part"), b"paused").unwrap();
    let _active = PartClaim::acquire(&dir_path.join("file.3.bin.part")).unwrap();

    let cancel = CancellationToken::new();
    let (renamed, _claim) = claim_numbered_part(dir_path, "file.bin", &cancel).unwrap();
    assert_eq!(renamed.filename, "file.4.bin");
    assert_eq!(renamed.part_path, dir_path.join("file.4.bin.part"));
    assert!(PartClaim::acquire(&renamed.part_path).is_err());

    let (bare, _claim) = claim_numbered_part(dir_path, "download", &cancel).unwrap();
    assert_eq!(bare.filename, "download.1");
}

#[tokio::test(start_paused = true)]
async fn a_reserved_or_busy_part_is_renamed_or_refused() {
    let dir = tempfile::tempdir().unwrap();
    let dir_path = dir.path();
    let part = dir_path.join("file.bin.part");
    let cancel = CancellationToken::new();

    let (claim, renamed) = claim_or_rename(dir_path, "file.bin", &part, &[], true, &cancel)
        .await
        .unwrap();
    assert!(renamed.is_none());

    let (_second, renamed) = claim_or_rename(dir_path, "file.bin", &part, &[], true, &cancel)
        .await
        .unwrap();
    assert_eq!(renamed.unwrap().filename, "file.1.bin");
    assert!(
        claim_or_rename(dir_path, "file.bin", &part, &[], false, &cancel)
            .await
            .is_err()
    );
    drop(claim);

    let reserved = [part.to_string_lossy().into_owned()];
    let unwritten = claim_or_rename(dir_path, "file.bin", &part, &reserved, true, &cancel);
    assert!(unwritten.await.unwrap().1.is_none());
    std::fs::write(&part, b"paused").unwrap();
    let (_third, renamed) = claim_or_rename(dir_path, "file.bin", &part, &reserved, true, &cancel)
        .await
        .unwrap();
    assert_eq!(renamed.unwrap().filename, "file.2.bin");
    assert!(
        claim_or_rename(dir_path, "file.bin", &part, &reserved, false, &cancel)
            .await
            .is_err()
    );
}

#[test]
fn is_part_claimed_within_matches_nested_parts_only() {
    let dir = tempfile::tempdir().unwrap();
    let pack = dir.path().join("pack");
    let sibling = dir.path().join("pack2");
    std::fs::create_dir_all(pack.join("sub")).unwrap();
    std::fs::create_dir_all(&sibling).unwrap();

    let claim = PartClaim::acquire(&pack.join("sub").join("a.bin.part")).unwrap();
    assert!(is_part_claimed_within(&pack));
    assert!(is_part_claimed_within(&pack.join("sub")));
    assert!(!is_part_claimed_within(&sibling));
    drop(claim);
    assert!(!is_part_claimed_within(&pack));
}

#[test]
fn strip_part_ignores_bare_part_filenames_and_handles_case() {
    assert_eq!(strip_part(".part"), None);
    assert_eq!(strip_part("/dl/.part"), None);
    assert_eq!(strip_part("C:\\dl\\.part"), None);
    assert_eq!(strip_part("/dl/a.bin.part"), Some("/dl/a.bin"));
    assert_eq!(strip_part("/dl/指南.pdf"), None);
    assert_eq!(strip_part("/dl/指南.pdf.part"), Some("/dl/指南.pdf"));
    let upper = strip_part("/dl/a.bin.PART");
    if cfg!(any(target_os = "macos", target_os = "android", windows)) {
        assert_eq!(upper, Some("/dl/a.bin"));
    } else {
        assert_eq!(upper, None);
    }

    let dir = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let (renamed, _claim) = claim_numbered_part(dir.path(), "movie.mkv.PART", &cancel).unwrap();
    if cfg!(any(target_os = "macos", target_os = "android", windows)) {
        assert_eq!(renamed.filename, "movie.1.mkv");
    } else {
        assert_eq!(renamed.filename, "movie.mkv.1.PART");
    }
}

#[tokio::test(start_paused = true)]
async fn claim_or_rename_stops_waiting_if_a_running_holder_takes_over() {
    let dir = tempfile::tempdir().unwrap();
    let dir_path = dir.path();
    let part = dir_path.join("handover.bin.part");
    let stopping = CancellationToken::new();
    stopping.cancel();
    let first = PartClaim::acquire_for(&part, &stopping).unwrap();
    let runner = CancellationToken::new();
    let cancel = CancellationToken::new();

    let handover = tokio::spawn({
        let part = part.clone();
        let runner = runner.clone();
        async move {
            tokio::time::sleep(PART_CLAIM_WAIT / 10).await;
            drop(first);
            let _second = PartClaim::acquire_for(&part, &runner).unwrap();
            tokio::time::sleep(PART_CLAIM_WAIT * 2).await;
        }
    });

    let started = tokio::time::Instant::now();
    let (_claim, renamed) = claim_or_rename(dir_path, "handover.bin", &part, &[], true, &cancel)
        .await
        .unwrap();
    assert_eq!(renamed.unwrap().filename, "handover.1.bin");
    assert!(started.elapsed() < PART_CLAIM_WAIT);
    handover.abort();
}
