use super::*;
#[cfg(unix)]
use crate::staging::StagingPool;
#[cfg(unix)]
use crate::staging::ACTIVE_STAGING_DIRS;
use crate::{
    publish::stage_payload_on_target_fs,
    staging::{StagingDir, STAGING_OWNER_FILE, STAGING_PREFIX},
    test_support::wait_until_gone,
    volume::{recovery_volume_id, RecoveryVolumeId},
    ShareManager,
};

#[cfg(windows)]
#[tokio::test]
async fn a_cleanup_blocked_by_an_open_file_is_finished_by_the_next_start() {
    use std::os::windows::fs::OpenOptionsExt as _;
    const FILE_SHARE_READ_WRITE: u32 = 0x1 | 0x2;

    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let staging = StagingDir::create_for_targets(&dest, "held", &[], Some(&data))
        .await
        .unwrap();
    let stage = staging.path().to_path_buf();
    let payload = staging.file_path(0);
    std::fs::write(&payload, b"payload").unwrap();
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ_WRITE)
        .open(&payload)
        .unwrap();

    staging.cleanup().await;
    assert!(stage.join(STAGING_OWNER_FILE).is_file());
    let records = staging_record_files(&data);
    assert_eq!(records.len(), 1);

    drop(held);
    reclaim_abandoned_staging_record(&records[0]);
    assert!(!stage.exists());
    assert!(staging_record_files(&data).is_empty());
}

#[tokio::test]
async fn startup_recovery_reclaims_only_abandoned_tracked_staging_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::create_dir_all(&data).unwrap();

    let abandoned_dir = dest.join(format!("{STAGING_PREFIX}old-1"));
    std::fs::create_dir_all(&abandoned_dir).unwrap();
    std::fs::write(abandoned_dir.join(STAGING_OWNER_FILE), b"tok-abandoned").unwrap();
    std::fs::write(abandoned_dir.join("0"), b"stale-payload").unwrap();
    let abandoned_record = data.join(format!(
        "{STAGING_RECORD_PREFIX}old-1{STAGING_RECORD_SUFFIX}"
    ));
    std::fs::write(
        &abandoned_record,
        encode_staging_record(
            "tok-abandoned",
            &abandoned_dir,
            recovery_volume_id(&dest).as_ref(),
        )
        .unwrap(),
    )
    .unwrap();

    let user_dir = dest.join("user-folder");
    std::fs::create_dir_all(&user_dir).unwrap();
    std::fs::write(user_dir.join("keep.txt"), b"important").unwrap();
    let bad_record = data.join(format!(
        "{STAGING_RECORD_PREFIX}bad-1{STAGING_RECORD_SUFFIX}"
    ));
    std::fs::write(
        &bad_record,
        encode_staging_record("tok-user", &user_dir, recovery_volume_id(&dest).as_ref()).unwrap(),
    )
    .unwrap();

    let mismatched_dir = dest.join(format!("{STAGING_PREFIX}user-2"));
    std::fs::create_dir_all(&mismatched_dir).unwrap();
    std::fs::write(mismatched_dir.join("keep.txt"), b"no-marker").unwrap();
    let mismatch_record = data.join(format!(
        "{STAGING_RECORD_PREFIX}mismatch-2{STAGING_RECORD_SUFFIX}"
    ));
    std::fs::write(
        &mismatch_record,
        encode_staging_record(
            "tok-mismatch",
            &mismatched_dir,
            recovery_volume_id(&dest).as_ref(),
        )
        .unwrap(),
    )
    .unwrap();

    let ownerless_dir = dest.join(format!("{STAGING_PREFIX}empty-3"));
    std::fs::create_dir_all(&ownerless_dir).unwrap();
    let ownerless_record = data.join(format!(
        "{STAGING_RECORD_PREFIX}empty-3{STAGING_RECORD_SUFFIX}"
    ));
    std::fs::write(
        &ownerless_record,
        encode_staging_record(
            "tok-empty",
            &ownerless_dir,
            recovery_volume_id(&dest).as_ref(),
        )
        .unwrap(),
    )
    .unwrap();

    let active = StagingDir::create_for_targets(&dest, "active", &[], Some(&data))
        .await
        .unwrap();
    let active_path = active.path().to_path_buf();
    std::fs::write(active.file_path(0), b"in-flight").unwrap();

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let _mgr = ShareManager::new(data.clone(), tx);

    wait_until_gone(&abandoned_dir).await;
    wait_until_gone(&abandoned_record).await;
    wait_until_gone(&ownerless_dir).await;
    wait_until_gone(&ownerless_record).await;
    wait_until_gone(&bad_record).await;
    wait_until_gone(&mismatch_record).await;

    assert_eq!(
        std::fs::read(user_dir.join("keep.txt")).unwrap(),
        b"important"
    );
    assert_eq!(
        std::fs::read(mismatched_dir.join("keep.txt")).unwrap(),
        b"no-marker"
    );
    assert!(active_path.is_dir());
    assert_eq!(std::fs::read(active.file_path(0)).unwrap(), b"in-flight");

    active.cleanup().await;
    assert!(!active_path.exists());
    assert!(staging_record_files(&data).is_empty());
}

