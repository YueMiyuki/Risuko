use std::collections::BTreeMap;
use std::ops::Range;

use risuko_util::yenc::{decode_yenc_line_inplace, find_line_end};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedYencPart {
    pub data: Vec<u8>,
    // Where the data belongs in the file
    pub range: Range<u64>,
    pub file_size: Option<u64>,
    pub has_explicit_range: bool,
}

type Header = BTreeMap<String, String>;

struct Article {
    begin: Option<Header>,
    part: Option<Header>,
    end: Option<Header>,
    data: Vec<u8>,
}

fn read(input: &[u8]) -> Result<Article, String> {
    let mut article = Article {
        begin: None,
        part: None,
        end: None,
        data: Vec::new(),
    };
    let mut size_limit = None;
    let mut is_reserved = false;
    let mut at = 0;
    while at < input.len() {
        if matches!(input[at], b'\r' | b'\n') {
            at += 1;
            continue;
        }
        let rest = &input[at..];
        let in_payload = article.begin.is_some();
        if !in_payload || rest.starts_with(b"=ypart ") || rest.starts_with(b"=yend ") {
            let line = &rest[..find_line_end(rest)];
            if !in_payload {
                if line.starts_with(b"=ybegin ") {
                    let header = parse_header(line, "=ybegin")?;
                    size_limit = number(&header, "size")?;
                    article.begin = Some(header);
                }
            } else if rest.starts_with(b"=yend ") {
                article.end = Some(parse_header(line, "=yend")?);
                break;
            } else {
                if article.part.is_some() {
                    return Err("multiple =ypart headers in one yEnc article".into());
                }
                let header = parse_header(line, "=ypart")?;
                if let Some(end) = number(&header, "end")? {
                    let length = number(&header, "begin")?
                        .filter(|&begin| begin > 0 && end >= begin)
                        .map(|begin| end - begin + 1);
                    let limit = length.unwrap_or(end);
                    let limit = size_limit.map_or(limit, |size: u64| size.min(limit));
                    size_limit = Some(limit);
                    if length.is_some() && !is_reserved {
                        article.data.reserve(limit.min(input.len() as u64) as usize);
                        is_reserved = true;
                    }
                }
                article.part = Some(header);
            }
            at += line.len();
            continue;
        }
        if !is_reserved {
            let left = (input.len() - at) as u64;
            article
                .data
                .reserve(size_limit.map_or(left, |limit| limit.min(left)) as usize);
            is_reserved = true;
        }
        at = decode_yenc_line_inplace(input, at, &mut article.data, size_limit)?;
        if size_limit.is_some_and(|limit| article.data.len() as u64 > limit) {
            return Err("yEnc payload exceeds the declared file size".into());
        }
    }
    Ok(article)
}

pub(super) fn decode_yenc_part(input: &[u8]) -> Result<DecodedYencPart, String> {
    let article = read(input)?;
    let begin = article.begin.ok_or("article is not yEnc encoded")?;
    let end = article.end.ok_or("yEnc article has no =yend header")?;
    let data = article.data;
    let decoded = data.len() as u64;
    let file_size = number(&begin, "size")?;
    let part_size = number(&end, "size")?.ok_or("yEnc =yend header has no size")?;
    if part_size != decoded {
        return Err(format!(
            "yEnc size mismatch: expected {part_size}, got {decoded}"
        ));
    }
    if let Some(expected) = end.get("pcrc32") {
        check_crc32(&data, expected, "pcrc32")?;
    }

    let is_multipart =
        begin.contains_key("part") || begin.contains_key("total") || article.part.is_some();
    let has_explicit_range = article.part.is_some();
    let range = match article.part {
        Some(part) => {
            let numbers = (number(&begin, "part")?, number(&part, "part")?);
            if matches!(numbers, (Some(a), Some(b)) if a != b) {
                return Err("yEnc =ypart part number disagrees with =ybegin".into());
            }
            let first = number(&part, "begin")?.ok_or("yEnc =ypart header has no begin")?;
            let last = number(&part, "end")?.ok_or("yEnc =ypart header has no end")?;
            if first == 0 || last < first {
                return Err("invalid yEnc =ypart range".into());
            }
            let range = first - 1..last;
            if range.end - range.start != decoded {
                return Err(format!(
                    "yEnc =ypart range does not match decoded payload of {decoded} bytes"
                ));
            }
            range
        }
        None if is_multipart => return Err("multipart yEnc article is missing =ypart".into()),
        None => 0..decoded,
    };
    if is_multipart && file_size.is_none() {
        return Err("multipart yEnc article has no declared total size".into());
    }
    if let Some(size) = file_size {
        if range.end > size {
            return Err("yEnc part exceeds declared file size".into());
        }
        if !has_explicit_range && size != decoded {
            return Err("single-part yEnc size does not match decoded payload".into());
        }
        if range == (0..size) {
            if let Some(expected) = end.get("crc32") {
                check_crc32(&data, expected, "crc32")?;
            }
        }
    }
    Ok(DecodedYencPart {
        data,
        range,
        file_size,
        has_explicit_range,
    })
}

