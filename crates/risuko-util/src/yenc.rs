pub fn find_line_end(bytes: &[u8]) -> usize {
    memchr::memchr2(b'\r', b'\n', bytes).unwrap_or(bytes.len())
}

#[inline(never)]
pub fn decode_yenc_line_inplace(
    input: &[u8],
    pos: usize,
    output: &mut Vec<u8>,
    decoded_cap: Option<u64>,
) -> Result<usize, String> {
    let max_out = decoded_cap.map_or(usize::MAX, |cap| cap.min(usize::MAX as u64) as usize);

    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{
            vceqq_u8, vdupq_n_u8, vld1q_u8, vmaxvq_u8, vorrq_u8, vst1q_u8, vsubq_u8,
        };
        let mut pos = pos;
        let len = input.len();
        let eq_v = unsafe { vdupq_n_u8(b'=') };
        let cr_v = unsafe { vdupq_n_u8(b'\r') };
        let lf_v = unsafe { vdupq_n_u8(b'\n') };
        let sub42 = unsafe { vdupq_n_u8(42) };
        while pos < len {
            let avail_in = len - pos;
            let avail_cap = max_out.saturating_sub(output.len());
            let run_chunks = avail_in.min(avail_cap).min(4096) / 16;
            if run_chunks > 0 {
                output.reserve(run_chunks * 16);
                let mut out_len = output.len();
                let in_ptr = input.as_ptr();
                let out_ptr = output.as_mut_ptr();
                let mut c = 0;
                while c < run_chunks {
                    // SAFETY: pos + 16 <= len and out_len + 16 <= output.capacity()
                    unsafe {
                        let v = vld1q_u8(in_ptr.add(pos));
                        let m = vorrq_u8(
                            vceqq_u8(v, eq_v),
                            vorrq_u8(vceqq_u8(v, cr_v), vceqq_u8(v, lf_v)),
                        );
                        if vmaxvq_u8(m) != 0 {
                            break;
                        }
                        vst1q_u8(out_ptr.add(out_len), vsubq_u8(v, sub42));
                    }
                    pos += 16;
                    out_len += 16;
                    c += 1;
                }
                // SAFETY: we initialized every byte up to out_len within capacity
                unsafe {
                    output.set_len(out_len);
                }
            }
            if pos >= len {
                break;
            }
            let byte = input[pos];
            if byte == b'\r' || byte == b'\n' {
                break;
            }
            if byte == b'=' {
                if pos + 1 >= len || input[pos + 1] == b'\r' || input[pos + 1] == b'\n' {
                    return Err("truncated yEnc escape".to_string());
                }
                output.push(input[pos + 1].wrapping_sub(64).wrapping_sub(42));
                pos += 2;
            } else {
                output.push(byte.wrapping_sub(42));
                pos += 1;
            }
            if output.len() > max_out {
                return Err("yEnc payload exceeds the declared file size".into());
            }
        }
        Ok(pos)
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        let line_end = find_line_end(&input[pos..]);
        let mut line = &input[pos..pos + line_end];
        output.reserve(line.len().min(max_out.saturating_sub(output.len())));
        while !line.is_empty() {
            if let Some(eq_pos) = memchr::memchr(b'=', line) {
                if eq_pos > 0 {
                    output.extend(line[..eq_pos].iter().map(|&b| b.wrapping_sub(42)));
                }
                if eq_pos + 1 >= line.len() {
                    return Err("truncated yEnc escape".to_string());
                }
                output.push(line[eq_pos + 1].wrapping_sub(64).wrapping_sub(42));
                line = &line[eq_pos + 2..];
            } else {
                output.extend(line.iter().map(|&b| b.wrapping_sub(42)));
                break;
            }
        }
        if output.len() > max_out {
            return Err("yEnc payload exceeds the declared file size".into());
        }
        Ok(pos + line_end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(payload: &[u8]) -> Vec<u8> {
        let mut encoded = Vec::new();
        for &byte in payload {
            let value = byte.wrapping_add(42);
            if matches!(value, 0 | 10 | 13 | 61) {
                encoded.extend_from_slice(&[b'=', value.wrapping_add(64)]);
            } else {
                encoded.push(value);
            }
        }
        encoded
    }

    #[test]
    fn decodes_escapes_at_every_chunk_offset() {
        for offset in 0..48 {
            let mut payload = vec![b'a'; offset];
            payload.push(b'='.wrapping_sub(42));
            payload.extend((0..=255u8).chain(0..=255));
            let mut input = encode(&payload);
            let line_len = input.len();
            input.extend_from_slice(b"\r\nnext");
            assert_eq!(find_line_end(&input), line_len);
            let mut output = Vec::new();
            let end = decode_yenc_line_inplace(&input, 0, &mut output, None).unwrap();
            assert_eq!((end, output), (line_len, payload));
        }
    }

    #[test]
    fn rejects_a_truncated_escape_and_an_oversized_line() {
        let long = [b'a'; 100];
        for input in [&b"ab=\r\n"[..], b"ab=", b"0123456789abcdef0123=\n"] {
            assert!(decode_yenc_line_inplace(input, 0, &mut Vec::new(), None).is_err());
        }
        assert!(decode_yenc_line_inplace(&long, 0, &mut Vec::new(), Some(99)).is_err());
        assert!(decode_yenc_line_inplace(&long, 0, &mut Vec::new(), Some(100)).is_ok());
    }
}