#[test]
fn target_local_cross_volume_staging_registers_and_retires_recovery_record() {
    let dir = tempfile::tempdir().unwrap();
    let src_dir = dir.path().join("src");
    let dst_dir = dir.path().join("dst");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();

    let src_file = src_dir.join("payload.bin");
    std::fs::write(&src_file, b"cross-vol-data").unwrap();
    let target = dst_dir.join("final.bin");

    let (local_stage, local_payload) =
        stage_payload_on_target_fs(&src_file, &dst_dir, &target, "xdev", Some(&data), None)
            .unwrap();
    assert_eq!(staging_record_files(&data).len(), 1);
    assert_eq!(std::fs::read(&local_payload).unwrap(), b"cross-vol-data");

    drop(local_stage);
    assert!(staging_record_files(&data).is_empty());
    assert_eq!(std::fs::read_dir(&dst_dir).unwrap().count(), 0);
}

#[test]
fn recovery_keeps_record_while_destination_volume_is_offline_and_reclaims_when_returned() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::create_dir_all(&data).unwrap();

    let staged = dest.join(format!("{STAGING_PREFIX}usb-9"));
    let current_vol = recovery_volume_id(&dest);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let offline_vol = match current_vol.clone() {
        Some(RecoveryVolumeId::LinuxFsid { fs_type, fsid, .. }) => RecoveryVolumeId::LinuxFsid {
            fs_type,
            fsid,
            mount_root: b"/bind-source".to_vec(),
            mount_point: b"/unmounted-bind-target".to_vec(),
        },
        Some(RecoveryVolumeId::LinuxDev { dev, .. }) => RecoveryVolumeId::LinuxDev {
            dev,
            mount_root: b"/bind-source".to_vec(),
            mount_point: b"/unmounted-bind-target".to_vec(),
        },
        None => RecoveryVolumeId::LinuxFsid {
            fs_type: u64::MAX,
            fsid: vec![0xDE, 0xAD, 0xBE, 0xEF],
            mount_root: b"/bind-source".to_vec(),
            mount_point: b"/unmounted-bind-target".to_vec(),
        },
    };
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    let offline_vol = RecoveryVolumeId::Fsid(u64::MAX, vec![0xDE, 0xAD, 0xBE, 0xEF]);
    #[cfg(windows)]
    let offline_vol = RecoveryVolumeId::WindowsGuid(
        "\\\\?\\volume{00000000-0000-0000-0000-000000000000}\\".to_string(),
    );
    #[cfg(all(not(unix), not(windows)))]
    let offline_vol = RecoveryVolumeId::Unknown;

    let record_path = data.join(format!(
        "{STAGING_RECORD_PREFIX}usb-9{STAGING_RECORD_SUFFIX}"
    ));
    std::fs::write(
        &record_path,
        encode_staging_record("tok-usb", &staged, Some(&offline_vol)).unwrap(),
    )
    .unwrap();

    if current_vol.as_ref() != Some(&offline_vol) {
        reclaim_abandoned_staging_record(&record_path);
        assert!(record_path.exists());

        std::fs::create_dir_all(&staged).unwrap();
        std::fs::write(staged.join("replacement-file"), b"keep").unwrap();
        reclaim_abandoned_staging_record(&record_path);
        assert!(record_path.exists());
        assert_eq!(
            std::fs::read(staged.join("replacement-file")).unwrap(),
            b"keep"
        );

        std::fs::write(staged.join(STAGING_OWNER_FILE), b"other-token").unwrap();
        reclaim_abandoned_staging_record(&record_path);
        assert!(record_path.exists());
        assert_eq!(
            std::fs::read(staged.join("replacement-file")).unwrap(),
            b"keep"
        );
        std::fs::remove_dir_all(&staged).unwrap();
    }

    let unverified_record = data.join(format!(
        "{STAGING_RECORD_PREFIX}unverified-10{STAGING_RECORD_SUFFIX}"
    ));
    std::fs::write(
        &unverified_record,
        encode_staging_record("tok-unverified", &staged, None).unwrap(),
    )
    .unwrap();
    reclaim_abandoned_staging_record(&unverified_record);
    assert!(unverified_record.exists());
    let _ = std::fs::remove_file(&unverified_record);

    std::fs::create_dir_all(&staged).unwrap();
    std::fs::write(staged.join(STAGING_OWNER_FILE), b"tok-usb").unwrap();
    std::fs::write(staged.join("0"), b"stale-on-usb").unwrap();

    reclaim_abandoned_staging_record(&record_path);
    assert!(!staged.exists());
    assert!(!record_path.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn recovery_reclaims_canonical_stage_after_destination_symlink_retargets() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let real_a = root.path().join("real-a");
    let real_b = root.path().join("real-b");
    let inbox = root.path().join("inbox");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&real_a).unwrap();
    std::fs::create_dir_all(&real_b).unwrap();
    std::os::unix::fs::symlink(&real_a, &inbox).unwrap();

    let mut staging = StagingDir::create_for_targets(&inbox, "sym-rec", &[], Some(&data))
        .await
        .unwrap();
    let canonical_stage = std::fs::canonicalize(staging.path()).unwrap();
    assert!(canonical_stage.starts_with(std::fs::canonicalize(&real_a).unwrap()));
    std::fs::write(staging.file_path(0), b"orphaned").unwrap();
    let parts = staging.take_cleanup_parts();
    if let Some(canonical) = parts.canonical_path {
        ACTIVE_STAGING_DIRS.lock().unwrap().remove(&canonical);
    }
    let record_path = parts.record_path.unwrap();
    drop(parts.record_file);
    ACTIVE_STAGING_RECORDS.lock().unwrap().remove(&record_path);

    std::fs::remove_file(&inbox).unwrap();
    std::os::unix::fs::symlink(&real_b, &inbox).unwrap();

    reclaim_abandoned_staging_record(&record_path);
    assert!(!canonical_stage.exists());
    assert!(!record_path.exists());

    std::fs::remove_file(&inbox).unwrap();
    std::os::unix::fs::symlink(&real_a, &inbox).unwrap();
    let (pool, staged_paths) = StagingPool::create_for_targets(
        &inbox,
        "sym-clean",
        &[inbox.join("item.txt")],
        Some(&data),
    )
    .await
    .unwrap();
    let normal_canonical_stage = std::fs::canonicalize(staged_paths[0].parent().unwrap()).unwrap();
    assert!(normal_canonical_stage.starts_with(std::fs::canonicalize(&real_a).unwrap()));
    std::fs::write(&staged_paths[0], b"cancelled-payload").unwrap();

    std::fs::remove_file(&inbox).unwrap();
    std::os::unix::fs::symlink(&real_b, &inbox).unwrap();

    pool.cleanup().await;
    assert!(!normal_canonical_stage.exists());
    assert!(staging_record_files(&data).is_empty());
    assert_eq!(std::fs::read_dir(&real_b).unwrap().count(), 0);
}

