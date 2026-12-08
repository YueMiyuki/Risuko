use zbus::Connection;

pub fn decrypt_value(encrypted: &[u8], key: &[u8]) -> Result<Vec<u8>, String> {
    if encrypted.len() < 3 {
        return Err("encrypted data too short".to_string());
    }

    if &encrypted[..3] == b"v10" {
        super::decrypt_v10_aes128_cbc(encrypted, b"peanuts", 1)
    } else if &encrypted[..3] == b"v11" {
        if key.is_empty() {
            return Err("no keyring secret for v11 cookie".to_string());
        }
        super::decrypt_v10_aes128_cbc(encrypted, key, 1)
    } else {
        Ok(encrypted.to_vec())
    }
}

pub fn extract_master_key(
    _local_state_path: &std::path::Path,
    application: &str,
) -> Result<Vec<u8>, String> {
    let secret = match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle.block_on(keyring_secret(application)).ok(),
        Err(_) => tokio::runtime::Builder::new_current_thread()
            .build()
            .ok()
            .and_then(|rt| rt.block_on(keyring_secret(application)).ok()),
    }
    .unwrap_or_default();
    Ok(secret)
}

async fn keyring_secret(application: &str) -> Result<Vec<u8>, String> {
    let conn = Connection::session().await.map_err(|e| e.to_string())?;

    let proxy = zbus::Proxy::new(
        &conn,
        "org.freedesktop.secrets",
        "/org/freedesktop/secrets/collection/login",
        "org.freedesktop.Secret.Collection",
    )
    .await
    .map_err(|e| e.to_string())?;

    let items: Vec<zbus::zvariant::OwnedObjectPath> = proxy
        .call(
            "SearchItems",
            &(std::collections::HashMap::<&str, &str>::from([(
                "application",
                application,
            )]),),
        )
        .await
        .map_err(|e| e.to_string())?;

    if items.is_empty() {
        return Err(format!("no {} password in secret service", application));
    }

    let item_path = &items[0];
    let item_proxy = zbus::Proxy::new(
        &conn,
        "org.freedesktop.secrets",
        item_path,
        "org.freedesktop.Secret.Item",
    )
    .await
    .map_err(|e| e.to_string())?;

    let service_proxy = zbus::Proxy::new(
        &conn,
        "org.freedesktop.secrets",
        "/org/freedesktop/secrets",
        "org.freedesktop.Secret.Service",
    )
    .await
    .map_err(|e| e.to_string())?;

    let (_output, session_path): (zbus::zvariant::OwnedValue, zbus::zvariant::OwnedObjectPath) =
        service_proxy
            .call("OpenSession", &("plain", zbus::zvariant::Value::from("")))
            .await
            .map_err(|e| e.to_string())?;

    let secret: (zbus::zvariant::OwnedObjectPath, Vec<u8>, Vec<u8>, String) = item_proxy
        .call("GetSecret", &(session_path,))
        .await
        .map_err(|e| e.to_string())?;

    Ok(secret.2)
}
