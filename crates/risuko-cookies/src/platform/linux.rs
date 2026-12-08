use eyre::{bail, Result};
use zbus::blocking::Connection;

pub fn decrypt_value(encrypted: &[u8], key: &[u8]) -> Result<Vec<u8>> {
    if encrypted.len() < 3 {
        bail!("encrypted data too short");
    }

    if &encrypted[..3] == b"v10" {
        super::decrypt_v10_aes128_cbc(encrypted, b"peanuts", 1)
    } else if &encrypted[..3] == b"v11" {
        if key.is_empty() {
            bail!("no keyring secret for v11 cookie");
        }
        super::decrypt_v10_aes128_cbc(encrypted, key, 1)
    } else {
        Ok(encrypted.to_vec())
    }
}

pub fn extract_master_key(
    _local_state_path: &std::path::Path,
    application: &str,
) -> Result<Vec<u8>> {
    Ok(keyring_secret(application).unwrap_or_default())
}

fn keyring_secret(application: &str) -> Result<Vec<u8>> {
    let conn = Connection::session()?;

    let proxy = zbus::blocking::Proxy::new(
        &conn,
        "org.freedesktop.secrets",
        "/org/freedesktop/secrets/collection/login",
        "org.freedesktop.Secret.Collection",
    )?;

    let items: Vec<zbus::zvariant::OwnedObjectPath> = proxy.call(
        "SearchItems",
        &(std::collections::HashMap::<&str, &str>::from([(
            "application",
            application,
        )]),),
    )?;

    if items.is_empty() {
        bail!("no {} password in secret service", application);
    }

    let item_path = &items[0];
    let item_proxy = zbus::blocking::Proxy::new(
        &conn,
        "org.freedesktop.secrets",
        item_path,
        "org.freedesktop.Secret.Item",
    )?;

    let service_proxy = zbus::blocking::Proxy::new(
        &conn,
        "org.freedesktop.secrets",
        "/org/freedesktop/secrets",
        "org.freedesktop.Secret.Service",
    )?;

    let (_output, session_path): (zbus::zvariant::OwnedValue, zbus::zvariant::OwnedObjectPath) =
        service_proxy.call("OpenSession", &("plain", zbus::zvariant::Value::from("")))?;

    let secret: (zbus::zvariant::OwnedObjectPath, Vec<u8>, Vec<u8>, String) =
        item_proxy.call("GetSecret", &(session_path,))?;

    Ok(secret.2)
}
