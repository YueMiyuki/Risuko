use super::*;

pub(super) fn parse_whole_checksum_option(
    options: &Map<String, Value>,
) -> Result<Option<super::hasher::WholeChecksum>, String> {
    match options.get("checksum").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => super::hasher::WholeChecksum::parse(s.trim()).map(Some),
        _ => Ok(None),
    }
}

pub(super) fn parse_piece_checksums_option(
    options: &Map<String, Value>,
) -> Result<Option<super::hasher::PieceChecksums>, String> {
    match options.get("piece-checksums").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => super::hasher::PieceChecksums::parse(s.trim()).map(Some),
        _ => Ok(None),
    }
}

async fn verify_whole_file(
    path: &Path,
    expected: &super::hasher::WholeChecksum,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let path = path.to_path_buf();
    let expected = expected.clone();
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        use std::io::Read;
        let mut f = std::fs::File::open(&path).map_err(|e| format!("open for verify: {e}"))?;
        let mut hasher = super::hasher::Hasher::new(expected.algo);
        let mut buf = vec![0u8; 1024 * 1024];
        loop {
            if cancel.is_cancelled() {
                return Err(VERIFY_CANCELLED.to_string());
            }
            let n = f
                .read(&mut buf)
                .map_err(|e| format!("read for verify: {e}"))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let got = hasher.finalize_hex();
        if expected.matches(&got) {
            Ok(())
        } else {
            Err(format!(
                "checksum mismatch ({}): expected {}, got {}",
                expected.algo.name(),
                expected.hex,
                got
            ))
        }
    })
    .await
    .map_err(|e| format!("verify task panicked: {e}"))?
}

async fn verify_piece_checksums(
    path: &Path,
    content_length: u64,
    expected: &super::hasher::PieceChecksums,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let expected_count = content_length.div_ceil(PIECE_SIZE) as usize;
    if expected.hexes.len() != expected_count {
        return Err(format!(
            "piece-checksums count mismatch: got {} hashes for {} pieces",
            expected.hexes.len(),
            expected_count
        ));
    }
    let path = path.to_path_buf();
    let expected = expected.clone();
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        use std::io::Read;
        let mut f = std::fs::File::open(&path).map_err(|e| format!("open for verify: {e}"))?;
        let piece_size = PIECE_SIZE as usize;
        let mut buf = vec![0u8; piece_size];
        for (i, want) in expected.hexes.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(VERIFY_CANCELLED.to_string());
            }
            let offset = i as u64 * PIECE_SIZE;
            let remaining = content_length.saturating_sub(offset) as usize;
            let take = remaining.min(piece_size);
            f.read_exact(&mut buf[..take])
                .map_err(|e| format!("read piece {i}: {e}"))?;
            let mut hasher = super::hasher::Hasher::new(expected.algo);
            hasher.update(&buf[..take]);
            let got = hasher.finalize_hex();
            if !want.eq_ignore_ascii_case(&got) {
                return Err(format!(
                    "piece {} checksum mismatch ({}): expected {}, got {}",
                    i,
                    expected.algo.name(),
                    want,
                    got
                ));
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("verify task panicked: {e}"))?
}

async fn verify_pieces_and_whole(
    path: &Path,
    content_length: u64,
    piece_expected: &super::hasher::PieceChecksums,
    whole_expected: &super::hasher::WholeChecksum,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let expected_count = content_length.div_ceil(PIECE_SIZE) as usize;
    if piece_expected.hexes.len() != expected_count {
        return Err(format!(
            "piece-checksums count mismatch: got {} hashes for {} pieces",
            piece_expected.hexes.len(),
            expected_count
        ));
    }
    let path = path.to_path_buf();
    let piece_expected = piece_expected.clone();
    let whole_expected = whole_expected.clone();
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        use std::io::Read;
        let mut f = std::fs::File::open(&path).map_err(|e| format!("open for verify: {e}"))?;
        let piece_size = PIECE_SIZE as usize;
        let mut buf = vec![0u8; piece_size];
        let mut whole_hasher = super::hasher::Hasher::new(whole_expected.algo);
        for (i, want) in piece_expected.hexes.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(VERIFY_CANCELLED.to_string());
            }
            let offset = i as u64 * PIECE_SIZE;
            let remaining = content_length.saturating_sub(offset) as usize;
            let take = remaining.min(piece_size);
            f.read_exact(&mut buf[..take])
                .map_err(|e| format!("read piece {i}: {e}"))?;
            whole_hasher.update(&buf[..take]);
            let mut hasher = super::hasher::Hasher::new(piece_expected.algo);
            hasher.update(&buf[..take]);
            let got = hasher.finalize_hex();
            if !want.eq_ignore_ascii_case(&got) {
                return Err(format!(
                    "piece {} checksum mismatch ({}): expected {}, got {}",
                    i,
                    piece_expected.algo.name(),
                    want,
                    got
                ));
            }
        }
        loop {
            if cancel.is_cancelled() {
                return Err(VERIFY_CANCELLED.to_string());
            }
            let n = f
                .read(&mut buf)
                .map_err(|e| format!("read for verify: {e}"))?;
            if n == 0 {
                break;
            }
            whole_hasher.update(&buf[..n]);
        }
        let got = whole_hasher.finalize_hex();
        if whole_expected.matches(&got) {
            Ok(())
        } else {
            Err(format!(
                "checksum mismatch ({}): expected {}, got {}",
                whole_expected.algo.name(),
                whole_expected.hex,
                got
            ))
        }
    })
    .await
    .map_err(|e| format!("verify task panicked: {e}"))?
}

pub(super) async fn verify_output(
    path: &Path,
    content_length: u64,
    piece_checksums: &Option<super::hasher::PieceChecksums>,
    whole_checksum: &Option<super::hasher::WholeChecksum>,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let discard = |what: &str, e: String| {
        if e != VERIFY_CANCELLED {
            tracing::warn!("{what} failed, deleting output: {e}");
            let _ = fs::remove_file(path);
        }
        e
    };
    if let (Some(piece_expected), Some(whole_expected)) = (piece_checksums, whole_checksum) {
        return verify_pieces_and_whole(
            path,
            content_length,
            piece_expected,
            whole_expected,
            cancel,
        )
        .await
        .map_err(|e| discard("integrity check", e));
    }
    if let Some(expected) = piece_checksums {
        verify_piece_checksums(path, content_length, expected, cancel)
            .await
            .map_err(|e| discard("piece checksum", e))?;
    }
    if let Some(expected) = whole_checksum {
        verify_whole_file(path, expected, cancel)
            .await
            .map_err(|e| discard("integrity check", e))?;
    }
    Ok(())
}

pub(crate) async fn verify_checksum_option(
    path: &Path,
    options: &Map<String, Value>,
) -> Result<(), String> {
    let whole_checksum = parse_whole_checksum_option(options)?;
    verify_output(path, 0, &None, &whole_checksum, &CancellationToken::new()).await
}

pub(super) async fn verify_part(
    part_path: &Path,
    integrity: (
        &Option<super::hasher::PieceChecksums>,
        &Option<super::hasher::WholeChecksum>,
    ),
    cancel: &CancellationToken,
) -> Result<(), String> {
    if integrity.0.is_none() && integrity.1.is_none() {
        return Ok(());
    }
    let len = match fs::metadata(part_path) {
        Ok(meta) => meta.len(),
        Err(e) => {
            let _ = fs::remove_file(part_path);
            return Err(format!("stat for verify: {e}"));
        }
    };
    verify_output(part_path, len, integrity.0, integrity.1, cancel).await
}

#[cfg(test)]
mod tests;
