#[cfg(target_os = "linux")]
#[path = "linux.rs"]
pub(crate) mod os;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
pub(crate) mod os;
#[cfg(target_os = "windows")]
#[path = "windows.rs"]
pub(crate) mod os;
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
#[path = "other.rs"]
pub(crate) mod os;

// The secret a browser's cookies are encrypted with, or why it could not be had
pub(crate) type Key = Result<Vec<u8>, String>;

// Chromium's `v10` and `v11` values on macOS and Linux: the initial vector is 16 spaces
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn decrypt_aes128_cbc(
    encrypted: &[u8],
    password: &[u8],
    iterations: u32,
) -> Result<Vec<u8>, String> {
    use aes::cipher::{block_padding::Pkcs7, BlockModeDecrypt, KeyIvInit};

    let ciphertext = encrypted.get(3..).ok_or("encrypted data too short")?;
    let mut key = [0u8; 16];
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(password, b"saltysalt", iterations, &mut key);
    cbc::Decryptor::<aes::Aes128>::new(&key.into(), &[b' '; 16].into())
        .decrypt_padded_vec::<Pkcs7>(ciphertext)
        .map_err(|e| format!("aes-cbc decrypt failed: {e:?}"))
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::decrypt_aes128_cbc;

    // Made with `openssl enc -aes-128-cbc` and a PBKDF2-SHA1 key of "peanuts"
    #[test]
    fn a_value_longer_than_one_block_decrypts_from_its_first_byte() {
        let mut encrypted = b"v10".to_vec();
        encrypted.extend_from_slice(&[
            235, 126, 63, 202, 40, 122, 103, 193, 190, 158, 233, 72, 234, 191, 62, 96, 201, 51, 3,
            235, 116, 85, 139, 89, 218, 208, 255, 161, 58, 158, 188, 93, 164, 251, 121, 235, 134,
            81, 74, 221, 60, 252, 145, 173, 98, 37, 50, 157,
        ]);
        assert_eq!(
            decrypt_aes128_cbc(&encrypted, b"peanuts", 1).unwrap(),
            b"a-session-value-longer-than-one-block"
        );
    }
}
