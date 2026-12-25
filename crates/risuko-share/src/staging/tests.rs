use super::*;
#[cfg(unix)]
use crate::recovery::staging_record_files;
use crate::{
    publish::publish_staged_files,
    recovery::{STAGING_RECORD_PREFIX, STAGING_RECORD_SUFFIX},
    util::CancelSignal,
    volume::{recovery_volume_id, RecoveryVolumeId, VolumeKey},
};
use std::{
    collections::HashMap,
    sync::{atomic::Ordering, Arc},
};

#[cfg(unix)]
#[tokio::test]
async fn staging_uses_existing_writable_nested_dir_when_dest_root_is_read_only() {
    use std::os::unix::fs::PermissionsExt;

    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("ro-root");
    let inbox = dest.join("inbox");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&inbox).unwrap();
    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o555)).unwrap();

    let planned = vec![inbox.join("a.txt"), inbox.join("new-sub").join("b.txt")];
    let staging = StagingDir::create_for_targets(&dest, "nested", &planned, Some(&data))
        .await
        .unwrap();
    let staging_path = staging.path().to_path_buf();
    assert_eq!(staging_path.parent(), Some(inbox.as_path()));
    assert!(!inbox.join("new-sub").exists());

    std::fs::write(staging.file_path(0), b"alpha").unwrap();
    std::fs::write(staging.file_path(1), b"beta").unwrap();
    let entries = vec![
        (staging.file_path(0), planned[0].clone()),
        (staging.file_path(1), planned[1].clone()),
    ];
    let published = publish_staged_files(
        entries,
        "nested".to_string(),
        Some(data.clone()),
        Arc::new(CancelSignal::new()),
    )
    .await
    .unwrap();
    assert!(published);
    staging.cleanup().await;

    assert!(!staging_path.exists());
    assert_eq!(std::fs::read(&planned[0]).unwrap(), b"alpha");
    assert_eq!(std::fs::read(&planned[1]).unwrap(), b"beta");
    assert_eq!(staging_record_files(&data).len(), 0);

    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[tokio::test]
async fn staging_allocator_skips_planned_target_first_component_collisions() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();

    let id = "collide";
    let base = STAGING_SEQ.load(Ordering::Relaxed);
    let mut planned = Vec::new();
    for offset in 0..64u64 {
        let seq = base + offset;
        let exact = format!("{STAGING_PREFIX}{id}-{seq}");
        let upper = exact.to_ascii_uppercase();
        planned.push(dest.join(exact).join("a.txt"));
        planned.push(dest.join(upper).join("b.txt"));
    }

    let staging = StagingDir::create_for_targets(&dest, id, &planned, None)
        .await
        .unwrap();
    let stage_name = staging
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(!planned.iter().any(|target| {
        target
            .strip_prefix(&dest)
            .ok()
            .and_then(|rel| rel.components().next())
            .is_some_and(|c| {
                c.as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&stage_name)
            })
    }));

    let first_target = planned[0].clone();
    std::fs::write(staging.file_path(0), b"safe-payload").unwrap();
    let published = publish_staged_files(
        vec![(staging.file_path(0), first_target.clone())],
        id.to_string(),
        None,
        Arc::new(CancelSignal::new()),
    )
    .await
    .unwrap();
    assert!(published);
    staging.cleanup().await;
    assert_eq!(std::fs::read(&first_target).unwrap(), b"safe-payload");
}

#[cfg(unix)]
#[tokio::test]
async fn staging_allocator_checks_resolved_symlink_ancestors_without_breaking_ordinary_aliases() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    let external = dir.path().join("external");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::create_dir_all(&external).unwrap();
    std::os::unix::fs::symlink(&dest, dest.join("self-alias")).unwrap();
    std::os::unix::fs::symlink(&external, dest.join("ext-alias")).unwrap();

    let id = "alias";
    let base = STAGING_SEQ.load(Ordering::Relaxed);
    let mut planned = Vec::new();
    for offset in 0..64u64 {
        let seq = base + offset;
        let stage_name = format!("{STAGING_PREFIX}{id}-{seq}");
        planned.push(dest.join("self-alias").join(stage_name).join("photo.png"));
    }
    planned.push(dest.join("ext-alias").join("keep.txt"));

    let (pool, staged_paths) = StagingPool::create_for_targets(&dest, id, &planned, None)
        .await
        .unwrap();
    let stage_name = pool.stages[0]
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(!planned.iter().any(|target| {
        target.components().any(|c| {
            c.as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&stage_name)
        })
    }));

    std::fs::write(&staged_paths[0], b"through-self-alias").unwrap();
    std::fs::write(staged_paths.last().unwrap(), b"through-ext-alias").unwrap();
    let published = publish_staged_files(
        vec![
            (staged_paths[0].clone(), planned[0].clone()),
            (
                staged_paths.last().unwrap().clone(),
                planned.last().unwrap().clone(),
            ),
        ],
        id.to_string(),
        None,
        Arc::new(CancelSignal::new()),
    )
    .await
    .unwrap();
    assert!(published);
    pool.cleanup().await;

    assert_eq!(std::fs::read(&planned[0]).unwrap(), b"through-self-alias");
    assert_eq!(
        std::fs::read(external.join("keep.txt")).unwrap(),
        b"through-ext-alias"
    );
}

