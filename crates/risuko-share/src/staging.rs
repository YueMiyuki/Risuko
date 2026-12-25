use crate::{
    publish::probe_atomic_noreplace_in_dir,
    recovery::{
        is_destination_volume_online, register_staging_record, remove_staging_dir,
        ACTIVE_STAGING_RECORDS,
    },
    volume::{volume_key, RecoveryVolumeId, VolumeKey},
};
use anyhow::{Context as _, Result};
use std::{
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        LazyLock, Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) const STAGING_PREFIX: &str = ".risuko-share-stage-";

pub(crate) const STAGING_OWNER_FILE: &str = ".risuko-share-stage-owner";

static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) static ACTIVE_STAGING_DIRS: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

fn common_ancestor(paths: &[&Path]) -> Option<PathBuf> {
    let first = *paths.first()?;
    let mut prefix: Vec<std::path::Component<'_>> = first.components().collect();
    for path in &paths[1..] {
        let mut common_len = 0;
        for (a, b) in prefix.iter().zip(path.components()) {
            if *a == b {
                common_len += 1;
            } else {
                break;
            }
        }
        prefix.truncate(common_len);
    }
    if prefix.is_empty() {
        None
    } else {
        Some(prefix.into_iter().collect())
    }
}

fn staging_parent_candidates(dest_dir: &Path, planned_targets: &[PathBuf]) -> Vec<PathBuf> {
    let mut candidates = vec![dest_dir.to_path_buf()];
    let mut seen: HashSet<PathBuf> = HashSet::from([dest_dir.to_path_buf()]);

    let target_parents: Vec<&Path> = planned_targets
        .iter()
        .filter_map(|t| t.parent())
        .filter(|p| {
            p.strip_prefix(dest_dir)
                .is_ok_and(|rel| !rel.as_os_str().is_empty())
        })
        .collect();

    if let Some(lca) = common_ancestor(&target_parents) {
        let mut chain = Vec::new();
        let mut cur = lca.as_path();
        while cur != dest_dir && cur.starts_with(dest_dir) {
            if cur.is_dir() {
                chain.push(cur.to_path_buf());
            }
            let Some(parent) = cur.parent() else {
                break;
            };
            cur = parent;
        }
        chain.reverse();
        for dir in chain {
            if seen.insert(dir.clone()) {
                candidates.push(dir);
            }
        }
    }

    let mut extra: Vec<(usize, PathBuf)> = Vec::new();
    for parent in target_parents {
        let mut cur = parent;
        while cur != dest_dir && cur.starts_with(dest_dir) {
            if cur.is_dir() && seen.insert(cur.to_path_buf()) {
                extra.push((cur.components().count(), cur.to_path_buf()));
            }
            let Some(up) = cur.parent() else {
                break;
            };
            cur = up;
        }
    }
    extra.sort();
    candidates.extend(extra.into_iter().map(|(_, p)| p));
    candidates
}

pub(crate) fn deepest_existing_dir(path: &Path) -> Option<PathBuf> {
    let mut cur = path;
    loop {
        if cur.is_dir() {
            return Some(cur.to_path_buf());
        }
        cur = cur.parent()?;
    }
}

fn staging_parent_candidates_for_volume(
    dest_dir: &Path,
    group_targets: &[PathBuf],
    existing_parents: &[PathBuf],
    target_volume: Option<&VolumeKey>,
    volume_cache: &mut HashMap<PathBuf, Option<VolumeKey>>,
) -> Vec<PathBuf> {
    let mut base = staging_parent_candidates(dest_dir, group_targets);
    let mut seen: HashSet<PathBuf> = base.iter().cloned().collect();
    for dir in existing_parents {
        if dir.is_dir() && seen.insert(dir.clone()) {
            base.push(dir.clone());
        }
    }
    let Some(wanted) = target_volume else {
        return base;
    };
    let mut same_vol = Vec::new();
    let mut other_vol = Vec::new();
    for dir in base {
        let vol = volume_cache
            .entry(dir.clone())
            .or_insert_with(|| volume_key(&dir))
            .clone();
        if vol.as_ref() == Some(wanted) {
            same_vol.push(dir);
        } else {
            other_vol.push(dir);
        }
    }
    same_vol.extend(other_vol);
    same_vol
}

