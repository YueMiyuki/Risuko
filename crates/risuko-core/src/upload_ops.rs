use std::sync::Arc;

use risuko_engine::engine::upload::manager::same_sink_destination;
use risuko_engine::engine::upload::{SinkConfig, UploadSinkManager, UploadSinkRecord};
use serde_json::{Map, Value};

use crate::vault::VaultManager;

// The secret fields of a destination, under the names they are stored by
fn secret_fields(config: &mut SinkConfig) -> Vec<(&'static str, &mut String)> {
    match config {
        SinkConfig::Webdav(c) => vec![("password", &mut c.password)],
        SinkConfig::S3(c) => vec![("secretAccessKey", &mut c.secret_access_key)],
        SinkConfig::Sftp(c) => vec![
            ("password", &mut c.password),
            ("privateKey", &mut c.private_key),
        ],
        SinkConfig::Ftp(c) => vec![("password", &mut c.password)],
    }
}

fn extract_sink_secrets(config: &SinkConfig) -> Option<Value> {
    let secrets: Map<String, Value> = secret_fields(&mut config.clone())
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(name, value)| (name.to_string(), Value::String(std::mem::take(value))))
        .collect();
    (!secrets.is_empty()).then_some(Value::Object(secrets))
}

fn apply_sink_secrets(config: &mut SinkConfig, secrets: &Value) {
    for (name, value) in secret_fields(config) {
        if value.is_empty() {
            if let Some(stored) = secrets.get(name).and_then(Value::as_str) {
                stored.clone_into(value);
            }
        }
    }
}

// The keychain can block on a prompt, so it never runs on the async threads
async fn with_vault<T: Send + 'static>(
    vault: &Arc<VaultManager>,
    op: impl FnOnce(&VaultManager) -> T + Send + 'static,
) -> Option<T> {
    let vault = vault.clone();
    tokio::task::spawn_blocking(move || vault.enabled().then(|| op(&vault)))
        .await
        .ok()
        .flatten()
}

async fn stored_secrets(
    mgr: &UploadSinkManager,
    vault: &Arc<VaultManager>,
    id: &str,
) -> Option<Value> {
    if let Some(secrets) = mgr.get_sink_secret_fallback(id).await {
        return Some(secrets);
    }
    let id = id.to_string();
    with_vault(vault, move |vault| vault.get_sink(&id))
        .await?
        .ok()
        .flatten()
}

// The keychain holds the secrets when it can, the destination file when it cannot
async fn persist_sink_secrets(
    vault: &Arc<VaultManager>,
    mgr: &UploadSinkManager,
    id: &str,
    config: &SinkConfig,
) {
    let owned = id.to_string();
    let Some(secrets) = extract_sink_secrets(config) else {
        with_vault(vault, move |vault| vault.remove_sink(&owned)).await;
        let _ = mgr.remove_sink_secret_fallback(id).await;
        return;
    };
    let value = secrets.clone();
    let saved = with_vault(vault, move |vault| vault.put_sink(&owned, &value)).await;
    if matches!(saved, Some(Ok(()))) {
        // A second try, as a failure here leaves the secret in a plain file
        if mgr.remove_sink_secret_fallback(id).await.is_err() {
            let _ = mgr.remove_sink_secret_fallback(id).await;
        }
    } else {
        let _ = mgr.put_sink_secret_fallback(id, &secrets).await;
    }
}

pub async fn rehydrate_upload_sinks(mgr: &UploadSinkManager, vault: &Arc<VaultManager>) {
    for sink in mgr.list_sinks().await {
        let Some(secrets) = stored_secrets(mgr, vault, &sink.id).await else {
            continue;
        };
        // The keychain can take long, and the destination may have been edited since
        let current = mgr.list_sinks().await.into_iter().find(|s| s.id == sink.id);
        if let Some(mut current) = current {
            if same_sink_destination(&sink.config, &current.config) {
                apply_sink_secrets(&mut current.config, &secrets);
                let _ = mgr.update_sink(current).await;
            }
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
    let saved = mgr.list_sinks().await;
    let keeps_destination = saved
        .iter()
        .any(|sink| sink.id == record.id && same_sink_destination(&sink.config, &record.config));
    if keeps_destination {
        if let Some(secrets) = stored_secrets(mgr, vault, &record.id).await {
            apply_sink_secrets(&mut record.config, &secrets);
        }
    }
    let id = record.id.clone();
    let config = record.config.clone();
    mgr.update_sink(record).await?;
    persist_sink_secrets(vault, mgr, &id, &config).await;
    Ok(())
}

pub async fn remove_sink(
    mgr: &UploadSinkManager,
    vault: &Arc<VaultManager>,
    id: &str,
) -> Result<(), String> {
    mgr.remove_sink(id).await?;
    let id = id.to_string();
    with_vault(vault, move |vault| vault.remove_sink(&id)).await;
    Ok(())
}
