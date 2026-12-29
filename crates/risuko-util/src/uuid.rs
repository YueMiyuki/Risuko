const HEX: &[u8; 16] = b"0123456789abcdef";

pub fn format_uuid_v4(bytes: [u8; 16]) -> String {
    let mut out = format_uuid_v4_simple(bytes);
    for at in [8, 13, 18, 23] {
        out.insert(at, '-');
    }
    out
}

pub fn format_uuid_v4_simple(mut bytes: [u8; 16]) -> String {
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut out = String::with_capacity(36);
    for byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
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