#[test]
fn reclaim_ownerless_staging_dir_requires_verified_online_volume() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::create_dir_all(&data).unwrap();

    let current_vol = recovery_volume_id(&dest);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let offline_vol = match current_vol.clone() {
        Some(RecoveryVolumeId::LinuxFsid { fs_type, fsid, .. }) => RecoveryVolumeId::LinuxFsid {
            fs_type,
            fsid,
            mount_root: b"/bind-source".to_vec(),
            mount_point: b"/unmounted-ownerless-target".to_vec(),
        },
        Some(RecoveryVolumeId::LinuxDev { dev, .. }) => RecoveryVolumeId::LinuxDev {
            dev,
            mount_root: b"/bind-source".to_vec(),
            mount_point: b"/unmounted-ownerless-target".to_vec(),
        },
        None => RecoveryVolumeId::LinuxFsid {
            fs_type: u64::MAX,
            fsid: vec![0xDE, 0xAD, 0xBE, 0xEF],
            mount_root: b"/bind-source".to_vec(),
            mount_point: b"/unmounted-ownerless-target".to_vec(),
        },
    };
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    let offline_vol = RecoveryVolumeId::Fsid(u64::MAX, vec![0xDE, 0xAD, 0xBE, 0xEF]);
    #[cfg(windows)]
    let offline_vol = RecoveryVolumeId::WindowsGuid(
        "\\\\?\\volume{00000000-0000-0000-0000-000000000000}\\".to_string(),
    );
    #[cfg(all(not(unix), not(windows)))]
    let offline_vol = RecoveryVolumeId::Unknown;

    let empty_offline = dest.join(format!("{STAGING_PREFIX}offline-empty"));
    std::fs::create_dir_all(&empty_offline).unwrap();
    let offline_record = data.join(format!(
        "{STAGING_RECORD_PREFIX}offline-empty{STAGING_RECORD_SUFFIX}"
    ));
    std::fs::write(
        &offline_record,
        encode_staging_record("tok-off", &empty_offline, Some(&offline_vol)).unwrap(),
    )
    .unwrap();
    if current_vol.as_ref() != Some(&offline_vol) {
        reclaim_abandoned_staging_record(&offline_record);
        assert!(empty_offline.is_dir());
        assert!(offline_record.exists());
    }

    let empty_v1 = dest.join(format!("{STAGING_PREFIX}v1-empty"));
    std::fs::create_dir_all(&empty_v1).unwrap();
    let v1_record = data.join(format!(
        "{STAGING_RECORD_PREFIX}v1-empty{STAGING_RECORD_SUFFIX}"
    ));
    let token = b"tok-v1";
    let path_bytes = encode_path_bytes(&empty_v1);
    let mut v1_bytes = Vec::new();
    v1_bytes.extend_from_slice(STAGING_RECORD_MAGIC_V1);
    v1_bytes.extend_from_slice(&(token.len() as u32).to_le_bytes());
    v1_bytes.extend_from_slice(token);
    v1_bytes.extend_from_slice(&(path_bytes.len() as u32).to_le_bytes());
    v1_bytes.extend_from_slice(&path_bytes);
    std::fs::write(&v1_record, v1_bytes).unwrap();
    reclaim_abandoned_staging_record(&v1_record);
    assert!(empty_v1.is_dir());
    assert!(v1_record.exists());

    let nonempty_online = dest.join(format!("{STAGING_PREFIX}online-nonempty"));
    std::fs::create_dir_all(&nonempty_online).unwrap();
    std::fs::write(nonempty_online.join("keep.txt"), b"keep").unwrap();
    let nonempty_record = data.join(format!(
        "{STAGING_RECORD_PREFIX}online-nonempty{STAGING_RECORD_SUFFIX}"
    ));
    std::fs::write(
        &nonempty_record,
        encode_staging_record("tok-nonempty", &nonempty_online, current_vol.as_ref()).unwrap(),
    )
    .unwrap();
    reclaim_abandoned_staging_record(&nonempty_record);
    assert!(nonempty_online.is_dir());
    assert_eq!(
        std::fs::read(nonempty_online.join("keep.txt")).unwrap(),
        b"keep"
    );
    assert!(!nonempty_record.exists());

    let empty_online = dest.join(format!("{STAGING_PREFIX}online-empty"));
    std::fs::create_dir_all(&empty_online).unwrap();
    let online_record = data.join(format!(
        "{STAGING_RECORD_PREFIX}online-empty{STAGING_RECORD_SUFFIX}"
    ));
    std::fs::write(
        &online_record,
        encode_staging_record("tok-online", &empty_online, current_vol.as_ref()).unwrap(),
    )
    .unwrap();
    reclaim_abandoned_staging_record(&online_record);
    assert!(!empty_online.exists());
    assert!(!online_record.exists());
}

#[cfg(unix)]
#[test]
fn reclaim_ownerless_staging_dir_keeps_record_on_permission_denied() {
    use std::os::unix::fs::PermissionsExt;

    // SAFETY: geteuid has no preconditions
    if unsafe { libc::geteuid() } == 0 {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::create_dir_all(&data).unwrap();

    let staged = dest.join(format!("{STAGING_PREFIX}perm-denied"));
    std::fs::create_dir_all(&staged).unwrap();
    let record_path = data.join(format!(
        "{STAGING_RECORD_PREFIX}perm-denied{STAGING_RECORD_SUFFIX}"
    ));
    std::fs::write(
        &record_path,
        encode_staging_record("tok-perm", &staged, recovery_volume_id(&dest).as_ref()).unwrap(),
    )
    .unwrap();

    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o500)).unwrap();
    reclaim_abandoned_staging_record(&record_path);
    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o700)).unwrap();

    assert!(staged.is_dir());
    assert!(record_path.exists());

    reclaim_abandoned_staging_record(&record_path);
    assert!(!staged.exists());
    assert!(!record_path.exists());
}
