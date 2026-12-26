use std::path::Path;

use serde_json::{Map, Value};

use risuko_cli::{note, say, CliResult};
use risuko_engine::config::defaults;
use risuko_engine::config::keys::{self, KeyScope};
use risuko_engine::standalone::load_config;

#[derive(clap::Args)]
pub struct ConfigCommand {
    #[command(subcommand)]
    pub action: ConfigAction,
}

#[derive(clap::Subcommand)]
pub enum ConfigAction {
    /// Get a config value
    Get {
        /// Config key
        key: String,
    },
    /// Set a config value
    Set {
        /// Config key
        key: String,
        /// Config value (JSON)
        value: String,
    },
    /// List all config values
    List {
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
}

pub fn run(config_dir: &Path, command: ConfigCommand) -> CliResult {
    match command.action {
        ConfigAction::Get { key } => match merged(config_dir).get(&key) {
            Some(value) => say!("{}", serde_json::to_string_pretty(value)?),
            None => say!("Key '{key}' not found"),
        },
        ConfigAction::Set { key, value } => {
            let file = set(config_dir, &key, &value)?;
            say!("Set {key} = {value} ({file})");
        }
        ConfigAction::List { json: true } => {
            say!("{}", serde_json::to_string_pretty(&merged(config_dir))?);
        }
        ConfigAction::List { json: false } => {
            let merged = merged(config_dir);
            let mut entries: Vec<_> = merged.iter().collect();
            entries.sort_by_key(|(key, _)| *key);
            for (key, value) in entries {
                say!("{key}: {value}");
            }
        }
    }
    Ok(())
}

fn merged(config_dir: &Path) -> Map<String, Value> {
    let mut merged = load_config(&config_dir.join("system.json"), defaults::system_defaults());
    merged.extend(load_config(
        &config_dir.join("user.json"),
        defaults::user_defaults(),
    ));
    merged
}

fn load_for_edit(path: &Path) -> CliResult<Map<String, Value>> {
    let shown = path.display();
    let data = match std::fs::read_to_string(path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(format!("Cannot read {shown}: {e}").into()),
    };
    match serde_json::from_str(&data) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(format!("{shown} is not a JSON object; fix it first").into()),
        Err(e) => Err(format!("{shown} is not valid JSON ({e}); fix it first").into()),
    }
}

fn target(key: &str) -> (&'static str, bool) {
    match keys::scope_of(key) {
        Some(KeyScope::System) => ("system.json", true),
        Some(KeyScope::User) => ("user.json", true),
        None if defaults::system_defaults().contains_key(key) => ("system.json", true),
        None => ("user.json", defaults::user_defaults().contains_key(key)),
    }
}

fn set(config_dir: &Path, key: &str, value: &str) -> CliResult<&'static str> {
    let (file, is_known) = target(key);
    if !is_known {
        note!("'{key}' is not a known setting; stored in {file}");
    }
    let path = config_dir.join(file);
    let mut config = load_for_edit(&path)?;
    let value = serde_json::from_str(value).unwrap_or_else(|_| Value::String(value.to_string()));
    config.insert(key.to_string(), value);
    let data = serde_json::to_string_pretty(&config)?;
    risuko_engine::traits::write_file_atomically(&path, data.as_bytes())?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn config_edit_refuses_malformed_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("user.json");
        assert!(load_for_edit(&path).unwrap().is_empty());

        std::fs::write(&path, "{ \"a\": 1,").unwrap();
        assert!(load_for_edit(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ \"a\": 1,");
    }

    #[test]
    fn config_target_follows_the_registry() {
        assert_eq!(target("dir"), ("system.json", true));
        assert_eq!(target("keep-seeding"), ("user.json", true));
        assert_eq!(target("ftp-user"), ("system.json", true));
        assert_eq!(target("rpc-host"), ("user.json", true));
        assert_eq!(target("no-such-setting"), ("user.json", false));
    }

    #[test]
    fn config_set_writes_each_key_to_its_own_file() {
        let dir = tempfile::tempdir().unwrap();
        let read = |name: &str| -> Value {
            let data = std::fs::read_to_string(dir.path().join(name)).unwrap();
            serde_json::from_str(&data).unwrap()
        };

        set(dir.path(), "split", "8").unwrap();
        set(dir.path(), "keep-seeding", "true").unwrap();
        set(dir.path(), "ftp-user", "alice").unwrap();

        assert_eq!(
            read("system.json"),
            json!({"split": 8, "ftp-user": "alice"})
        );
        assert_eq!(read("user.json"), json!({"keep-seeding": true}));
    }
}
