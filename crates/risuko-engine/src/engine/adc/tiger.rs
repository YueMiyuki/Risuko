use std::sync::OnceLock;

const INIT_STATE: [u64; 3] = [
    0x0123_4567_89AB_CDEF,
    0xFEDC_BA98_7654_3210,
    0xF096_A5B4_C3B2_E187,
];

const SEED: &[u8; 64] = b"Tiger - A Fast New Hash Function, by Ross Anderson and Eli Biham";

type SBoxes = [[u64; 256]; 4];

fn sboxes() -> &'static SBoxes {
    static TABLES: OnceLock<Box<SBoxes>> = OnceLock::new();
    TABLES.get_or_init(|| Box::new(generate_sboxes()))
}

fn generate_sboxes() -> SBoxes {
    let mut table = [[0u64; 256]; 4];
    for sb in &mut table {
        for (j, slot) in sb.iter_mut().enumerate() {
            *slot = u64::from_le_bytes([j as u8; 8]);
        }
    }
    let mut state = INIT_STATE;
    let mut abc = 2usize;
    for _ in 0..5 {
        for i in 0..256 {
            for sb in 0..4 {
                abc += 1;
                if abc == 3 {
                    abc = 0;
                    compress_with(&table, &mut state, SEED);
                }
                for col in 0..8 {
                    let shift = col * 8;
                    let idx = ((state[abc] >> shift) & 0xff) as usize;
                    let b1 = (table[sb][i] >> shift) & 0xff;
                    let b2 = (table[sb][idx] >> shift) & 0xff;
                    let mask = !(0xffu64 << shift);
                    table[sb][i] = (table[sb][i] & mask) | (b2 << shift);
                    table[sb][idx] = (table[sb][idx] & mask) | (b1 << shift);
                }
            }
        }
    }
    table
}

#[inline(always)]
fn round(table: &SBoxes, a: &mut u64, b: &mut u64, c: &mut u64, x: u64, mul: u64) {
    *c ^= x;
    let bytes = c.to_le_bytes();
    let a2 = table[0][usize::from(bytes[0])]
        ^ table[1][usize::from(bytes[2])]
        ^ table[2][usize::from(bytes[4])]
        ^ table[3][usize::from(bytes[6])];
    let b2 = table[3][usize::from(bytes[1])]
        ^ table[2][usize::from(bytes[3])]
        ^ table[1][usize::from(bytes[5])]
        ^ table[0][usize::from(bytes[7])];
    *a = a.wrapping_sub(a2);
    *b = b.wrapping_add(b2).wrapping_mul(mul);
}

#[inline(always)]
fn pass(table: &SBoxes, a: &mut u64, b: &mut u64, c: &mut u64, x: &[u64; 8], mul: u64) {
    round(table, a, b, c, x[0], mul);
    round(table, b, c, a, x[1], mul);
    round(table, c, a, b, x[2], mul);
    round(table, a, b, c, x[3], mul);
    round(table, b, c, a, x[4], mul);
    round(table, c, a, b, x[5], mul);
    round(table, a, b, c, x[6], mul);
    round(table, b, c, a, x[7], mul);
}

#[inline(always)]
fn key_schedule(x: &mut [u64; 8]) {
    x[0] = x[0].wrapping_sub(x[7] ^ 0xA5A5_A5A5_A5A5_A5A5);
    x[1] ^= x[0];
    x[2] = x[2].wrapping_add(x[1]);
    x[3] = x[3].wrapping_sub(x[2] ^ ((!x[1]) << 19));
    x[4] ^= x[3];
    x[5] = x[5].wrapping_add(x[4]);
    x[6] = x[6].wrapping_sub(x[5] ^ ((!x[4]) >> 23));
    x[7] ^= x[6];
    x[0] = x[0].wrapping_add(x[7]);
    x[1] = x[1].wrapping_sub(x[0] ^ ((!x[7]) << 19));
    x[2] ^= x[1];
    x[3] = x[3].wrapping_add(x[2]);
    x[4] = x[4].wrapping_sub(x[3] ^ ((!x[2]) >> 23));
    x[5] ^= x[4];
    x[6] = x[6].wrapping_add(x[5]);
    x[7] = x[7].wrapping_sub(x[6] ^ 0x0123_4567_89AB_CDEF);
}