fn resolve_target_under_parent(
    target: &Path,
    canonical_parent: &Path,
    cache: &mut HashMap<PathBuf, Option<PathBuf>>,
) -> Option<OsString> {
    let mut tail: Vec<OsString> = Vec::new();
    let mut cur = target;
    loop {
        let resolved = if let Some(cached) = cache.get(cur) {
            cached.clone()
        } else {
            let value = std::fs::canonicalize(cur).ok();
            cache.insert(cur.to_path_buf(), value.clone());
            value
        };
        if let Some(resolved_base) = resolved {
            if resolved_base == canonical_parent {
                return tail.last().cloned();
            }
            if let Ok(rel) = resolved_base.strip_prefix(canonical_parent) {
                if let Some(first) = rel.components().next() {
                    return Some(first.as_os_str().to_os_string());
                }
            }
            return None;
        }
        let name = cur.file_name()?.to_os_string();
        tail.push(name);
        cur = cur.parent()?;
    }
}

fn planned_first_components(parent_dir: &Path, planned_targets: &[PathBuf]) -> Vec<OsString> {
    let mut seen: HashSet<OsString> = HashSet::new();
    let mut out = Vec::new();
    let canonical_parent = std::fs::canonicalize(parent_dir).ok();
    let mut canonical_cache: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    for target in planned_targets {
        if let Ok(rel) = target.strip_prefix(parent_dir) {
            if let Some(first) = rel.components().next() {
                let name = first.as_os_str().to_os_string();
                if seen.insert(name.clone()) {
                    out.push(name);
                }
            }
        }
        if let Some(cp) = canonical_parent.as_deref() {
            if let Some(name) = resolve_target_under_parent(target, cp, &mut canonical_cache) {
                if seen.insert(name.clone()) {
                    out.push(name);
                }
            }
        }
    }
    out
}

fn matches_ascii_staging_name(child: &OsStr, candidate_name: &str) -> bool {
    child
        .to_string_lossy()
        .trim_end_matches(['.', ' '])
        .eq_ignore_ascii_case(candidate_name)
}

fn needs_fs_identity_probe(child: &OsStr) -> bool {
    let text = child.to_string_lossy();
    !text.is_ascii() || text.starts_with('.') || text.contains('~')
}

fn same_dir_entry(a: &Path, a_meta: &std::fs::Metadata, b: &Path) -> bool {
    let Ok(b_meta) = std::fs::symlink_metadata(b) else {
        return false;
    };
    if !b_meta.is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = a;
        a_meta.dev() == b_meta.dev() && a_meta.ino() == b_meta.ino()
    }
    #[cfg(not(unix))]
    {
        let _ = a_meta;
        match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(ca), Ok(cb)) => ca == cb,
            _ => false,
        }
    }
}

fn any_target_resolves_inside(candidate: &Path, planned_targets: &[PathBuf]) -> bool {
    let Ok(canonical_candidate) = std::fs::canonicalize(candidate) else {
        return false;
    };
    let mut cache: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    for target in planned_targets {
        let mut cur = target.as_path();
        loop {
            let resolved = if let Some(cached) = cache.get(cur) {
                cached.clone()
            } else {
                let value = std::fs::canonicalize(cur).ok();
                cache.insert(cur.to_path_buf(), value.clone());
                value
            };
            if let Some(resolved_base) = resolved {
                if resolved_base.starts_with(&canonical_candidate) {
                    return true;
                }
                break;
            }
            let Some(parent) = cur.parent() else {
                break;
            };
            if parent.as_os_str().is_empty() {
                break;
            }
            cur = parent;
        }
    }
    false
}

pub(crate) fn has_staging_owner_file(dir: &Path) -> bool {
    let owner = dir.join(STAGING_OWNER_FILE);
    std::fs::symlink_metadata(&owner)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_file())
}

pub(crate) struct StagingCleanupParts {
    path: PathBuf,
    pub(crate) canonical_path: Option<PathBuf>,
    token: String,
    pub(crate) record_path: Option<PathBuf>,
    pub(crate) record_file: Option<std::fs::File>,
    recorded_vol: Option<RecoveryVolumeId>,
}

