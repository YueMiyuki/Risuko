use std::sync::OnceLock;

use futures_lite::future::block_on;

pub(super) enum Oo7Backend {
    Keyring(oo7::Keyring),
    #[cfg(test)]
    File(oo7::file::UnlockedKeyring),
}

impl Oo7Backend {
    async fn unlock_if_needed(kr: &oo7::Keyring) {
        if kr.is_locked().await.unwrap_or(false) {
            let _ = kr.unlock().await;
        }
    }

    pub(super) async fn set_secret(
        &self,
        service: &str,
        account: &str,
        value: &str,
    ) -> Result<(), String> {
        let label = format!("Risuko ({service}/{account})");
        let attrs = [("service", service), ("username", account)];
        let secret = oo7::Secret::text(value);
        match self {
            Self::Keyring(kr) => {
                Self::unlock_if_needed(kr).await;
                kr.create_item(&label, &attrs, secret, true)
                    .await
                    .map_err(|e| e.to_string())
            }
            #[cfg(test)]
            Self::File(kr) => kr
                .create_item(&label, &attrs, secret, true)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string()),
        }
    }

    pub(super) async fn get_secret(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<String>, String> {
        let attrs = [("service", service), ("username", account)];
        match self {
            Self::Keyring(kr) => {
                Self::unlock_if_needed(kr).await;
                let items = kr.search_items(&attrs).await.map_err(|e| e.to_string())?;
                match items.as_slice() {
                    [] => Ok(None),
                    [item] => {
                        let secret = item.secret().await.map_err(|e| e.to_string())?;
                        String::from_utf8(secret.as_bytes().to_vec())
                            .map(Some)
                            .map_err(|e| e.to_string())
                    }
                    _ => Err("ambiguous keyring entry".to_string()),
                }
            }
            #[cfg(test)]
            Self::File(kr) => {
                let items = kr.search_items(&attrs).await.map_err(|e| e.to_string())?;
                match items.as_slice() {
                    [] => Ok(None),
                    [oo7::file::Item::Unlocked(item)] => {
                        String::from_utf8(item.secret().as_bytes().to_vec())
                            .map(Some)
                            .map_err(|e| e.to_string())
                    }
                    [oo7::file::Item::Locked(_)] => Err("keyring is locked".to_string()),
                    _ => Err("ambiguous keyring entry".to_string()),
                }
            }
        }
    }

    pub(super) async fn delete(&self, service: &str, account: &str) -> Result<(), String> {
        let attrs = [("service", service), ("username", account)];
        match self {
            Self::Keyring(kr) => {
                Self::unlock_if_needed(kr).await;
                kr.delete(&attrs).await.map_err(|e| e.to_string())
            }
            #[cfg(test)]
            Self::File(kr) => kr.delete(&attrs).await.map_err(|e| e.to_string()),
        }
    }
}

fn shared_backend() -> Option<&'static Oo7Backend> {
    static BACKEND: OnceLock<Option<Oo7Backend>> = OnceLock::new();
    BACKEND
        .get_or_init(|| match block_on(oo7::Keyring::new()) {
            Ok(kr) => {
                block_on(Oo7Backend::unlock_if_needed(&kr));
                Some(Oo7Backend::Keyring(kr))
            }
            Err(e) => {
                tracing::warn!("Credential vault: failed to init oo7 keyring: {e}");
                None
            }
        })
        .as_ref()
}

pub(super) fn probe(service: &str, account: &str) -> bool {
    let Some(backend) = shared_backend() else {
        return false;
    };
    block_on(backend.get_secret(service, account)).is_ok()
}

pub(super) fn set_password(service: &str, account: &str, value: &str) -> Result<(), String> {
    let backend = shared_backend().ok_or_else(|| "vault not available".to_string())?;
    block_on(backend.set_secret(service, account, value))
}

pub(super) fn get_password(service: &str, account: &str) -> Result<Option<String>, String> {
    let backend = shared_backend().ok_or_else(|| "vault not available".to_string())?;
    block_on(backend.get_secret(service, account))
}

pub(super) fn delete_password(service: &str, account: &str) -> Result<(), String> {
    let backend = shared_backend().ok_or_else(|| "vault not available".to_string())?;
    block_on(backend.delete(service, account))
}
