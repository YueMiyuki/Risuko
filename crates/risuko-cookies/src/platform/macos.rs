use security_framework::passwords::get_generic_password;

pub fn decrypt_value(encrypted: &[u8], key: &[u8]) -> Result<Vec<u8>, String> {
    if encrypted.len() < 3 {
        return Err("encrypted data too short".to_string());
    }

    if &encrypted[..3] == b"v10" {
        super::decrypt_v10_aes128_cbc(encrypted, key, 1003)
    } else {
        Ok(encrypted.to_vec())
    }
}

pub fn extract_master_key(
    _local_state_path: &std::path::Path,
    (service, account): (&str, &str),
) -> Result<Vec<u8>, String> {
    get_generic_password(service, account)
        .map(|pw| pw.to_vec())
        .map_err(|e| format!("keychain access failed: {}", e))
}
