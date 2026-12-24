use aes::cipher::block_padding::{NoPadding, Pkcs7};
use aes::cipher::{BlockModeDecrypt, KeyIvInit};

// not generic and never inlined, so the cipher is compiled at this crate's opt-level
#[inline(never)]
pub fn aes128_cbc_decrypt_in_place(
    data: &mut [u8],
    key: &[u8; 16],
    iv: &mut [u8; 16],
    unpad: bool,
) -> Result<usize, String> {
    let decryptor = cbc::Decryptor::<aes::Aes128>::new(key.into(), (&*iv).into());
    let next_iv = (data.len() >= 16 && data.len().is_multiple_of(16)).then(|| {
        let mut block = [0u8; 16];
        block.copy_from_slice(&data[data.len() - 16..]);
        block
    });
    let plain = if unpad {
        decryptor.decrypt_padded::<Pkcs7>(data)
    } else {
        decryptor.decrypt_padded::<NoPadding>(data)
    };
    let len = plain.map(<[u8]>::len).map_err(|e| e.to_string())?;
    if let Some(next_iv) = next_iv {
        *iv = next_iv;
    }
    Ok(len)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 16] = [
        0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f,
        0x3c,
    ];
    const IV: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    const CIPHERTEXT: [u8; 32] = [
        0x76, 0x49, 0xab, 0xac, 0x81, 0x19, 0xb2, 0x46, 0xce, 0xe9, 0x8e, 0x9b, 0x12, 0xe9, 0x19,
        0x7d, 0x50, 0x86, 0xcb, 0x9b, 0x50, 0x72, 0x19, 0xee, 0x95, 0xdb, 0x11, 0x3a, 0x91, 0x76,
        0x78, 0xb2,
    ];
    const PLAINTEXT: [u8; 32] = [
        0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93, 0x17,
        0x2a, 0xae, 0x2d, 0x8a, 0x57, 0x1e, 0x03, 0xac, 0x9c, 0x9e, 0xb7, 0x6f, 0xac, 0x45, 0xaf,
        0x8e, 0x51,
    ];

    #[test]
    fn blocks_decrypted_in_separate_calls_chain_through_the_iv() {
        let mut data = CIPHERTEXT;
        let mut iv = IV;
        for block in data.chunks_mut(16) {
            assert_eq!(
                aes128_cbc_decrypt_in_place(block, &KEY, &mut iv, false),
                Ok(16)
            );
        }
        assert_eq!(data, PLAINTEXT);
    }

    #[test]
    fn bad_padding_and_partial_blocks_are_errors_and_leave_iv_unchanged() {
        let mut data = CIPHERTEXT;
        let mut iv = IV;
        assert!(aes128_cbc_decrypt_in_place(&mut data, &KEY, &mut iv, true).is_err());
        assert_eq!(iv, IV);

        let mut short = [0xaa; 15];
        assert!(aes128_cbc_decrypt_in_place(&mut short, &KEY, &mut iv, false).is_err());
        assert_eq!(iv, IV);

        let mut misaligned = [0xbb; 17];
        assert!(aes128_cbc_decrypt_in_place(&mut misaligned, &KEY, &mut iv, false).is_err());
        assert_eq!(iv, IV);
    }
}
