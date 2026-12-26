use std::path::Path;

#[cfg(unix)]
use super::bt::bencode::{encode_to_vec, Value};
use super::{BtTuning, TorrentEngine};

#[cfg(unix)]
pub(super) fn v1_torrent(name: &str, files: &[(&[&str], &[u8])]) -> Vec<u8> {
    let entries = files
        .iter()
        .map(|(path, body)| {
            Value::Dict(vec![
                (b"length".to_vec(), Value::Int(body.len() as i64)),
                (
                    b"path".to_vec(),
                    Value::List(
                        path.iter()
                            .map(|c| Value::Bytes(c.as_bytes().to_vec()))
                            .collect(),
                    ),
                ),
            ])
        })
        .collect();
    let total: usize = files.iter().map(|(_, body)| body.len()).sum();
    let info = Value::Dict(vec![
        (b"files".to_vec(), Value::List(entries)),
        (b"name".to_vec(), Value::Bytes(name.as_bytes().to_vec())),
        (b"piece length".to_vec(), Value::Int(16384)),
        (
            b"pieces".to_vec(),
            Value::Bytes(vec![0; 20 * total.div_ceil(16384).max(1)]),
        ),
    ]);
    encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]))
}

pub(super) async fn quiet_engine(dir: &Path) -> TorrentEngine {
    let tuning = BtTuning {
        enable_upnp: Some(false),
        enable_lsd: Some(false),
        ..Default::default()
    };
    TorrentEngine::new_with_tuning(dir, tuning).await.unwrap()
}