fn cleanup_staging_sync(parts: StagingCleanupParts) {
    let target = parts.canonical_path.as_deref().unwrap_or(&parts.path);
    let can_discard_missing_record = || {
        parts.record_path.is_none()
            || (parts.canonical_path.is_some()
                && is_destination_volume_online(target, parts.recorded_vol.as_ref()))
    };
    let dir_removed = if target.as_os_str().is_empty() {
        true
    } else if parts.record_path.is_some()
        && parts.recorded_vol.is_some()
        && !is_destination_volume_online(target, parts.recorded_vol.as_ref())
    {
        false
    } else {
        match std::fs::symlink_metadata(target) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => can_discard_missing_record(),
            Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => {
                if parts.token.is_empty() {
                    false
                } else {
                    let owner_path = target.join(STAGING_OWNER_FILE);
                    match std::fs::symlink_metadata(&owner_path) {
                        Ok(m) if !m.file_type().is_symlink() && m.is_file() => {
                            match std::fs::read_to_string(&owner_path) {
                                Ok(owner) if owner == parts.token => {
                                    match remove_staging_dir(target) {
                                        Ok(()) => true,
                                        Err(err) if err.kind() == io::ErrorKind::NotFound => {
                                            can_discard_missing_record()
                                        }
                                        Err(_) => false,
                                    }
                                }
                                Ok(_) => can_discard_missing_record(),
                                Err(_) => false,
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {
                            can_discard_missing_record()
                        }
                        Ok(_) => can_discard_missing_record(),
                        Err(_) => false,
                    }
                }
            }
            Ok(_) => can_discard_missing_record(),
            Err(_) => false,
        }
    };
    if let Some(canonical) = parts.canonical_path {
        ACTIVE_STAGING_DIRS.lock().unwrap().remove(&canonical);
    }
    drop(parts.record_file);
    if let Some(record_path) = parts.record_path {
        if dir_removed {
            let _ = std::fs::remove_file(&record_path);
        }
        ACTIVE_STAGING_RECORDS.lock().unwrap().remove(&record_path);
    }
}

pub(crate) struct StagingDir {
    path: PathBuf,
    canonical_path: Option<PathBuf>,
    token: String,
    record_path: Option<PathBuf>,
    record_file: Option<std::fs::File>,
    recorded_vol: Option<RecoveryVolumeId>,
    cleaned: bool,
}

impl StagingDir {
    #[cfg(test)]
    pub(crate) async fn create_in(dest_dir: &Path, id: &str) -> Result<Self> {
        Self::create_for_targets(dest_dir, id, &[], None).await
    }

    #[cfg(test)]
    pub(crate) async fn create_for_targets(
        dest_dir: &Path,
        id: &str,
        planned_targets: &[PathBuf],
        records_dir: Option<&Path>,
    ) -> Result<Self> {
        let dest_dir = dest_dir.to_path_buf();
        let id = id.to_string();
        let planned_targets = planned_targets.to_vec();
        let records_dir = records_dir.map(Path::to_path_buf);
        tokio::task::spawn_blocking(move || {
            Self::create_for_targets_sync(&dest_dir, &id, &planned_targets, records_dir.as_deref())
        })
        .await
        .context("staging directory creation task failed")?
        .context("failed to create staging directory")
    }

    #[cfg(test)]
    fn create_for_targets_sync(
        dest_dir: &Path,
        id: &str,
        planned_targets: &[PathBuf],
        records_dir: Option<&Path>,
    ) -> io::Result<Self> {
        if !dest_dir.exists() {
            std::fs::create_dir_all(dest_dir)?;
        }
        let candidates = staging_parent_candidates(dest_dir, planned_targets);
        Self::create_in_candidates_sync(dest_dir, &candidates, id, planned_targets, records_dir)
    }

    fn create_in_candidates_sync(
        dest_dir: &Path,
        candidates: &[PathBuf],
        id: &str,
        planned_targets: &[PathBuf],
        records_dir: Option<&Path>,
    ) -> io::Result<Self> {
        let mut first_err: Option<io::Error> = None;
        for parent in candidates {
            match Self::create_in_parent_sync(parent, id, planned_targets, records_dir) {
                Ok(staging) => return Ok(staging),
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
        }
        Err(first_err.unwrap_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("no writable staging directory under {}", dest_dir.display()),
            )
        }))
    }

    pub(crate) fn create_in_parent_sync(
        parent_dir: &Path,
        id: &str,
        planned_targets: &[PathBuf],
        records_dir: Option<&Path>,
    ) -> io::Result<Self> {
        let planned_children = planned_first_components(parent_dir, planned_targets);
        let probe_children: Vec<&OsStr> = planned_children
            .iter()
            .map(OsString::as_os_str)
            .filter(|child| needs_fs_identity_probe(child))
            .collect();
        let builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = builder;
            builder.mode(0o700);
            builder
        };
        let max_attempts = planned_children.len().saturating_add(1024);
        for _ in 0..max_attempts {
            let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
            let name = format!("{STAGING_PREFIX}{id}-{seq}");
            if planned_children
                .iter()
                .any(|child| matches_ascii_staging_name(child, &name))
            {
                continue;
            }
            let candidate = parent_dir.join(&name);
            match builder.create(&candidate) {
                Ok(()) => {}
                Err(err) if is_existing_entry_error(&err, &candidate) => continue,
                Err(err) => return Err(err),
            }
            if !probe_children.is_empty() {
                let collides = std::fs::symlink_metadata(&candidate)
                    .ok()
                    .is_some_and(|meta| {
                        probe_children
                            .iter()
                            .any(|child| same_dir_entry(&candidate, &meta, &parent_dir.join(child)))
                    });
                if collides {
                    let _ = std::fs::remove_dir(&candidate);
                    continue;
                }
            }
            if !planned_targets.is_empty()
                && any_target_resolves_inside(&candidate, planned_targets)
            {
                let _ = std::fs::remove_dir(&candidate);
                continue;
            }
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let token = format!("{}-{id}-{seq}-{nanos}", std::process::id());
            if let Err(err) = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(candidate.join(STAGING_OWNER_FILE))
                .and_then(|mut f| f.write_all(token.as_bytes()))
            {
                let _ = std::fs::remove_dir_all(&candidate);
                return Err(err);
            }
            if let Err(err) = probe_atomic_noreplace_in_dir(&candidate) {
                let _ = std::fs::remove_dir_all(&candidate);
                return Err(err);
            }
            let canonical_path = std::fs::canonicalize(&candidate).ok();
            let (record_path, record_file, recorded_vol) = match records_dir {
                Some(records_dir) => {
                    let stage_for_record = canonical_path.as_deref().unwrap_or(&candidate);
                    match register_staging_record(records_dir, id, seq, &token, stage_for_record) {
                        Ok((record_path, record_file, recorded_vol)) => {
                            (Some(record_path), Some(record_file), recorded_vol)
                        }
                        Err(err) => {
                            let _ = std::fs::remove_dir_all(stage_for_record);
                            return Err(err);
                        }
                    }
                }
                None => (None, None, None),
            };
            if let Some(canonical) = canonical_path.as_ref() {
                ACTIVE_STAGING_DIRS
                    .lock()
                    .unwrap()
                    .insert(canonical.clone());
            }
            return Ok(Self {
                path: candidate,
                canonical_path,
                token,
                record_path,
                record_file,
                recorded_vol,
                cleaned: false,
            });
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "too many colliding staging directories in {}",
                parent_dir.display()
            ),
        ))
    }

    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn file_path(&self, idx: usize) -> PathBuf {
        self.path.join(idx.to_string())
    }

    #[cfg(test)]
    pub(crate) async fn cleanup(mut self) {
        let parts = self.take_cleanup_parts();
        let _ = tokio::task::spawn_blocking(move || {
            cleanup_staging_sync(parts);
        })
        .await;
    }

    pub(crate) fn take_cleanup_parts(&mut self) -> StagingCleanupParts {
        self.cleaned = true;
        StagingCleanupParts {
            path: std::mem::take(&mut self.path),
            canonical_path: self.canonical_path.take(),
            token: std::mem::take(&mut self.token),
            record_path: self.record_path.take(),
            record_file: self.record_file.take(),
            recorded_vol: self.recorded_vol.take(),
        }
    }
}

