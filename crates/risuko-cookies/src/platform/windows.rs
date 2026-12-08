use aes_gcm::{aead::Aead, Aes256Gcm, KeyInit, Nonce};
use base64::Engine;
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB},
};

pub fn decrypt_value(encrypted: &[u8], key: &[u8]) -> Result<Vec<u8>, String> {
    if encrypted.len() < 3 {
        return Err("encrypted data too short".to_string());
    }

    match &encrypted[..3] {
        b"v10" => decrypt_v10(encrypted, key),
        b"v20" => decrypt_v20(encrypted, key),
        _ => decrypt_dpapi(encrypted),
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

fn decrypt_v20(data: &[u8], _master_key: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 35 {
        return Err("v20 data too short".to_string());
    }

    Err(crate::APP_BOUND_UNSUPPORTED.to_string())
}

fn decrypt_dpapi(data: &[u8]) -> Result<Vec<u8>, String> {
    // SAFETY: CRYPT_INTEGER_BLOB points into data for the duration of CryptUnprotectData and blob_out is freed via LocalFree
    unsafe {
        let mut blob_in = CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        };

        let mut blob_out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };

        let result = CryptUnprotectData(
            &mut blob_in,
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

pub fn extract_master_key(local_state_path: &std::path::Path) -> Result<Vec<u8>, String> {
    let content = std::fs::read_to_string(local_state_path).map_err(|e| e.to_string())?;
    let json: serde_json::Value = serde_json::from_str(&content).map_err(|e| e.to_string())?;

    let encrypted_key_b64 = json
        .get("os_crypt")
        .and_then(|v| v.get("encrypted_key"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| "missing os_crypt.encrypted_key".to_string())?;

    let encrypted_key = base64::engine::general_purpose::STANDARD
        .decode(encrypted_key_b64)
        .map_err(|e| e.to_string())?;

    if encrypted_key.len() < 5 || &encrypted_key[..5] != b"DPAPI" {
        return Err("invalid encrypted key format".to_string());
    }

    decrypt_dpapi(&encrypted_key[5..])
}
