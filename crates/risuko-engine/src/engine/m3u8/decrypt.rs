use risuko_util::aes128_cbc_decrypt_in_place;

use super::download::RequestHeaders;
use super::parser::waiting_can_help;

const MAX_KEY_BYTES: usize = 1024;
const DECRYPT_CHUNK_BYTES: usize = 64 * 1024;
pub(super) const KEY_UNREACHABLE: &str = "Failed to fetch decryption key";

pub(super) async fn fetch_decryption_key(
    key_uri: &str,
    client: &risuko_http::Client,
    headers: &RequestHeaders,
) -> Result<[u8; 16], String> {
    let resp = client
        .get(key_uri)
        .headers(headers.for_url(key_uri))
        .send()
        .await
        .map_err(|e| match waiting_can_help(&e) {
            true => format!("{KEY_UNREACHABLE}: {e}"),
            false => format!("Could not request the decryption key: {e}"),
        })?;

    if !resp.status().is_success() {
        return Err(format!("Key fetch failed with status {}", resp.status()));
    }

    let bytes = resp
        .bytes_limited(MAX_KEY_BYTES)
        .await
        .map_err(|e| format!("Failed to read key body: {e}"))?;

    if bytes.len() != 16 {
        return Err(format!(
            "Invalid key length: expected 16 bytes, got {}",
            bytes.len()
        ));
    }

    let mut key = [0u8; 16];
    key.copy_from_slice(&bytes);
    Ok(key)
}

pub fn iv_from_sequence(sequence_number: u128) -> [u8; 16] {
    sequence_number.to_be_bytes()
}

pub(super) struct SegmentDecryptor {
    key: [u8; 16],
    iv: [u8; 16],
    buffer: Vec<u8>,
    plain: usize,
    received: usize,
}

impl SegmentDecryptor {
    pub fn new(key: [u8; 16], iv: [u8; 16]) -> Self {
        Self {
            key,
            iv,
            buffer: Vec::new(),
            plain: 0,
            received: 0,
        }
    }

    pub fn ciphertext_len(&self) -> usize {
        self.received
    }

    // the last block is always held back, since only it carries the padding
    pub fn push(&mut self, data: &[u8]) -> Result<&[u8], String> {
        self.buffer.drain(..std::mem::take(&mut self.plain));
        self.buffer.extend_from_slice(data);
        self.received += data.len();
        if self.buffer.len() >= DECRYPT_CHUNK_BYTES {
            let ready = (self.buffer.len() - 1) / 16 * 16;
            self.plain = self.decrypt(ready, false)?;
        }
        Ok(&self.buffer[..self.plain])
    }

    pub fn finish(&mut self) -> Result<&[u8], String> {
        self.buffer.drain(..std::mem::take(&mut self.plain));
        if !self.received.is_multiple_of(16) {
            return Err(format!(
                "Ciphertext length {} is not a multiple of 16",
                self.received
            ));
        }
        if !self.buffer.is_empty() {
            self.plain = self.decrypt(self.buffer.len(), true)?;
        }
        Ok(&self.buffer[..self.plain])
    }

    fn decrypt(&mut self, len: usize, unpad: bool) -> Result<usize, String> {
        aes128_cbc_decrypt_in_place(&mut self.buffer[..len], &self.key, &mut self.iv, unpad)
            .map_err(|e| format!("AES decryption failed: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::block_padding::Pkcs7;

    fn decrypt_segment(data: Vec<u8>, key: &[u8; 16], iv: &[u8; 16]) -> Result<Vec<u8>, String> {
        let mut decryptor = SegmentDecryptor::new(*key, *iv);
        let mut plain = decryptor.push(&data)?.to_vec();
        plain.extend_from_slice(decryptor.finish()?);
        Ok(plain)
    }

    #[test]
    fn decrypting_in_pieces_matches_the_plaintext() {
        use aes::cipher::{BlockModeEncrypt, KeyIvInit};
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
            let mut buf = plain.clone();
            buf.resize(len + 16, 0);
            let ciphertext = cbc::Encryptor::<aes::Aes128>::new(&key.into(), &iv.into())
                .encrypt_padded::<Pkcs7>(&mut buf, len)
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

    async fn serve_body(len: usize) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let _ = stream.read(&mut [0u8; 4096]).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&vec![b'x'; len]).await;
            }
        });
        format!("http://127.0.0.1:{port}/")
    }

    #[tokio::test]
    async fn oversized_key_bodies_are_rejected_before_the_length_check() {
        let url = serve_body(2 * MAX_KEY_BYTES).await;
        let client = risuko_http::Client::builder().build().unwrap();
        let headers = RequestHeaders::new(&serde_json::Map::new(), &url);
        let error = fetch_decryption_key(&url, &client, &headers)
            .await
            .unwrap_err();
        assert!(error.contains("Failed to read key body"), "{error}");
    }

    #[test]
    fn test_iv_from_sequence() {
        let iv = iv_from_sequence(0);
        assert_eq!(iv, [0u8; 16]);

        let iv = iv_from_sequence(1);
        assert_eq!(iv[15], 1);
        assert_eq!(iv[0..15], [0u8; 15]);

        let iv = iv_from_sequence(256);
        assert_eq!(iv[14], 1);
        assert_eq!(iv[15], 0);

        let iv = iv_from_sequence(u128::from(u64::MAX) + 1);
        assert_eq!(iv[7], 1);
        assert_eq!(iv[8..16], [0u8; 8]);
    }

    #[test]
    fn test_decrypt_empty() {
        let key = [0u8; 16];
        let iv = [0u8; 16];
        let result = decrypt_segment(Vec::new(), &key, &iv);
        assert!(result.is_ok());
        assert!(result.unwrap().is_empty());
    }

    #[test]
    fn test_decrypt_invalid_length() {
        let key = [0u8; 16];
        let iv = [0u8; 16];
        let result = decrypt_segment(vec![1, 2, 3], &key, &iv);
        assert!(result.is_err());
    }

    #[test]
    fn decrypt_round_trip_in_place() {
        use aes::cipher::{BlockModeEncrypt, KeyIvInit};
        let (key, iv) = ([7u8; 16], [9u8; 16]);
        let plain = b"hello hls segment payload".to_vec();
        let mut buf = plain.clone();
        buf.resize(plain.len() + 16, 0);
        let ct = cbc::Encryptor::<aes::Aes128>::new(&key.into(), &iv.into())
            .encrypt_padded::<Pkcs7>(&mut buf, plain.len())
            .unwrap()
            .to_vec();
        assert_eq!(decrypt_segment(ct, &key, &iv).unwrap(), plain);
    }
}