pub(crate) struct StagingPool {
    stages: Vec<StagingDir>,
}

impl StagingPool {
    pub(crate) async fn create_for_targets(
        dest_dir: &Path,
        id: &str,
        planned_targets: &[PathBuf],
        records_dir: Option<&Path>,
    ) -> Result<(Self, Vec<PathBuf>)> {
        let dest_dir = dest_dir.to_path_buf();
        let id = id.to_string();
        let planned_targets = planned_targets.to_vec();
        let records_dir = records_dir.map(Path::to_path_buf);
        tokio::task::spawn_blocking(move || {
            Self::create_for_targets_sync(&dest_dir, &id, &planned_targets, records_dir.as_deref())
        })
        .await
        .context("staging directory creation task failed")?
        .context("failed to create staging directory")
    }

    fn create_for_targets_sync(
        dest_dir: &Path,
        id: &str,
        planned_targets: &[PathBuf],
        records_dir: Option<&Path>,
    ) -> io::Result<(Self, Vec<PathBuf>)> {
        if planned_targets.is_empty() {
            return Ok((Self { stages: Vec::new() }, Vec::new()));
        }
        if !dest_dir.exists() {
            std::fs::create_dir_all(dest_dir)?;
        }

        let mut volume_cache: HashMap<PathBuf, Option<VolumeKey>> = HashMap::new();
        let mut group_order: Vec<Option<VolumeKey>> = Vec::new();
        let mut groups: HashMap<Option<VolumeKey>, Vec<(usize, PathBuf, PathBuf)>> = HashMap::new();

        for (idx, target) in planned_targets.iter().enumerate() {
            let parent = target
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(dest_dir);
            let existing = deepest_existing_dir(parent).unwrap_or_else(|| dest_dir.to_path_buf());
            let vol = volume_cache
                .entry(existing.clone())
                .or_insert_with(|| volume_key(&existing))
                .clone();
            if !groups.contains_key(&vol) {
                group_order.push(vol.clone());
            }
            groups
                .entry(vol)
                .or_default()
                .push((idx, target.clone(), existing));
        }

        let mut stages = Vec::with_capacity(group_order.len());
        let mut staged_paths = vec![PathBuf::new(); planned_targets.len()];
        for vol in group_order {
            let Some(items) = groups.remove(&vol) else {
                continue;
            };
            let group_targets: Vec<PathBuf> = items.iter().map(|(_, t, _)| t.clone()).collect();
            let existing_parents: Vec<PathBuf> = items.iter().map(|(_, _, e)| e.clone()).collect();
            let candidates = staging_parent_candidates_for_volume(
                dest_dir,
                &group_targets,
                &existing_parents,
                vol.as_ref(),
                &mut volume_cache,
            );
            let stage = StagingDir::create_in_candidates_sync(
                dest_dir,
                &candidates,
                id,
                planned_targets,
                records_dir,
            )?;
            for (idx, _, _) in items {
                staged_paths[idx] = stage.file_path(idx);
            }
            stages.push(stage);
        }

        Ok((Self { stages }, staged_paths))
    }

    pub(crate) async fn cleanup(mut self) {
        let parts: Vec<_> = self
            .stages
            .iter_mut()
            .map(StagingDir::take_cleanup_parts)
            .collect();
        if parts.is_empty() {
            return;
        }
        let _ = tokio::task::spawn_blocking(move || {
            for parts in parts {
                cleanup_staging_sync(parts);
            }
        })
        .await;
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        if self.cleaned {
            return;
        }
        let parts = self.take_cleanup_parts();
        cleanup_staging_sync(parts);
    }
}

pub(crate) fn is_existing_entry_error(err: &io::Error, path: &Path) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::AlreadyExists | io::ErrorKind::IsADirectory
    ) || (err.kind() == io::ErrorKind::PermissionDenied && std::fs::symlink_metadata(path).is_ok())
}

#[cfg(test)]
mod tests;