fn parse_header(line: &[u8], prefix: &str) -> Result<Header, String> {
    let text = String::from_utf8_lossy(line);
    let rest = text.strip_prefix(prefix).ok_or("invalid yEnc header")?;
    let name_at = rest
        .match_indices("name=")
        .map(|(index, _)| index)
        .find(|&index| index == 0 || rest.as_bytes()[index - 1].is_ascii_whitespace());
    // The name runs to the end of the line and may look like more fields
    let (fields, name) = match name_at {
        Some(index) => (&rest[..index], rest[index + "name=".len()..].trim()),
        None => (rest, ""),
    };
    let mut header = Header::new();
    for token in fields.split_ascii_whitespace() {
        let Some((key, value)) = token.split_once('=') else {
            continue;
        };
        if key.is_empty() {
            return Err("invalid yEnc header field".into());
        }
        if !value.is_empty() {
            header
                .entry(key.to_ascii_lowercase())
                .or_insert_with(|| value.to_string());
        }
    }
    if !name.is_empty() {
        header.insert("name".into(), name.to_string());
    }
    Ok(header)
}

fn number(header: &Header, key: &str) -> Result<Option<u64>, String> {
    header
        .get(key)
        .map(|value| {
            value
                .parse()
                .map_err(|_| format!("invalid yEnc {key} value"))
        })
        .transpose()
}

fn check_crc32(data: &[u8], encoded: &str, field: &str) -> Result<(), String> {
    let expected = Some(encoded)
        .filter(|value| value.len() == 8 && value.bytes().all(|b| b.is_ascii_hexdigit()))
        .and_then(|value| u32::from_str_radix(value, 16).ok())
        .ok_or_else(|| format!("invalid yEnc {field}"))?;
    let actual = crc32fast::hash(data);
    if actual != expected {
        return Err(format!(
            "yEnc {field} mismatch: expected {expected:08x}, got {actual:08x}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_name_runs_to_end_of_line_even_when_it_is_not_utf8() {
        let mut line = b"=ybegin part=1 size=10 line= name=My Show part=2 caf".to_vec();
        line.push(0xe9);
        let header = parse_header(&line, "=ybegin").unwrap();
        assert_eq!(header["part"], "1");
        assert_eq!(header["size"], "10");
        assert!(header["name"].starts_with("My Show part=2 caf"));
        assert!(!header.contains_key("line"));
    }

    #[test]
    fn decodes_escapes_parts_and_checksums() {
        let part = decode_yenc_part(
            b"=ybegin part=2 line=128 size=4 name=x\r\n=ypart begin=3 end=4\r\n=@=J\r\n=yend size=2 pcrc32=2bfd9035\r\n",
        );
        let part = part.unwrap_err();
        assert!(part.starts_with("yEnc pcrc32 mismatch"), "{part}");
        let part = decode_yenc_part(
            b"=ybegin part=2 line=128 size=4 name=x\r\n=ypart begin=3 end=4\r\n=@=J\r\n=yend size=2\r\n",
        )
        .unwrap();
        assert_eq!(part.data, [0xd6, 0xe0]);
        assert_eq!(part.range, 2..4);
    }

    #[test]
    fn rejects_multipart_yenc_without_placement_or_total_size() {
        for article in [
            &b"=ybegin part=1 line=128 size=2 name=x\r\nkk\r\n=yend size=2\r\n"[..],
            b"=ybegin part=1 line=128 name=x\r\n=ypart begin=1 end=2\r\nkk\r\n=yend size=2\r\n",
            b"not yEnc",
        ] {
            assert!(decode_yenc_part(article).is_err());
        }
    }
}
