use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use tokio::io::AsyncReadExt;

use super::bt;
use crate::engine::options::json_bool;

const MAX_SAVED_METADATA_BYTES: u64 = 16 * 1024 * 1024;

pub(super) async fn load_saved(
    magnet_uri: &str,
    options: &Map<String, Value>,
    output_dir: &Path,
) -> Option<Vec<u8>> {
    if !options
        .get("bt-load-saved-metadata")
        .and_then(json_bool)
        .unwrap_or(false)
    {
        return None;
    }
    let magnet = bt::Magnet::parse(magnet_uri).ok()?;
    let want = magnet.info_hash();
    let want_v2 = magnet.info_hash_v2();
    let name = format!("{}.torrent", want.to_hex());
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(dir) = options.get("dir").and_then(Value::as_str) {
        dirs.push(PathBuf::from(dir));
    }
    dirs.push(output_dir.to_path_buf());
    for dir in dirs {
        let file = match tokio::fs::File::open(dir.join(&name)).await {
            Ok(file) => file,
            Err(_) => continue,
        };
        let mut bytes = Vec::new();
        if file
            .take(MAX_SAVED_METADATA_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .is_err()
            || bytes.len() as u64 > MAX_SAVED_METADATA_BYTES
        {
            continue;
        }
        let Ok(meta) = bt::parse_torrent(&bytes) else {
            continue;
        };
        if meta.info_hash == want && want_v2.is_none_or(|v2| meta.info_hash_v2 == Some(v2)) {
            tracing::info!("Using saved torrent metadata from {}", dir.display());
            return Some(bytes);
        }
    }
    None
}

pub(super) fn save_if_asked(
    bytes: &[u8],
    options: &Map<String, Value>,
    output_dir: &Path,
) -> Option<tokio::task::JoinHandle<()>> {
    let save_metadata = options
        .get("bt-save-metadata")
        .and_then(json_bool)
        .unwrap_or(false);
    if !save_metadata {
        return None;
    }
    let dir = options
        .get("dir")
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| output_dir.to_str().unwrap_or("."));
    let meta = bt::parse_torrent(bytes).ok()?;
    let path = Path::new(dir).join(format!("{}.torrent", meta.info_hash.to_hex()));
    let bytes = bytes.to_vec();
    Some(tokio::spawn(async move {
        if let Some(parent) = path.parent() {
            if let Err(e) = tokio::fs::create_dir_all(parent).await {
                tracing::warn!("Failed to create metadata dir {}: {}", parent.display(), e);
            }
        }
        match tokio::fs::write(&path, bytes).await {
            Ok(()) => tracing::info!("Saved torrent metadata to {}", path.display()),
            Err(e) => tracing::warn!(
                "Failed to save torrent metadata to {}: {}",
                path.display(),
                e
            ),
        }
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn pure_v2_torrent_bytes(name: &str) -> Vec<u8> {
        use bt::bencode::{encode_to_vec, Value};
        let leaf = Value::Dict(vec![(
            Vec::new(),
            Value::Dict(vec![
                (b"length".to_vec(), Value::Int(100)),
                (b"pieces root".to_vec(), Value::Bytes(vec![3u8; 32])),
            ]),
        )]);
        let info = Value::Dict(vec![
            (
                b"file tree".to_vec(),
                Value::Dict(vec![(name.as_bytes().to_vec(), leaf)]),
            ),
            (b"meta version".to_vec(), Value::Int(2)),
            (b"name".to_vec(), Value::Bytes(name.as_bytes().to_vec())),
            (b"piece length".to_vec(), Value::Int(16384)),
        ]);
        encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]))
    }

    fn saved_metadata_options(dir: &Path) -> Map<String, Value> {
        let mut options = Map::new();
        options.insert("bt-save-metadata".into(), json!(true));
        options.insert("bt-load-saved-metadata".into(), json!(true));
        options.insert("dir".into(), json!(dir.to_str().unwrap()));
        options
    }

    #[tokio::test]
    async fn saved_metadata_is_reused_for_a_v2_only_magnet() {
        let bytes = pure_v2_torrent_bytes("saved-v2");
        let meta = bt::parse_torrent(&bytes).unwrap();
        assert!(meta.info_hash_v2.is_some());
        let dir = tempfile::tempdir().unwrap();
        let options = saved_metadata_options(dir.path());
        save_if_asked(&bytes, &options, dir.path())
            .unwrap()
            .await
            .unwrap();

        let magnet = format!(
            "magnet:?xt=urn:btmh:1220{}",
            meta.info_hash_v2.unwrap().to_hex()
        );
        let loaded = load_saved(&magnet, &options, dir.path()).await;
        assert_eq!(loaded.as_deref(), Some(bytes.as_slice()));
    }

    #[tokio::test]
    async fn saved_v2_metadata_under_the_wrong_name_is_not_trusted() {
        let bytes = pure_v2_torrent_bytes("saved-v2");
        let other = pure_v2_torrent_bytes("some-other-v2");
        let meta = bt::parse_torrent(&bytes).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let options = saved_metadata_options(dir.path());
        std::fs::write(
            dir.path()
                .join(format!("{}.torrent", meta.info_hash.to_hex())),
            &other,
        )
        .unwrap();

        let magnet = format!(
            "magnet:?xt=urn:btmh:1220{}",
            meta.info_hash_v2.unwrap().to_hex()
        );
        assert!(load_saved(&magnet, &options, dir.path()).await.is_none());
    }
}
