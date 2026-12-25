use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};

use crate::error::SlskError;
use crate::wire::{
    decompress_max, Reader, Writer, MAX_INFLATED_FOLDER, MAX_INFLATED_SEARCH, MAX_INFLATED_SHARES,
};

pub const SCHEME: &str = "slsk://";
const PATH_ESCAPE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFile {
    pub path: String,
    pub size: u64,
    pub attributes: Vec<(u32, u32)>,
}

impl RemoteFile {
    pub fn name(&self) -> &str {
        self.path.rsplit('\\').next().unwrap_or(&self.path)
    }

    pub fn folder(&self) -> &str {
        self.path.rsplit_once('\\').map_or("", |(dir, _)| dir)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteDir {
    pub path: String,
    pub files: Vec<RemoteFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResponse {
    pub username: String,
    pub token: u32,
    pub files: Vec<RemoteFile>,
    pub slot_free: bool,
    pub upload_speed: u32,
    pub queue_length: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlskTarget {
    pub username: String,
    pub path: String,
    pub size: Option<u64>,
}

impl SlskTarget {
    pub fn file_name(&self) -> &str {
        self.path.rsplit('\\').next().unwrap_or(&self.path)
    }

    pub fn to_uri(&self) -> String {
        let path = self
            .path
            .split('\\')
            .map(|part| utf8_percent_encode(part, PATH_ESCAPE).to_string())
            .collect::<Vec<_>>()
            .join("/");
        let size = self
            .size
            .map(|size| format!("?size={size}"))
            .unwrap_or_default();
        format!(
            "{SCHEME}{}/{path}{size}",
            utf8_percent_encode(&self.username, PATH_ESCAPE)
        )
    }
}

pub fn is_slsk_uri(uri: &str) -> bool {
    uri.get(..SCHEME.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(SCHEME))
}

pub fn parse_slsk_uri(uri: &str) -> Result<SlskTarget, SlskError> {
    if !is_slsk_uri(uri) {
        return Err(SlskError::Invalid("not a slsk:// link".into()));
    }
    let rest = &uri[SCHEME.len()..];
    let rest = rest.split('#').next().unwrap_or(rest);
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let size = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("size="))
        .and_then(|value| value.parse::<u64>().ok());
    let (user, path) = rest
        .split_once('/')
        .ok_or_else(|| SlskError::Invalid("slsk:// link needs a user and a file path".into()))?;
    let username = decode(user)?;
    if username.is_empty() || username.len() > 64 || username.chars().any(char::is_control) {
        return Err(SlskError::Invalid("invalid Soulseek username".into()));
    }
    let parts = path.split('/').map(decode).collect::<Result<Vec<_>, _>>()?;
    if parts.iter().all(String::is_empty)
        || parts
            .iter()
            .any(|part| part.contains('\\') || part.chars().any(char::is_control))
    {
        return Err(SlskError::Invalid("invalid Soulseek file path".into()));
    }
    Ok(SlskTarget {
        username,
        path: parts.join("\\"),
        size,
    })
}

fn decode(part: &str) -> Result<String, SlskError> {
    percent_decode_str(part)
        .decode_utf8()
        .map(|text| text.into_owned())
        .map_err(|_| SlskError::Invalid("link is not valid UTF-8".into()))
}

pub fn read_file_entry(reader: &mut Reader<'_>) -> Result<RemoteFile, SlskError> {
    if reader.u8()? == 0 {
        return Err(SlskError::Malformed("rejected file entry"));
    }
    let path = reader.str()?;
    let size = reader.u64()?;
    reader.str()?;
    let count = reader.count(8)?;
    let mut attributes = Vec::with_capacity(count);
    for _ in 0..count {
        attributes.push((reader.u32()?, reader.u32()?));
    }
    Ok(RemoteFile {
        path,
        size,
        attributes,
    })
}

pub fn write_file_entry(
    writer: Writer,
    path: &str,
    size: u64,
    attributes: &[(u32, u32)],
) -> Writer {
    let mut writer = writer
        .u8(1)
        .str(path)
        .u64(size)
        .str("")
        .u32(attributes.len() as u32);
    for (code, value) in attributes {
        writer = writer.u32(*code).u32(*value);
    }
    writer
}

pub fn parse_search_response(payload: &[u8]) -> Result<SearchResponse, SlskError> {
    let data = decompress_max(payload, MAX_INFLATED_SEARCH)?;
    let mut reader = Reader::new(&data);
    let username = reader.str()?;
    let token = reader.u32()?;
    let count = reader.count(21)?;
    let mut files = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        files.push(read_file_entry(&mut reader)?);
    }
    let slot_free = reader.bool()?;
    let upload_speed = reader.u32()?;
    let queue_length = reader.u32()?;
    Ok(SearchResponse {
        username,
        token,
        files,
        slot_free,
        upload_speed,
        queue_length,
    })
}

pub fn parse_shared_list(payload: &[u8]) -> Result<Vec<RemoteDir>, SlskError> {
    let data = decompress_max(payload, MAX_INFLATED_SHARES)?;
    read_shared_list(&data, MAX_DECODED_SHARES)
}

fn read_shared_list(data: &[u8], mut budget: usize) -> Result<Vec<RemoteDir>, SlskError> {
    let mut reader = Reader::new(data);
    let mut dirs = read_dirs(&mut reader, &mut budget)?;
    if reader.remaining() >= 8 {
        reader.u32()?;
        match read_dirs(&mut reader, &mut budget) {
            Ok(more) => dirs.extend(more),
            Err(error @ SlskError::Malformed(LIST_TOO_LARGE)) => return Err(error),
            // Some clients end with a second list that does not parse, which the first survives
            Err(_) => {}
        }
    }
    Ok(dirs)
}

// Folder names are repeated in every file path, so the inflated size does not bound the result
const MAX_DECODED_SHARES: usize = 256 << 20;
const MAX_DECODED_FOLDER: usize = 32 << 20;
const LIST_TOO_LARGE: &str = "the file list is too large";

fn read_dirs(reader: &mut Reader<'_>, budget: &mut usize) -> Result<Vec<RemoteDir>, SlskError> {
    let mut spend = |bytes: usize| {
        *budget = budget
            .checked_sub(bytes)
            .ok_or(SlskError::Malformed(LIST_TOO_LARGE))?;
        Ok::<_, SlskError>(())
    };
    let count = reader.count(8)?;
    let mut dirs = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        let path = reader.str()?;
        spend(size_of::<RemoteDir>() + path.len())?;
        let files = reader.count(14)?;
        let mut entries = Vec::with_capacity(files.min(4096));
        for _ in 0..files {
            let mut file = read_file_entry(reader)?;
            spend(size_of::<RemoteFile>() + path.len() + 1 + file.path.len())?;
            file.path = format!("{path}\\{}", file.path);
            entries.push(file);
        }
        dirs.push(RemoteDir {
            path,
            files: entries,
        });
    }
    Ok(dirs)
}

pub fn parse_folder_contents(payload: &[u8]) -> Result<(u32, String, Vec<RemoteDir>), SlskError> {
    let data = decompress_max(payload, MAX_INFLATED_FOLDER)?;
    let mut reader = Reader::new(&data);
    let token = reader.u32()?;
    let folder = reader.str()?;
    let mut budget = MAX_DECODED_FOLDER;
    Ok((token, folder, read_dirs(&mut reader, &mut budget)?))
}

pub fn sanitize_component(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_end_matches(['.', ' ']).to_string();
    let cleaned = match cleaned.as_str() {
        "" | "." | ".." => return "_".into(),
        _ => cap_length(&cap_by(&cleaned, MAX_COMPONENT, |_| 1), MAX_COMPONENT_BYTES),
    };
    if is_reserved_device_name(&cleaned) {
        format!("_{cleaned}")
    } else {
        cleaned
    }
}

pub const MAX_COMPONENT: usize = 120;
// Leaves room below the 255 byte limit for numbering and the partial file suffix
pub const MAX_COMPONENT_BYTES: usize = 200;

pub fn cap_length(name: &str, max_bytes: usize) -> String {
    let capped = cap_by(name, max_bytes, char::len_utf8);
    if is_reserved_device_name(&capped) {
        cap_by(&format!("_{capped}"), max_bytes, char::len_utf8)
    } else {
        capped
    }
}

fn cap_by(name: &str, max: usize, measure: fn(char) -> usize) -> String {
    let size = |text: &str| text.chars().map(measure).sum::<usize>();
    if size(name) <= max {
        return name.to_string();
    }
    let (stem, extension) = match name.rfind('.') {
        Some(at) if at > 0 && name[at..].chars().count() <= 12 && size(&name[at..]) < max => {
            (&name[..at], &name[at..])
        }
        Some(_) | None => (name, ""),
    };
    let mut left = max.saturating_sub(size(extension));
    let stem: String = stem
        .chars()
        .take_while(|c| match left.checked_sub(measure(*c)) {
            Some(rest) => {
                left = rest;
                true
            }
            None => false,
        })
        .collect();
    let capped = format!("{}{extension}", stem.trim_end_matches(['.', ' ']));
    if capped.is_empty() {
        "_".into()
    } else {
        capped
    }
}

fn is_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        upper.strip_prefix(prefix).is_some_and(|digit| {
            matches!(
                digit,
                "1" | "2"
                    | "3"
                    | "4"
                    | "5"
                    | "6"
                    | "7"
                    | "8"
                    | "9"
                    | "\u{b9}"
                    | "\u{b2}"
                    | "\u{b3}"
            )
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::compress;

    #[test]
    fn components_are_safe_on_windows_and_unix() {
        for (input, expected) in [
            ("..", "_"),
            (".", "_"),
            ("", "_"),
            ("a:b*c?.mp3", "a_b_c_.mp3"),
            ("name. . ", "name"),
            ("CON", "_CON"),
            ("nul.txt", "_nul.txt"),
            ("Com1.flac", "_Com1.flac"),
            ("COM0", "COM0"),
            ("console", "console"),
            ("..\\..\\evil", ".._.._evil"),
        ] {
            assert_eq!(sanitize_component(input), expected, "{input}");
        }
        let long = format!("{}.flac", "x".repeat(400));
        let capped = sanitize_component(&long);
        assert_eq!(capped.chars().count(), MAX_COMPONENT);
        assert!(capped.ends_with(".flac"));
        let multibyte = "\u{e9}".repeat(300);
        assert_eq!(
            sanitize_component(&multibyte).chars().count(),
            MAX_COMPONENT_BYTES / 2
        );
        let wide = format!("{}.flac", "\u{97f3}".repeat(300));
        let capped = sanitize_component(&wide);
        assert!(capped.len() <= MAX_COMPONENT_BYTES, "{}", capped.len());
        assert!(capped.ends_with("\u{97f3}.flac"));
        assert!(cap_length(&wide, 8).len() <= 8);
        let truncated_reserved = cap_length("CON_longname.flac", 8);
        assert!(truncated_reserved.len() <= 8, "{truncated_reserved}");
        assert!(!is_reserved_device_name(&truncated_reserved));
    }

    #[test]
    fn repeated_folder_names_cannot_exhaust_memory() {
        let folder = "d".repeat(60_000);
        let mut body = Writer::new().u32(1).str(&folder).u32(8);
        for _ in 0..8 {
            body = write_file_entry(body, "f", 1, &[]);
        }
        let data = body.finish();
        let mut small = 200_000;
        assert!(read_dirs(&mut Reader::new(&data), &mut small).is_err());
        let mut enough = 1 << 20;
        let dirs = read_dirs(&mut Reader::new(&data), &mut enough).unwrap();
        assert_eq!(dirs[0].files.len(), 8);
    }

    #[test]
    fn an_oversized_second_folder_list_is_an_error_not_a_short_listing() {
        let mut body = Writer::new()
            .u32(0)
            .u32(0)
            .u32(1)
            .str(&"d".repeat(60_000))
            .u32(8);
        for _ in 0..8 {
            body = write_file_entry(body, "f", 1, &[]);
        }
        let data = body.finish();
        assert!(read_shared_list(&data, 200_000).is_err());
        assert_eq!(read_shared_list(&data, 1 << 20).unwrap().len(), 1);
        let cut = &data[..data.len() - 4];
        assert!(read_shared_list(cut, 1 << 20).unwrap().is_empty());
    }

    #[test]
    fn uri_round_trips_with_unicode_and_spaces() {
        let target = SlskTarget {
            username: "dj bob".into(),
            path: "@@share\\Müsik & more\\01 - a#b.mp3".into(),
            size: Some(1234),
        };
        let uri = target.to_uri();
        assert!(!uri.contains(' ') && !uri.contains('#'));
        assert_eq!(parse_slsk_uri(&uri).unwrap(), target);
        let with_frag = parse_slsk_uri("slsk://alice/a/b.mp3?size=123#frag").unwrap();
        assert_eq!(with_frag.size, Some(123));
        assert_eq!(with_frag.path, "a\\b.mp3");
        let query_in_frag = parse_slsk_uri("slsk://alice/a/b.mp3#frag?size=123").unwrap();
        assert_eq!(query_in_frag.size, None);
        assert_eq!(query_in_frag.path, "a\\b.mp3");
    }

    #[test]
    fn uri_rejects_malformed_links() {
        for bad in [
            "http://x/y",
            "slsk://",
            "slsk://user",
            "slsk://user/",
            "slsk:///file",
            "slsk://user/a%5Cb",
            "slsk://user/a%00b",
            "slsk://user/%ff",
        ] {
            assert!(parse_slsk_uri(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn search_response_round_trips() {
        let mut body = Writer::new().str("alice").u32(77).u32(2);
        body = write_file_entry(body, "a\\b\\one.flac", 5, &[(0, 320), (1, 180)]);
        body = write_file_entry(body, "a\\b\\two.flac", 9, &[]);
        let packed = compress(&body.bool(true).u32(1234).u32(3).u32(0).u32(0).finish());
        let response = parse_search_response(&packed).unwrap();
        assert_eq!(response.username, "alice");
        assert_eq!(response.token, 77);
        assert_eq!(response.files.len(), 2);
        assert_eq!(response.files[0].attributes, vec![(0, 320), (1, 180)]);
        assert_eq!(response.files[1].name(), "two.flac");
        assert_eq!(response.files[1].folder(), "a\\b");
        assert!(response.slot_free);
        assert_eq!(response.queue_length, 3);
    }

    #[test]
    fn shared_list_joins_folder_and_file_names() {
        let mut body = Writer::new().u32(1).str("share\\album").u32(1);
        body = write_file_entry(body, "track.mp3", 10, &[]);
        let packed = compress(&body.u32(0).u32(0).finish());
        let dirs = parse_shared_list(&packed).unwrap();
        assert_eq!(dirs[0].files[0].path, "share\\album\\track.mp3");
    }

    #[test]
    fn hostile_counts_do_not_allocate() {
        let packed = compress(&Writer::new().str("x").u32(1).u32(u32::MAX).finish());
        assert!(parse_search_response(&packed).is_err());
    }

    #[test]
    fn component_sanitizer_blocks_traversal_and_reserved_characters() {
        assert_eq!(sanitize_component(".."), "_");
        assert_eq!(sanitize_component("a:b*c"), "a_b_c");
        assert_eq!(sanitize_component("name. "), "name");
    }
}
