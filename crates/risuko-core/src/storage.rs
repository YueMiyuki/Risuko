use std::path::PathBuf;

use risuko_engine::traits::{write_file_atomically, StorageBackend};
use serde_json::Value;

pub struct AppStorage {
    dir: PathBuf,
}

impl AppStorage {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn path_for(&self, key: &str) -> Result<PathBuf, String> {
        if key.is_empty() || key == "." || key == ".." || key.contains(['/', '\\', '\0', ':']) {
            return Err(format!("invalid storage key: {key:?}"));
        }
        let mut comps = std::path::Path::new(key).components();
        match (comps.next(), comps.next()) {
            (Some(std::path::Component::Normal(_)), None) => Ok(self.dir.join(key)),
            _ => Err(format!("invalid storage key: {key:?}")),
        }
    }

    fn move_corrupt_aside(&self, key: &str, path: &std::path::Path, reason: &str) {
        let aside = self.dir.join(format!("{key}.corrupt-{}", unix_secs()));
        match std::fs::rename(path, &aside) {
            Ok(()) => tracing::warn!(
                "{} could not be parsed ({reason}); moved it to {}",
                path.display(),
                aside.display()
            ),
            Err(rename_err) => tracing::warn!(
                "{} could not be parsed ({reason}) and could not be moved to {}: {rename_err}",
                path.display(),
                aside.display()
            ),
        }
    }
}

fn unix_secs() -> u64 {
    risuko_util::now_secs()
}

impl StorageBackend for AppStorage {
    fn load(&self, key: &str) -> Result<Option<Value>, String> {
        let path = self.path_for(key)?;
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("Failed to read {}: {e}", path.display())),
        };
        let mut value: Value = match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(e) => {
                self.move_corrupt_aside(key, &path, &e.to_string());
                return Err(format!("Failed to parse {}: {e}", path.display()));
            }
        };
        match value.get_mut("data").map(Value::take) {
            Some(data) => Ok(Some(data)),
            None => {
                self.move_corrupt_aside(key, &path, "missing data envelope");
                Err(format!(
                    "Failed to parse {}: missing data envelope",
                    path.display()
                ))
            }
        }
    }

    fn save(&self, key: &str, value: &Value) -> Result<(), String> {
        #[derive(serde::Serialize)]
        struct Envelope<'a> {
            data: &'a Value,
        }
        let path = self.path_for(key)?;
        let data = serde_json::to_vec(&Envelope { data: value })
            .map_err(|e| format!("Failed to serialize: {e}"))?;
        write_file_atomically(&path, &data)
    }

    fn save_json(&self, key: &str, json: &[u8]) -> Result<(), String> {
        let path = self.path_for(key)?;
        let data = [br#"{"data":"#.as_slice(), json, b"}"].concat();
        write_file_atomically(&path, &data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn save_load_round_trip_uses_envelope() {
        let dir = tempfile::tempdir().unwrap();
        let storage = AppStorage::new(dir.path().to_path_buf());
        let val = json!({"k": [1, 2, 3]});
        storage.save("upload-sinks", &val).unwrap();
        let raw: Value =
            serde_json::from_slice(&std::fs::read(dir.path().join("upload-sinks")).unwrap())
                .unwrap();
        assert_eq!(raw, json!({"data": val}));
        assert_eq!(storage.load("upload-sinks").unwrap(), Some(val));
    }

    #[test]
    fn serialized_saves_write_the_same_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let storage = AppStorage::new(dir.path().to_path_buf());
        let value = json!({"data": {"a": 1, "b": [2]}});
        storage.save("value", &value).unwrap();
        storage
            .save_json("bytes", &serde_json::to_vec(&value).unwrap())
            .unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("bytes")).unwrap(),
            std::fs::read(dir.path().join("value")).unwrap()
        );
    }

    #[test]
    fn corrupt_file_is_renamed_aside() {
        let dir = tempfile::tempdir().unwrap();
        let storage = AppStorage::new(dir.path().to_path_buf());
        std::fs::write(dir.path().join("broken"), b"{not json").unwrap();
        assert!(storage.load("broken").is_err());
        assert!(!dir.path().join("broken").exists());
        let moved = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("broken.corrupt-")
            });
        assert!(moved);
    }

    #[test]
    fn rejects_path_traversal_keys() {
        let dir = tempfile::tempdir().unwrap();
        let storage = AppStorage::new(dir.path().to_path_buf());
        for bad in ["", ".", "..", "a/b", "a\\b", "a\0b", "C:foo", "foo:bar"] {
            assert!(storage.load(bad).is_err(), "{bad} should fail load");
            assert!(
                storage.save(bad, &json!(1)).is_err(),
                "{bad} should fail save"
            );
        }
    }

    #[test]
    fn valid_json_missing_data_envelope_is_moved_aside_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        let storage = AppStorage::new(dir.path().to_path_buf());
        std::fs::write(dir.path().join("no_env"), br#"{"other": 1}"#).unwrap();
        assert!(storage.load("no_env").is_err());
        assert!(!dir.path().join("no_env").exists());
        let moved = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("no_env.corrupt-")
            });
        assert!(moved);
    }
}
