#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn decrypt_v10_aes128_cbc(
    data: &[u8],
    master_key: &[u8],
    iterations: u32,
) -> Result<Vec<u8>, String> {
    use aes::cipher::{block_padding::Pkcs7, BlockModeDecrypt, KeyIvInit};
    use aes::Aes128;
    use pbkdf2::pbkdf2_hmac;
    use sha1::Sha1;

    if data.len() < 19 {
        return Err("v10 data too short".to_string());
    }

    let iv: [u8; 16] = data[3..19]
        .try_into()
        .map_err(|_| "invalid iv".to_string())?;
    let ciphertext = &data[19..];

    let mut key = [0u8; 16];
    pbkdf2_hmac::<Sha1>(master_key, b"saltysalt", iterations, &mut key);

    cbc::Decryptor::<Aes128>::new(&key.into(), &iv.into())
        .decrypt_padded_vec::<Pkcs7>(ciphertext)
        .map_err(|e| format!("aes-cbc decrypt failed: {:?}", e))
}
