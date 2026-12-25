use super::*;
use crate::{test_support::wait_until_gone, ShareManager};

fn folders() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    (dir, dest, data)
}

fn abandoned(parent: &Path, name: &str) -> PathBuf {
    let dir = parent.join(format!("{STAGE_PREFIX}{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("0"), b"stale").unwrap();
    dir
}

fn write_record(data: &Path, name: &str, content: &[u8]) -> PathBuf {
    let record = data.join(format!("{RECORD_PREFIX}{name}{RECORD_SUFFIX}"));
    std::fs::write(&record, content).unwrap();
    record
}

fn age(record: &Path, by: Duration) {
    let file = File::options().write(true).open(record).unwrap();
    file.set_modified(std::time::SystemTime::now() - by)
        .unwrap();
}

// The record layout of version 2.1.0, with or without its volume field
fn old_record(magic: &[u8], dir: &Path) -> Vec<u8> {
    let mut record = magic.to_vec();
    for field in [b"token".as_slice(), &encode_path(dir), b"volume"] {
        record.extend_from_slice(&(field.len() as u32).to_le_bytes());
        record.extend_from_slice(field);
    }
    record
}

#[tokio::test]
async fn startup_removes_abandoned_stages_and_leaves_running_ones() {
    let (_dir, dest, data) = folders();
    let stale = abandoned(&dest, "old");
    let stale_record = write_record(&data, "old", &encode_path(&stale));
    let user = dest.join("user-folder");
    std::fs::create_dir_all(&user).unwrap();
    let user_record = write_record(&data, "user", &encode_path(&user));
    let running = Stage::create(&dest, &data).unwrap();
    std::fs::write(running.file(0), b"in flight").unwrap();

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let _manager = ShareManager::new(data.clone(), tx);
    wait_until_gone(&stale).await;
    wait_until_gone(&stale_record).await;
    wait_until_gone(&user_record).await;

    assert!(user.is_dir());
    assert_eq!(std::fs::read(running.file(0)).unwrap(), b"in flight");
    let dir = running.dir.clone();
    drop(running);
    assert!(!dir.exists());
    assert!(records(&data).is_empty());
}

#[test]
fn records_of_the_last_release_are_recovered() {
    let (_dir, dest, data) = folders();
    for magic in [b"RSHS1\0", b"RSHS2\0"] {
        let stale = abandoned(&dest, "release");
        let record = write_record(&data, "release", &old_record(magic, &stale));
        recover(&record);
        assert!(!stale.exists() && !record.exists());
    }
}

#[test]
fn a_record_waits_for_a_folder_that_is_away() {
    let (_dir, dest, data) = folders();
    let away = dest.join(format!("{STAGE_PREFIX}usb"));
    let record = write_record(&data, "usb", &encode_path(&away));

    recover(&record);
    assert!(record.exists());

    abandoned(&dest, "usb");
    recover(&record);
    assert!(!away.exists() && !record.exists());

    let record = write_record(&data, "gone", &encode_path(&away));
    age(&record, RECORD_LIFETIME * 2);
    recover(&record);
    assert!(!record.exists());
}

#[test]
fn an_empty_record_is_removed_only_when_old() {
    let (_dir, _dest, data) = folders();
    let record = write_record(&data, "empty", b"");
    recover(&record);
    assert!(record.exists());
    age(&record, EMPTY_RECORD_GRACE * 2);
    recover(&record);
    assert!(!record.exists());
}

#[cfg(unix)]
#[test]
fn a_stage_is_removed_where_it_was_made_after_its_link_moved() {
    let (dir, dest, data) = folders();
    let other = dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let inbox = dir.path().join("inbox");
    std::os::unix::fs::symlink(&dest, &inbox).unwrap();
    let stage = Stage::create(&inbox, &data).unwrap();
    std::fs::write(stage.file(0), b"payload").unwrap();

    std::fs::remove_file(&inbox).unwrap();
    std::os::unix::fs::symlink(&other, &inbox).unwrap();
    drop(stage);

    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 0);
    assert!(records(&data).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn a_read_only_destination_stages_inside_its_writable_folder() {
    use std::os::unix::fs::PermissionsExt;

    // SAFETY: geteuid has no preconditions
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let (_dir, dest, data) = folders();
    let inbox = dest.join("inbox");
    std::fs::create_dir_all(&inbox).unwrap();
    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o500)).unwrap();

    let mut stages = Stages::new(&dest, &data);
    let staged = stages.place(vec![inbox.join("item.txt")]).await;
    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o700)).unwrap();

    assert!(staged.unwrap()[0].starts_with(&inbox));
    stages.remove().await;
    assert_eq!(std::fs::read_dir(&inbox).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_removed_keeps_its_record() {
    use std::os::unix::fs::PermissionsExt;

    // SAFETY: geteuid has no preconditions
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let (_dir, dest, data) = folders();
    let stale = abandoned(&dest, "held");
    let record = write_record(&data, "held", &encode_path(&stale));

    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o500)).unwrap();
    recover(&record);
    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(record.exists());

    recover(&record);
    assert!(!stale.exists() && !record.exists());
}

#[test]
fn a_stage_is_private_and_probing_leaves_nothing() {
    let (_dir, dest, data) = folders();
    let stage = Stage::create(&dest, &data).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&stage.dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    assert_eq!(std::fs::read_dir(&stage.dir).unwrap().count(), 0);
}
