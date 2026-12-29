use std::path::Path;

use zbus::Connection;

use super::Key;
use crate::chromium::Browser;

pub(crate) fn load_key(browser: &Browser, _local_state: Option<&Path>) -> Key {
    // Called from a blocking thread of the runtime
    let handle = tokio::runtime::Handle::try_current().map_err(|e| e.to_string())?;
    handle
        .block_on(keyring_secret(browser.secret_app))
        .map_err(|e| format!("keyring access failed: {e}"))
}

pub(crate) fn decrypt<'a>(
    encrypted: &[u8],
    key: &dyn Fn() -> Result<&'a [u8], String>,
) -> Result<Vec<u8>, String> {
    if encrypted.starts_with(b"v10") {
        super::decrypt_aes128_cbc(encrypted, b"peanuts", 1)
    } else if encrypted.starts_with(b"v11") {
        super::decrypt_aes128_cbc(encrypted, key()?, 1)
    } else {
        Ok(encrypted.to_vec())
    }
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
