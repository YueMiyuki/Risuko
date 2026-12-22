#[inline(never)]
pub fn mul_add(dst: &mut [u8], src: &[u8], tables: &[[u8; 16]; 8]) {
    assert_eq!(dst.len(), src.len());
    #[cfg(target_arch = "aarch64")]
    let (dst, src) = {
        let (dst_blocks, dst_tail) = dst.as_chunks_mut::<32>();
        let (src_blocks, src_tail) = src.as_chunks::<32>();
        mul_add_neon(dst_blocks, src_blocks, tables);
        (dst_tail, src_tail)
    };
    mul_add_split(dst, src, tables);
}

#[cfg(target_arch = "aarch64")]
fn mul_add_neon(dst: &mut [[u8; 32]], src: &[[u8; 32]], tables: &[[u8; 16]; 8]) {
    use std::arch::aarch64::{
        uint8x16x2_t, vandq_u8, vdupq_n_u8, veorq_u8, vld1q_u8, vld2q_u8, vqtbl1q_u8, vshrq_n_u8,
        vst2q_u8,
    };
    // SAFETY: NEON is baseline on aarch64, and every load and store stays inside one whole array
    unsafe {
        let [t0, t1, t2, t3, t4, t5, t6, t7] = tables.map(|table| vld1q_u8(table.as_ptr()));
        let mask = vdupq_n_u8(0x0f);
        for (dst, src) in dst.iter_mut().zip(src) {
            let uint8x16x2_t(low, high) = vld2q_u8(src.as_ptr());
            let (a, b) = (vandq_u8(low, mask), vshrq_n_u8::<4>(low));
            let (c, d) = (vandq_u8(high, mask), vshrq_n_u8::<4>(high));
            let product_low = veorq_u8(
                veorq_u8(vqtbl1q_u8(t0, a), vqtbl1q_u8(t2, b)),
                veorq_u8(vqtbl1q_u8(t4, c), vqtbl1q_u8(t6, d)),
            );
            let product_high = veorq_u8(
                veorq_u8(vqtbl1q_u8(t1, a), vqtbl1q_u8(t3, b)),
                veorq_u8(vqtbl1q_u8(t5, c), vqtbl1q_u8(t7, d)),
            );
            let uint8x16x2_t(old_low, old_high) = vld2q_u8(dst.as_ptr());
            vst2q_u8(
                dst.as_mut_ptr(),
                uint8x16x2_t(
                    veorq_u8(old_low, product_low),
                    veorq_u8(old_high, product_high),
                ),
            );
        }
    }
}

fn mul_add_split(dst: &mut [u8], src: &[u8], tables: &[[u8; 16]; 8]) {
    if dst.len() < 2 {
        return;
    }
    let mut low = [0u16; 256];
    let mut high = [0u16; 256];
    for (byte, (low, high)) in low.iter_mut().zip(&mut high).enumerate() {
        let (a, b) = (byte & 0x0f, byte >> 4);
        *low = u16::from_le_bytes([tables[0][a] ^ tables[2][b], tables[1][a] ^ tables[3][b]]);
        *high = u16::from_le_bytes([tables[4][a] ^ tables[6][b], tables[5][a] ^ tables[7][b]]);
    }
    let (dst, _) = dst.as_chunks_mut::<2>();
    let (src, _) = src.as_chunks::<2>();
    for (dst, src) in dst.iter_mut().zip(src) {
        let product = low[src[0] as usize] ^ high[src[1] as usize];
        *dst = (u16::from_le_bytes(*dst) ^ product).to_le_bytes();
    }
}
