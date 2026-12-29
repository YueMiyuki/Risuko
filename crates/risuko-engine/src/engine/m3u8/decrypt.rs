use risuko_util::aes128_cbc_decrypt_in_place;

const DECRYPT_CHUNK_BYTES: usize = 64 * 1024;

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
mod tests;
