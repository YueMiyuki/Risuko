use std::path::{Path, PathBuf};

pub(crate) struct DbSnapshot {
    dir: tempfile::TempDir,
    name: std::ffi::OsString,
}

impl DbSnapshot {
    pub(crate) fn db_path(&self) -> PathBuf {
        self.dir.path().join(&self.name)
    }
}

const SNAPSHOT_ATTEMPTS: usize = 3;

type Fingerprint = Option<(u64, std::time::SystemTime)>;

fn fingerprint(path: &Path) -> Fingerprint {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

fn private_temp_dir() -> std::io::Result<tempfile::TempDir> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
    }
    #[cfg(not(unix))]
    tempfile::tempdir()
}

pub(crate) fn copy_db_snapshot(src: &Path) -> Result<DbSnapshot, String> {
    let name = src
        .file_name()
        .ok_or_else(|| "invalid db path".to_string())?
        .to_owned();
    let mut wal = name.clone();
    wal.push("-wal");
    let wal_src = src.with_file_name(&wal);
    let dir = private_temp_dir().map_err(|e| e.to_string())?;
    let db_dst = dir.path().join(&name);
    let wal_dst = dir.path().join(&wal);

    let mut stable = false;
    for _ in 0..SNAPSHOT_ATTEMPTS {
        let before = (fingerprint(src), fingerprint(&wal_src));
        std::fs::copy(src, &db_dst).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&wal_dst);
        if wal_src.exists() {
            let _ = std::fs::copy(&wal_src, &wal_dst);
        }
        stable = before == (fingerprint(src), fingerprint(&wal_src));
        if stable {
            break;
        }
    }
    if !stable {
        tracing::debug!("db changed while copying {}", src.display());
    }
    Ok(DbSnapshot { dir, name })
}

#[cfg(test)]
mod tests {
    use super::{copy_db_snapshot, fingerprint};

    #[test]
    fn snapshot_includes_wal_sidecar() {
        let src = tempfile::tempdir().unwrap();
        let db = src.path().join("cookies.sqlite");
        std::fs::write(&db, b"db").unwrap();
        std::fs::write(src.path().join("cookies.sqlite-wal"), b"wal").unwrap();
        let snap = copy_db_snapshot(&db).unwrap();
        let copy = snap.db_path();
        assert_eq!(std::fs::read(&copy).unwrap(), b"db");
        assert_eq!(
            std::fs::read(copy.with_file_name("cookies.sqlite-wal")).unwrap(),
            b"wal"
        );
    }

    #[cfg(unix)]
    #[test]
    fn snapshot_directory_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let src = tempfile::tempdir().unwrap();
        let db = src.path().join("cookies.sqlite");
        std::fs::write(&db, b"db").unwrap();
        let snap = copy_db_snapshot(&db).unwrap();
        let dir = snap.db_path().parent().unwrap().to_owned();
        let mode = std::fs::metadata(dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn snapshot_without_wal_has_no_sidecar() {
        let src = tempfile::tempdir().unwrap();
        let db = src.path().join("cookies.sqlite");
        std::fs::write(&db, b"db").unwrap();
        let snap = copy_db_snapshot(&db).unwrap();
        assert!(!snap.db_path().with_file_name("cookies.sqlite-wal").exists());
    }

    #[test]
    fn fingerprint_tracks_size_changes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        assert!(fingerprint(&file).is_none());
        std::fs::write(&file, b"a").unwrap();
        let first = fingerprint(&file);
        std::fs::write(&file, b"ab").unwrap();
        assert_ne!(first, fingerprint(&file));
    }
}
