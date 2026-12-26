use std::path::Path;

use aes_gcm::{aead::Aead, Aes256Gcm, KeyInit, Nonce};
use base64::Engine;
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB},
};

use super::Key;
use crate::chromium::Browser;

pub(crate) fn load_key(_browser: &Browser, local_state: Option<&Path>) -> Key {
    let local_state = local_state.ok_or("no Local State file")?;
    let content = std::fs::read_to_string(local_state).map_err(|e| e.to_string())?;
    let json: serde_json::Value = serde_json::from_str(&content).map_err(|e| e.to_string())?;
    let encoded = json["os_crypt"]["encrypted_key"]
        .as_str()
        .ok_or("missing os_crypt.encrypted_key")?;
    let wrapped = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|e| e.to_string())?;
    let wrapped = wrapped
        .strip_prefix(b"DPAPI")
        .ok_or("invalid encrypted key format")?;
    decrypt_dpapi(wrapped)
}

pub(crate) fn decrypt<'a>(
    encrypted: &[u8],
    key: &dyn Fn() -> Result<&'a [u8], String>,
) -> Result<Vec<u8>, String> {
    if encrypted.starts_with(b"v10") {
        decrypt_v10(encrypted, key()?)
    } else if encrypted.starts_with(b"v20") {
        Err(crate::APP_BOUND_UNSUPPORTED.to_string())
    } else {
        decrypt_dpapi(encrypted)
    }
}

fn decrypt_v10(data: &[u8], master_key: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 15 {
        return Err("v10 data too short".to_string());
    }

    let nonce = Nonce::try_from(&data[3..15]).map_err(|_| "invalid nonce length".to_string())?;
    let ciphertext = &data[15..];

    let cipher =
        Aes256Gcm::new_from_slice(master_key).map_err(|_| "invalid aes key length".to_string())?;

    cipher
        .decrypt(&nonce, ciphertext)
        .map_err(|e| format!("aes-gcm decrypt failed: {}", e))
}

fn decrypt_dpapi(data: &[u8]) -> Result<Vec<u8>, String> {
    // SAFETY: CRYPT_INTEGER_BLOB points into data for the duration of CryptUnprotectData and blob_out is freed via LocalFree
    unsafe {
        let blob_in = CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        };

        let mut blob_out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };

        let result = CryptUnprotectData(
            &blob_in,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
            &mut blob_out,
        );

        if result == 0 {
            return Err("DPAPI decrypt failed".to_string());
        }

        let decrypted =
            std::slice::from_raw_parts(blob_out.pbData, blob_out.cbData as usize).to_vec();

        LocalFree(blob_out.pbData.cast());

        Ok(decrypted)
    }
}
