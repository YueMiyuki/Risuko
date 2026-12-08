use std::sync::Arc;

use risuko_engine::engine::upload::manager::same_sink_destination;
use risuko_engine::engine::upload::{SinkConfig, UploadRule, UploadSinkManager, UploadSinkRecord};
use serde_json::{json, Value};

use crate::vault::VaultManager;

fn extract_sink_secrets(config: &SinkConfig) -> Option<Value> {
    let mut obj = serde_json::Map::new();
    match config {
        SinkConfig::Webdav(c) => {
            if !c.password.is_empty() {
                obj.insert("password".into(), json!(c.password));
            }
        }
        SinkConfig::S3(c) => {
            if !c.secret_access_key.is_empty() {
                obj.insert("secretAccessKey".into(), json!(c.secret_access_key));
            }
        }
        SinkConfig::Sftp(c) => {
            if !c.password.is_empty() {
                obj.insert("password".into(), json!(c.password));
            }
            if !c.private_key.is_empty() {
                obj.insert("privateKey".into(), json!(c.private_key));
            }
        }
        SinkConfig::Ftp(c) => {
            if !c.password.is_empty() {
                obj.insert("password".into(), json!(c.password));
            }
        }
    }
    if obj.is_empty() {
        None
    } else {
        Some(Value::Object(obj))
    }
}

fn apply_sink_secrets(config: &mut SinkConfig, secrets: &Value) {
    let Some(obj) = secrets.as_object() else {
        return;
    };
    let s = |k: &str| obj.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    match config {
        SinkConfig::Webdav(c) => {
            if c.password.is_empty() {
                let v = s("password");
                if !v.is_empty() {
                    c.password = v;
                }
            }
        }
        SinkConfig::S3(c) => {
            if c.secret_access_key.is_empty() {
                let v = s("secretAccessKey");
                if !v.is_empty() {
                    c.secret_access_key = v;
                }
            }
        }
        SinkConfig::Sftp(c) => {
            if c.password.is_empty() {
                let pw = s("password");
                if !pw.is_empty() {
                    c.password = pw;
                }
            }
            if c.private_key.is_empty() {
                let pk = s("privateKey");
                if !pk.is_empty() {
                    c.private_key = pk;
                }
            }
        }
        SinkConfig::Ftp(c) => {
            if c.password.is_empty() {
                let v = s("password");
                if !v.is_empty() {
                    c.password = v;
                }
            }
        }
    }
}

async fn persist_sink_secrets(
    vault: &Arc<VaultManager>,
    mgr: &UploadSinkManager,
    id: &str,
    config: &SinkConfig,
) {
    match extract_sink_secrets(config) {
        Some(v) => {
            let vault_clone = vault.clone();
            let id_owned = id.to_string();
            let v_clone = v.clone();
            let saved_in_vault = tokio::task::spawn_blocking(move || {
                vault_clone.enabled() && vault_clone.put_sink(&id_owned, &v_clone).is_ok()
            })
            .await
            .unwrap_or(false);
            if saved_in_vault {
                if mgr.remove_sink_secret_fallback(id).await.is_err() {
                    let _ = mgr.remove_sink_secret_fallback(id).await;
                }
                return;
            }
            let _ = mgr.put_sink_secret_fallback(id, &v).await;
        }
        None => {
            let vault_clone = vault.clone();
            let id_owned = id.to_string();
            let _ = tokio::task::spawn_blocking(move || {
                if vault_clone.enabled() {
                    let _ = vault_clone.remove_sink(&id_owned);
                }
            })
            .await;
            let _ = mgr.remove_sink_secret_fallback(id).await;
        }
    }
}

pub async fn rehydrate_upload_sinks(mgr: &UploadSinkManager, vault: &Arc<VaultManager>) {
    let sinks = mgr.list_sinks().await;
    for mut record in sinks {
        let mut secrets = mgr.get_sink_secret_fallback(&record.id).await;
        if secrets.is_none() {
            let vault_clone = vault.clone();
            let id = record.id.clone();
            if let Ok(Some(Ok(found))) = tokio::task::spawn_blocking(move || {
                vault_clone.enabled().then(|| vault_clone.get_sink(&id))
            })
            .await
            {
                secrets = found;
            }
        }
        if let Some(secrets) = secrets {
            apply_sink_secrets(&mut record.config, &secrets);
            let _ = mgr.update_sink(record).await;
        }
    }
}

pub async fn add_sink(
    mgr: &UploadSinkManager,
    vault: &Arc<VaultManager>,
    mut record: UploadSinkRecord,
    login_from: Option<String>,
) -> Result<UploadSinkRecord, String> {
    if let Some(source) = login_from.filter(|id| !id.is_empty()) {
        let sinks = mgr.list_sinks().await;
        let saved = sinks
            .iter()
            .find(|s| s.id == source)
            .ok_or("The destination to reuse the login from no longer exists")?;
        risuko_engine::engine::saved_login::copy_login(&saved.config, &mut record.config)?;
    }
    let created = mgr.add_sink(record).await?;
    persist_sink_secrets(vault, mgr, &created.id, &created.config).await;
    Ok(created)
}

pub async fn update_sink(
    mgr: &UploadSinkManager,
    vault: &Arc<VaultManager>,
    mut record: UploadSinkRecord,
) -> Result<(), String> {
    let saved = mgr
        .list_sinks()
        .await
        .into_iter()
        .find(|sink| sink.id == record.id);
    if saved.is_some_and(|s| same_sink_destination(&s.config, &record.config)) {
        if let Some(secrets) = mgr.get_sink_secret_fallback(&record.id).await {
            apply_sink_secrets(&mut record.config, &secrets);
        } else {
            let vault_clone = vault.clone();
            let id_owned = record.id.clone();
            if let Ok(Some(Ok(Some(secrets)))) = tokio::task::spawn_blocking(move || {
                vault_clone
                    .enabled()
                    .then(|| vault_clone.get_sink(&id_owned))
            })
            .await
            {
                apply_sink_secrets(&mut record.config, &secrets);
            }
        }
    }
    let id = record.id.clone();
    let cfg = record.config.clone();
    mgr.update_sink(record).await?;
    persist_sink_secrets(vault, mgr, &id, &cfg).await;
    Ok(())
}

pub async fn remove_sink(
    mgr: &UploadSinkManager,
    vault: &Arc<VaultManager>,
    id: &str,
) -> Result<(), String> {
    mgr.remove_sink(id).await?;
    let vault_clone = vault.clone();
    let id_owned = id.to_string();
    let _ = tokio::task::spawn_blocking(move || {
        let _ = vault_clone.remove_sink(&id_owned);
    })
    .await;
    Ok(())
}

pub async fn add_rule(mgr: &UploadSinkManager, rule: UploadRule) -> Result<UploadRule, String> {
    mgr.add_rule(rule).await
}
