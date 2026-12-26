use std::path::Path;

use security_framework::passwords::get_generic_password;

use super::Key;
use crate::chromium::Browser;

pub(crate) fn load_key(browser: &Browser, _local_state: Option<&Path>) -> Key {
    let (service, account) = browser.keychain;
    get_generic_password(service, account).map_err(|e| format!("keychain access failed: {e}"))
}

pub(crate) fn decrypt<'a>(
    encrypted: &[u8],
    key: &dyn Fn() -> Result<&'a [u8], String>,
) -> Result<Vec<u8>, String> {
    if encrypted.starts_with(b"v10") {
        super::decrypt_aes128_cbc(encrypted, key()?, 1003)
    } else {
        Ok(encrypted.to_vec())
    }
}
