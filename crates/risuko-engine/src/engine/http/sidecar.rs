use super::*;

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct PieceProgress {
    pub(super) i: u32,
    pub(super) c: u32,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct ChunkMeta {
    pub(super) version: u32,
    pub(super) content_length: u64,
    pub(super) piece_size: u32,
    pub(super) etag: Option<String>,
    #[serde(default)]
    pub(super) last_modified: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) origin: Option<String>,
    pub(super) pieces: Vec<PieceProgress>,
}

impl ChunkMeta {
    pub(super) fn validated_elsewhere(&self, origin: &Option<String>) -> bool {
        has_resume_validator(&self.etag, &self.last_modified)
            && matches!((&self.origin, origin), (Some(saved), Some(current)) if saved != current)
    }
}

pub(super) fn chunk_meta_path(part_path: &Path) -> PathBuf {
    let mut p = part_path.as_os_str().to_owned();
    p.push(CHUNK_META_SUFFIX);
    PathBuf::from(p)
}

#[cfg(test)]
fn save_piece_meta(
    part_path: &Path,
    queue: &PieceQueue,
    content_length: u64,
    etag: &Option<String>,
    last_modified: &Option<String>,
    origin: &Option<String>,
) {
    let meta = snapshot_piece_meta(queue, content_length, etag, last_modified, origin);
    write_piece_meta(part_path, &meta).unwrap();
}

pub(super) fn snapshot_piece_meta(
    queue: &PieceQueue,
    content_length: u64,
    etag: &Option<String>,
    last_modified: &Option<String>,
    origin: &Option<String>,
) -> ChunkMeta {
    let pieces: Vec<PieceProgress> = if has_resume_validator(etag, last_modified) {
        queue
            .pieces
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                let c = p.completed.load(Ordering::Relaxed);
                if c == 0 {
                    None
                } else {
                    Some(PieceProgress { i: i as u32, c })
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    ChunkMeta {
        version: META_VERSION,
        content_length,
        piece_size: queue.piece_size as u32,
        etag: etag.clone(),
        last_modified: last_modified.clone(),
        origin: origin.clone(),
        pieces,
    }
}

pub(super) fn write_piece_meta(part_path: &Path, meta: &ChunkMeta) -> std::io::Result<()> {
    let path = chunk_meta_path(part_path);
    if !has_resume_validator(&meta.etag, &meta.last_modified) && path.exists() {
        return Ok(());
    }
    let json = serde_json::to_string(meta).map_err(std::io::Error::other)?;
    crate::traits::write_file_atomically(&path, json.as_bytes()).map_err(std::io::Error::other)
}

pub(super) fn load_piece_meta(
    part_path: &Path,
    content_length: u64,
    etag: &Option<String>,
    last_modified: &Option<String>,
    origin: &Option<String>,
) -> Option<ChunkMeta> {
    let path = chunk_meta_path(part_path);
    let data = fs::read_to_string(&path).ok()?;
    let mut meta: ChunkMeta = serde_json::from_str(&data).ok()?;
    if meta.version != META_VERSION
        || meta.content_length != content_length
        || !(PIECE_SIZE..=MAX_PIECE_SIZE).contains(&u64::from(meta.piece_size))
    {
        let _ = fs::remove_file(&path);
        return None;
    }

    let file_len = match fs::metadata(part_path) {
        Ok(m) if m.len() <= content_length => m.len(),
        _ => {
            let _ = fs::remove_file(&path);
            return None;
        }
    };

    let saved_strong = meta.etag.as_deref().is_some_and(is_strong_etag);
    let current_strong = etag.as_deref().is_some_and(is_strong_etag);
    let validators_match = match (saved_strong, current_strong) {
        (true, true) => matches!(
            (&meta.etag, etag),
            (Some(saved), Some(current)) if etags_strongly_equal(saved, current)
        ),
        (false, false) => {
            matches!((&meta.last_modified, last_modified), (Some(a), Some(b)) if a == b)
        }
        _ => false,
    };
    if !validators_match && !meta.validated_elsewhere(origin) {
        let _ = fs::remove_file(&path);
        return None;
    }

    let piece_size = u64::from(meta.piece_size);
    for pp in &mut meta.pieces {
        let offset = u64::from(pp.i) * piece_size;
        let on_disk = file_len.saturating_sub(offset).min(u64::from(u32::MAX)) as u32;
        pp.c = pp.c.min(on_disk);
    }
    meta.pieces.retain(|pp| pp.c > 0);

    Some(meta)
}

pub(super) fn delete_chunk_meta(part_path: &Path) {
    let path = chunk_meta_path(part_path);
    let _ = fs::remove_file(&path);
    let mut tmp = path.into_os_string();
    tmp.push(".tmp");
    let _ = fs::remove_file(tmp);
}

fn truncate_oversized_part(file: &fs::File, content_length: u64) -> std::io::Result<()> {
    if file.metadata()?.len() > content_length {
        file.set_len(content_length)?;
    }
    Ok(())
}

// The sidecar goes first: a full-length part without one looks complete to a single-connection resume
pub(super) fn preallocate_part(
    file: &fs::File,
    part_path: &Path,
    meta: &ChunkMeta,
    pieced: bool,
    allocate: impl FnOnce(&fs::File) -> std::io::Result<()>,
) -> std::io::Result<()> {
    truncate_oversized_part(file, meta.content_length)?;
    let before = file.metadata()?.len();
    let had_sidecar = chunk_meta_path(part_path).exists();
    if let Err(e) = write_piece_meta(part_path, meta) {
        if !had_sidecar {
            // Only a single-connection part may stay, any other could have holes
            if pieced || before >= meta.content_length {
                let _ = file.set_len(0);
            }
            return Err(std::io::Error::other(format!("{NO_PIECE_RECORD}: {e}")));
        }
    }
    allocate(file).inspect_err(|_| {
        if !had_sidecar && file.set_len(before).is_ok() {
            delete_chunk_meta(part_path);
        }
    })
}

#[cfg(test)]
mod tests;