fn compress_with(table: &SBoxes, state: &mut [u64; 3], raw_block: &[u8; 64]) {
    let mut block = [0u64; 8];
    let (chunks, _) = raw_block.as_chunks::<8>();
    for (dst, chunk) in block.iter_mut().zip(chunks) {
        *dst = u64::from_le_bytes(*chunk);
    }
    let [mut a, mut b, mut c] = *state;
    pass(table, &mut a, &mut b, &mut c, &block, 5);
    key_schedule(&mut block);
    pass(table, &mut c, &mut a, &mut b, &block, 7);
    key_schedule(&mut block);
    pass(table, &mut b, &mut c, &mut a, &block, 9);
    state[0] ^= a;
    state[1] = b.wrapping_sub(state[1]);
    state[2] = c.wrapping_add(state[2]);
}

pub struct Tiger {
    state: [u64; 3],
    buf: [u8; 64],
    pos: usize,
    total_len: u64,
}

impl Tiger {
    pub fn new() -> Self {
        Self {
            state: INIT_STATE,
            buf: [0u8; 64],
            pos: 0,
            total_len: 0,
        }
    }

    pub fn digest(data: &[u8]) -> [u8; 24] {
        let mut h = Self::new();
        h.update(data);
        h.finalize()
    }

    pub fn update(&mut self, mut data: &[u8]) {
        let table = sboxes();
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.pos > 0 {
            let take = (64 - self.pos).min(data.len());
            self.buf[self.pos..self.pos + take].copy_from_slice(&data[..take]);
            self.pos += take;
            data = &data[take..];
            if self.pos == 64 {
                compress_with(table, &mut self.state, &self.buf);
                self.pos = 0;
            }
        }
        while data.len() >= 64 {
            let block: &[u8; 64] = data[..64].try_into().unwrap();
            compress_with(table, &mut self.state, block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.pos = data.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 24] {
        let table = sboxes();
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.pos] = 0x01;
        self.pos += 1;
        if self.pos > 56 {
            self.buf[self.pos..64].fill(0);
            compress_with(table, &mut self.state, &self.buf);
            self.buf.fill(0);
        } else {
            self.buf[self.pos..56].fill(0);
        }
        self.buf[56..64].copy_from_slice(&bit_len.to_le_bytes());
        compress_with(table, &mut self.state, &self.buf);

        let mut out = [0u8; 24];
        let (chunks, _) = out.as_chunks_mut::<8>();
        for (chunk, word) in chunks.iter_mut().zip(self.state.iter()) {
            *chunk = word.to_le_bytes();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::Tiger;

    fn hex(bytes: [u8; 24]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn matches_published_tiger_192_vectors() {
        assert_eq!(
            hex(Tiger::digest(b"")),
            "3293ac630c13f0245f92bbb1766e16167a4e58492dde73f3"
        );
        assert_eq!(
            hex(Tiger::digest(b"abc")),
            "2aab1484e8c158f2bfb8c5ff41b57a525129131c957b5f93"
        );
        assert_eq!(
            hex(Tiger::digest(b"Tiger")),
            "dd00230799f5009fec6debc838bb6a27df2b9d6f110c7937"
        );
        assert_eq!(
            hex(Tiger::digest(b"hello world")),
            "4c8fbddae0b6f25832af45e7c62811bb64ec3e43691e9cc3"
        );
        assert_eq!(
            hex(Tiger::digest(
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+-"
            )),
            "f71c8583902afb879edfe610f82c0d4786a3a534504486b5"
        );
    }
}
