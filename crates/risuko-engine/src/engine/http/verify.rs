use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::error::HttpError;
use super::PIECE_SIZE;
use crate::engine::hasher::{Hasher, PieceChecksums, WholeChecksum};

#[derive(Clone, Default)]
pub(super) struct Integrity {
    whole: Option<WholeChecksum>,
    pieces: Option<PieceChecksums>,
}

impl Integrity {
    pub(super) fn parse(options: &Map<String, Value>) -> Result<Self, String> {
        let text = |name: &str| {
            options
                .get(name)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
        };
        Ok(Self {
            whole: text("checksum").map(WholeChecksum::parse).transpose()?,
            pieces: text("piece-checksums")
                .map(PieceChecksums::parse)
                .transpose()?,
        })
    }

    pub(super) fn is_empty(&self) -> bool {
        self.whole.is_none() && self.pieces.is_none()
    }

    // A file that does not match is removed, one whose check was cancelled stays
    pub(super) async fn verify(
        &self,
        path: &Path,
        cancel: &CancellationToken,
    ) -> Result<(), HttpError> {
        if self.is_empty() {
            return Ok(());
        }
        let (checks, file, token) = (self.clone(), path.to_path_buf(), cancel.clone());
        let checked = tokio::task::spawn_blocking(move || checks.read(&file, &token))
            .await
            .map_err(|e| HttpError::Failed(format!("verify task panicked: {e}")))?;
        match checked {
            Err(e) if e != HttpError::Cancelled => {
                tracing::warn!("Integrity check failed, deleting output: {e}");
                let _ = std::fs::remove_file(path);
                Err(e)
            }
            checked => checked,
        }
    }

    fn read(&self, path: &Path, cancel: &CancellationToken) -> Result<(), HttpError> {
        let mut file = File::open(path).map_err(|e| format!("open for verify: {e}"))?;
        if let Some(pieces) = &self.pieces {
            let length = file
                .metadata()
                .map_err(|e| format!("stat for verify: {e}"))?
                .len();
            let expected = length.div_ceil(PIECE_SIZE);
            if pieces.hexes.len() as u64 != expected {
                return Err(HttpError::Failed(format!(
                    "piece-checksums count mismatch: got {} hashes for {expected} pieces",
                    pieces.hexes.len(),
                )));
            }
        }
        let mut whole = self.whole.as_ref().map(|sum| Hasher::new(sum.algo));
        let mut block = vec![0u8; PIECE_SIZE as usize];
        for index in 0.. {
            if cancel.is_cancelled() {
                return Err(HttpError::Cancelled);
            }
            let mut filled = 0;
            while filled < block.len() {
                match file.read(&mut block[filled..]) {
                    Ok(0) => break,
                    Ok(read) => filled += read,
                    Err(e) => return Err(format!("read for verify: {e}").into()),
                }
            }
            if filled == 0 {
                break;
            }
            if let Some(whole) = &mut whole {
                whole.update(&block[..filled]);
            }
            if let Some(pieces) = &self.pieces {
                let mut hasher = Hasher::new(pieces.algo);
                hasher.update(&block[..filled]);
                let got = hasher.finalize_hex();
                let want = pieces.hexes.get(index).map_or("", String::as_str);
                if !want.eq_ignore_ascii_case(&got) {
                    return Err(HttpError::Failed(format!(
                        "piece {index} checksum mismatch ({}): expected {want}, got {got}",
                        pieces.algo.name(),
                    )));
                }
            }
        }
        if let (Some(hasher), Some(sum)) = (whole, &self.whole) {
            let got = hasher.finalize_hex();
            if !sum.matches(&got) {
                return Err(HttpError::Failed(format!(
                    "checksum mismatch ({}): expected {}, got {got}",
                    sum.algo.name(),
                    sum.hex,
                )));
            }
        }
        Ok(())
    }
}

pub(crate) async fn verify_checksum_option(
    path: &Path,
    options: &Map<String, Value>,
    cancel: &CancellationToken,
) -> Result<(), String> {
    Integrity::parse(options)?
        .verify(path, cancel)
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests;