#[test]
fn staging_parent_candidates_for_volume_prefers_target_volume_over_ancestor_volume() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    let mounted = dest.join("mounted");
    std::fs::create_dir_all(&mounted).unwrap();

    #[cfg(any(target_os = "linux", target_os = "android"))]
    let (vol_a, vol_b) = (VolumeKey((101u64, Some(10))), VolumeKey((101u64, Some(20))));
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    let (vol_a, vol_b) = (VolumeKey(101u64), VolumeKey(202u64));
    #[cfg(windows)]
    let (vol_a, vol_b) = (VolumeKey("c:\\".to_string()), VolumeKey("d:\\".to_string()));
    #[cfg(all(not(unix), not(windows)))]
    let (vol_a, vol_b) = (VolumeKey(()), VolumeKey(()));

    let mut cache = HashMap::from([
        (dest.clone(), Some(vol_a)),
        (mounted.clone(), Some(vol_b.clone())),
    ]);
    let candidates = staging_parent_candidates_for_volume(
        &dest,
        &[mounted.join("photo.bin")],
        std::slice::from_ref(&mounted),
        Some(&vol_b),
        &mut cache,
    );
    #[cfg(any(unix, windows))]
    assert_eq!(candidates.first(), Some(&mounted));
    #[cfg(all(not(unix), not(windows)))]
    assert!(!candidates.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn staging_allocator_skips_candidates_targeted_by_dangling_symlink_alias() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    let external = dir.path().join("external");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::create_dir_all(&external).unwrap();

    let id = "dangling-alias";
    let base = STAGING_SEQ.load(Ordering::Relaxed);
    let mut planned = Vec::new();
    for offset in 0..32u64 {
        let seq = base + offset;
        let link_path = dest.join(format!("alias-{offset}"));
        let future_stage = dest.join(format!("{STAGING_PREFIX}{id}-{seq}"));
        std::os::unix::fs::symlink(&future_stage, &link_path).unwrap();
        planned.push(link_path.join("photo.png"));
    }
    std::os::unix::fs::symlink(&external, dest.join("ext-alias")).unwrap();
    planned.push(dest.join("ext-alias").join("keep.txt"));

    let (pool, staged_paths) = StagingPool::create_for_targets(&dest, id, &planned, None)
        .await
        .unwrap();
    let chosen = std::fs::canonicalize(pool.stages[0].path()).unwrap();
    for target in &planned {
        if let Some(parent) = target.parent() {
            if let Ok(resolved) = std::fs::canonicalize(parent) {
                assert!(!resolved.starts_with(&chosen));
            }
        }
    }

    let ext_idx = planned.len() - 1;
    std::fs::write(&staged_paths[ext_idx], b"external-ok").unwrap();
    let published = publish_staged_files(
        vec![(staged_paths[ext_idx].clone(), planned[ext_idx].clone())],
        id.to_string(),
        None,
        Arc::new(CancelSignal::new()),
    )
    .await
    .unwrap();
    assert!(published);
    pool.cleanup().await;
    assert_eq!(
        std::fs::read(external.join("keep.txt")).unwrap(),
        b"external-ok"
    );
}

#[test]
fn cleanup_staging_refuses_mismatched_volume_and_foreign_owner() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let dest = root.path().join("dest");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&dest).unwrap();

    let current_vol = recovery_volume_id(&dest);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let offline_vol = match &current_vol {
        Some(RecoveryVolumeId::LinuxFsid {
            fs_type,
            fsid,
            mount_root,
            ..
        }) => RecoveryVolumeId::LinuxFsid {
            fs_type: *fs_type,
            fsid: fsid.clone(),
            mount_root: mount_root.clone(),
            mount_point: b"/unmounted-cleanup-target".to_vec(),
        },
        _ => RecoveryVolumeId::LinuxFsid {
            fs_type: u64::MAX,
            fsid: vec![0xDE, 0xAD, 0xBE, 0xEF],
            mount_root: b"/".to_vec(),
            mount_point: b"/unmounted-cleanup-target".to_vec(),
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

    let foreign_stage = dest.join(format!("{STAGING_PREFIX}foreign-1"));
    std::fs::create_dir_all(&foreign_stage).unwrap();
    let canonical = std::fs::canonicalize(&foreign_stage).unwrap();
    std::fs::write(foreign_stage.join(STAGING_OWNER_FILE), b"tok-1").unwrap();
    std::fs::write(foreign_stage.join("keep.txt"), b"keep").unwrap();

    let record_path = data.join(format!(
        "{STAGING_RECORD_PREFIX}foreign-1{STAGING_RECORD_SUFFIX}"
    ));
    std::fs::write(&record_path, b"rec").unwrap();
    if current_vol.as_ref() != Some(&offline_vol) {
        cleanup_staging_sync(StagingCleanupParts {
            path: foreign_stage.clone(),
            canonical_path: Some(canonical.clone()),
            token: "tok-1".to_string(),
            record_path: Some(record_path.clone()),
            record_file: None,
            recorded_vol: Some(offline_vol),
        });
        assert!(foreign_stage.is_dir());
        assert_eq!(
            std::fs::read(foreign_stage.join("keep.txt")).unwrap(),
            b"keep"
        );
        assert!(record_path.exists());
    }

    cleanup_staging_sync(StagingCleanupParts {
        path: foreign_stage.clone(),
        canonical_path: Some(canonical),
        token: "different-tok".to_string(),
        record_path: Some(record_path.clone()),
        record_file: None,
        recorded_vol: current_vol,
    });
    assert!(foreign_stage.is_dir());
    assert_eq!(
        std::fs::read(foreign_stage.join("keep.txt")).unwrap(),
        b"keep"
    );
}
