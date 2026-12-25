use std::path::{Path, PathBuf};

#[cfg(windows)]
fn expand_windows_env(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let var = &after[..end];
            if !var.is_empty() {
                if let Ok(val) = std::env::var(var) {
                    out.push_str(&val);
                } else {
                    out.push('%');
                    out.push_str(var);
                    out.push('%');
                }
                rest = &after[end + 1..];
                continue;
            }
        }
        out.push('%');
        rest = after;
    }
    out.push_str(rest);
    out
}

pub fn expand(path: &str) -> Result<PathBuf, String> {
    #[cfg(windows)]
    let expanded = expand_windows_env(path);
    #[cfg(not(windows))]
    let expanded = {
        let home = std::env::var("HOME").unwrap_or_default();
        path.replace('~', &home).replace("$HOME", &home)
    };
    Ok(PathBuf::from(expanded))
}

fn expand_wildcards(base: &Path, segments: &[&str], out: &mut Vec<PathBuf>) {
    let Some((&head, tail)) = segments.split_first() else {
        if base.exists() {
            out.push(base.to_path_buf());
        }
        return;
    };
    if head == "*" {
        let Ok(entries) = std::fs::read_dir(base) else {
            return;
        };
        let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        children.sort();
        for child in children {
            expand_wildcards(&child, tail, out);
        }
    } else {
        expand_wildcards(&base.join(head), tail, out);
    }
}

pub fn find_matching(pattern: &str) -> Result<Vec<PathBuf>, String> {
    let expanded = expand(pattern)?;
    let path_str = expanded
        .to_str()
        .ok_or_else(|| "invalid path encoding".to_string())?;
    if !path_str.contains('*') {
        return Ok(if expanded.exists() {
            vec![expanded]
        } else {
            Vec::new()
        });
    }
    let Some((prefix, rest)) = path_str.split_once("/*") else {
        return Ok(Vec::new());
    };
    let root = if prefix.is_empty() {
        PathBuf::from("/")
    } else {
        PathBuf::from(prefix)
    };
    let mut segments = vec!["*"];
    for seg in rest.split(['/', '\\']) {
        if !seg.is_empty() {
            segments.push(seg);
        }
    }
    let mut results = Vec::new();
    expand_wildcards(&root, &segments, &mut results);
    Ok(results)
}

pub fn find_cookie_dbs(patterns: &[&str]) -> Vec<PathBuf> {
    let mut all_dbs = Vec::new();
    for pattern in patterns {
        if let Ok(paths) = find_matching(pattern) {
            for p in paths {
                if p.exists() {
                    all_dbs.push(p);
                }
            }
        }
    }
    all_dbs
}

#[cfg(target_os = "macos")]
pub fn find_first_existing(patterns: &[&str]) -> Option<PathBuf> {
    for pattern in patterns {
        if let Ok(paths) = find_matching(pattern) {
            for p in paths {
                if p.exists() {
                    return Some(p);
                }
            }
        }
    }
    None
}

pub fn find_local_state(cookie_db: &Path) -> Option<PathBuf> {
    let parent = cookie_db.parent()?;

    for rel in ["../../Local State", "../Local State", "Local State"] {
        let candidate = parent.join(rel);
        if candidate.exists() {
            return candidate.canonicalize().ok();
        }
    }

    None
}

pub struct DbSnapshot {
    dir: tempfile::TempDir,
    name: std::ffi::OsString,
}

impl DbSnapshot {
    pub fn db_path(&self) -> PathBuf {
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

pub fn copy_db_snapshot(src: &Path) -> Result<DbSnapshot, String> {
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
        tracing::debug!(target: "risuko_cookies", "db changed while copying {}", src.display());
    }
    Ok(DbSnapshot { dir, name })
}

#[cfg(test)]
mod tests {
    use super::{copy_db_snapshot, find_matching, fingerprint};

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

    #[test]
    fn find_matching_expands_profile_wildcards() {
        let dir = tempfile::tempdir().unwrap();
        let p1 = dir.path().join("Default/Network");
        let p2 = dir.path().join("Profile 1/Network");
        std::fs::create_dir_all(&p1).unwrap();
        std::fs::create_dir_all(&p2).unwrap();
        std::fs::write(p1.join("Cookies"), b"1").unwrap();
        std::fs::write(p2.join("Cookies"), b"2").unwrap();
        let pat = format!("{}/*/Network/Cookies", dir.path().display());
        let found = find_matching(&pat).unwrap();
        assert_eq!(found.len(), 2);
    }
}
