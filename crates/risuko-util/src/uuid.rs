const HEX: &[u8; 16] = b"0123456789abcdef";

fn stamp_v4(bytes: &mut [u8; 16]) {
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
}

pub fn format_uuid_v4(mut bytes: [u8; 16]) -> String {
    stamp_v4(&mut bytes);
    let mut out = [0u8; 36];
    let mut pos = 0usize;
    for (idx, b) in bytes.into_iter().enumerate() {
        if matches!(idx, 4 | 6 | 8 | 10) {
            out[pos] = b'-';
            pos += 1;
        }
        out[pos] = HEX[(b >> 4) as usize];
        out[pos + 1] = HEX[(b & 0x0f) as usize];
        pos += 2;
    }
    // SAFETY: out contains only ASCII hex digits and '-'
    unsafe { String::from_utf8_unchecked(out.to_vec()) }
}

pub fn format_uuid_v4_simple(mut bytes: [u8; 16]) -> String {
    stamp_v4(&mut bytes);
    let mut out = [0u8; 32];
    for (idx, b) in bytes.into_iter().enumerate() {
        out[idx * 2] = HEX[(b >> 4) as usize];
        out[idx * 2 + 1] = HEX[(b & 0x0f) as usize];
    }
    // SAFETY: out contains only ASCII hex digits
    unsafe { String::from_utf8_unchecked(out.to_vec()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_rfc4122_v4_hyphenated_and_simple() {
        let raw = [
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xff, 0xef, 0xff, 0x11, 0x22, 0x33, 0x44, 0x55,
            0x66, 0x77,
        ];
        let hyphen = format_uuid_v4(raw);
        assert_eq!(hyphen, "01234567-89ab-4fef-bf11-223344556677");
        assert_eq!(hyphen.len(), 36);
        let simple = format_uuid_v4_simple(raw);
        assert_eq!(simple, "0123456789ab4fefbf11223344556677");
        assert_eq!(simple.len(), 32);
    }
}
