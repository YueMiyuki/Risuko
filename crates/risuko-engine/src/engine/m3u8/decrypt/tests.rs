use super::*;
use aes::cipher::{block_padding::Pkcs7, BlockModeEncrypt, KeyIvInit};

#[test]
fn decrypting_in_pieces_matches_the_plaintext() {
    let (key, iv) = ([1u8; 16], [2u8; 16]);
    let chunk = DECRYPT_CHUNK_BYTES;
    for len in [
        0,
        1,
        15,
        16,
        chunk - 16,
        chunk - 1,
        chunk,
        chunk + 1,
        3 * chunk + 5,
    ] {
        let plain: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let mut buffer = plain.clone();
        buffer.resize(len + 16, 0);
        let ciphertext = cbc::Encryptor::<aes::Aes128>::new(&key.into(), &iv.into())
            .encrypt_padded::<Pkcs7>(&mut buffer, len)
            .unwrap()
            .to_vec();
        for piece in [1, 17, 4096, chunk, 100_003] {
            let mut decryptor = SegmentDecryptor::new(key, iv);
            let mut out = Vec::new();
            for data in ciphertext.chunks(piece) {
                out.extend_from_slice(decryptor.push(data).unwrap());
                assert!(decryptor.buffer.len() < chunk + piece + 16);
            }
            out.extend_from_slice(decryptor.finish().unwrap());
            assert_eq!(out, plain, "length {len}, pieces of {piece}");
        }
    }
}

#[test]
fn a_ciphertext_that_is_not_whole_blocks_is_refused() {
    let mut decryptor = SegmentDecryptor::new([0; 16], [0; 16]);
    decryptor.push(&[1, 2, 3]).unwrap();
    assert!(decryptor.finish().is_err());
}
