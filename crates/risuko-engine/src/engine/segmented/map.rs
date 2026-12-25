use std::path::{Path, PathBuf};

use super::RangeSet;

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

pub(crate) fn part_path_for(out_path: &Path) -> PathBuf {
    with_suffix(out_path, ".part")
}

pub(crate) fn map_path_for(part_path: &Path) -> PathBuf {
    with_suffix(part_path, ".map")
}

pub(crate) async fn prepare(part: &Path, size: u64, urn: &str) -> std::io::Result<RangeSet> {
    if let Some(parent) = part.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let existing = match tokio::fs::metadata(part).await {
        Ok(meta) if meta.is_file() => Some(meta.len()),
        _ => None,
    };
    let saved = match tokio::fs::read(map_path_for(part)).await {
        Ok(bytes) => Some(read_map(&bytes, size, urn)),
        Err(_) => None,
    };
    let mut done = RangeSet::default();
    match (existing, saved) {
        (Some(len), Some(Some(saved))) if len == size => done = saved,
        (Some(len), None) if len > 0 && len < size => done.insert(0, len),
        _ => {}
    }
    let file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(done.is_empty())
        .open(part)
        .await?;
    file.set_len(size).await?;
    Ok(done)
}

pub(crate) fn read_map(bytes: &[u8], size: u64, urn: &str) -> Option<RangeSet> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    if value.get("size")?.as_u64()? != size
        || !value.get("urn")?.as_str()?.eq_ignore_ascii_case(urn)
    {
        return None;
    }
    let mut set = RangeSet::default();
    for range in value.get("done")?.as_array()? {
        let start = range.get(0)?.as_u64()?;
        let end = range.get(1)?.as_u64()?;
        if start >= end || end > size {
            return None;
        }
        set.insert(start, end);
    }
    Some(set)
}

pub(crate) async fn write_map(part: &Path, size: u64, urn: &str, done: &RangeSet) {
    let path = map_path_for(part);
    let body = serde_json::json!({ "size": size, "urn": urn, "done": done.pairs() }).to_string();
    let temp = with_suffix(&path, ".tmp");
    let written = async {
        tokio::fs::write(&temp, body).await?;
        tokio::fs::rename(&temp, &path).await
    };
    if let Err(error) = written.await {
        tracing::warn!("could not save {}: {error}", path.display());
        let _ = tokio::fs::remove_file(&temp).await;
    }
}

pub(crate) async fn finalize_part(
    part_path: &Path,
    out_path: &Path,
    auto_rename: bool,
) -> Result<PathBuf, String> {
    let (final_path, reserved) = match (auto_rename, out_path.parent(), out_path.file_name()) {
        (true, Some(dir), Some(name)) => (
            crate::engine::util::reserve_unique_path(dir, &name.to_string_lossy())?,
            true,
        ),
        _ => (out_path.to_path_buf(), false),
    };
    let published = match crate::engine::util::flush_file(part_path).await {
        Ok(()) => tokio::fs::rename(part_path, &final_path).await,
        Err(error) => Err(error),
    };
    if let Err(error) = published {
        if reserved {
            let _ = tokio::fs::remove_file(&final_path).await;
        }
        return Err(format!("io: {error}"));
    }
    Ok(final_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_map_that_names_impossible_ranges_or_another_file_is_ignored() {
        for bad in [
            r#"{"size":16,"urn":"u","done":[[4,2]]}"#,
            r#"{"size":16,"urn":"u","done":[[0,17]]}"#,
            r#"{"size":8,"urn":"u","done":[]}"#,
            r#"{"size":16,"urn":"other","done":[]}"#,
        ] {
            assert_eq!(read_map(bad.as_bytes(), 16, "u"), None, "{bad}");
        }
    }

    #[tokio::test]
    async fn a_shorter_partial_of_another_file_is_not_taken_as_a_start() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("f.bin.part");
        std::fs::write(&part, [9u8; 8]).unwrap();
        assert_eq!(prepare(&part, 16, "urn:mine").await.unwrap().total(), 8);

        std::fs::write(&part, [9u8; 8]).unwrap();
        write_map(&part, 8, "urn:theirs", &RangeSet::default()).await;
        assert!(prepare(&part, 16, "urn:mine").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_failed_rename_releases_only_the_name_it_reserved() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("report.docx");
        let missing = dir.path().join("gone.part");
        finalize_part(&missing, &out, true).await.unwrap_err();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

        std::fs::write(&out, b"mine").unwrap();
        finalize_part(&missing, &out, false).await.unwrap_err();
        assert_eq!(std::fs::read(&out).unwrap(), b"mine");
    }
}
