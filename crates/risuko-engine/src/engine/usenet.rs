use std::future::Future;
use std::path::Path;
use std::pin::Pin;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsenetProviderProfile {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub security_mode: String,
    pub enabled: bool,
    pub priority: i32,
    pub max_connections: u32,
    pub allow_plain: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsenetCredentials {
    pub username: Option<String>,
    pub password: Option<String>,
}

pub type ResolveFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<UsenetCredentials>, String>> + Send + 'a>>;

pub trait UsenetCredentialResolver: Send + Sync {
    fn resolve<'a>(&'a self, profile_id: &'a str) -> ResolveFuture<'a>;
}

pub fn validate_provider_profile(profile: &UsenetProviderProfile) -> Result<(), String> {
    if profile.id.trim().is_empty() || profile.host.trim().is_empty() {
        return Err("Usenet provider id and host are required".into());
    }
    if profile.port == 0 {
        return Err("Usenet provider port must be between 1 and 65535".into());
    }
    if !matches!(
        profile.security_mode.as_str(),
        "implicit-tls" | "starttls" | "plain"
    ) {
        return Err("Unsupported Usenet security mode".into());
    }
    if profile.security_mode == "plain" && !profile.allow_plain {
        return Err("Plain NNTP requires explicit per-profile opt-in".into());
    }
    if profile.max_connections == 0 {
        return Err("Usenet provider max connections must be positive".into());
    }
    Ok(())
}

pub const MAX_NZB_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_NZB_FILES: usize = 100_000;
pub const MAX_SEGMENTS_PER_FILE: usize = 100_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NzbSegment {
    pub number: u32,
    pub bytes: u64,
    pub message_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NzbFile {
    pub name: String,
    pub subject: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<u64>,
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(default)]
    pub segments: Vec<NzbSegment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NzbDocument {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    pub files: Vec<NzbFile>,
}

struct RawNzb {
    head: Option<RawHead>,
    files: Vec<RawFile>,
}

struct RawHead {
    meta: Vec<RawMeta>,
}

struct RawMeta {
    kind: Option<String>,
    value: Option<String>,
}

struct RawFile {
    poster: Option<String>,
    date: Option<String>,
    subject: String,
    groups: Option<RawGroups>,
    segments: Option<RawSegments>,
}

struct RawGroups {
    groups: Vec<String>,
}

struct RawSegments {
    segments: Vec<RawSegment>,
}

struct RawSegment {
    bytes: u64,
    number: u32,
    message_id: Option<String>,
}

fn xml_local_name(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

fn xml_unescape(raw: &str) -> Result<String, String> {
    if !raw.contains('&') {
        return Ok(raw.to_string());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            return Err("unterminated XML entity".into());
        };
        let entity = &after[..semi];
        match entity {
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "amp" => out.push('&'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            s if s.starts_with('#') => {
                let code = if let Some(hex) = s.strip_prefix("#x").or_else(|| s.strip_prefix("#X"))
                {
                    u32::from_str_radix(hex, 16)
                        .map_err(|_| format!("invalid XML hex entity &{entity};"))?
                } else {
                    s[1..]
                        .parse::<u32>()
                        .map_err(|_| format!("invalid XML numeric entity &{entity};"))?
                };
                let ch = char::from_u32(code)
                    .ok_or_else(|| format!("invalid Unicode scalar in entity &{entity};"))?;
                out.push(ch);
            }
            _ => return Err(format!("unsupported XML entity &{entity};")),
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

struct XmlAttr {
    name: String,
    value: String,
}

enum XmlEvent {
    Start {
        name: String,
        attrs: Vec<XmlAttr>,
        self_closing: bool,
    },
    End(String),
    Text(String),
}

fn tokenize_xml(input: &str) -> Result<Vec<XmlEvent>, String> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut events = Vec::new();
    let mut stack: Vec<String> = Vec::new();

    while i < bytes.len() {
        if bytes[i] != b'<' {
            let start = i;
            while i < bytes.len() && bytes[i] != b'<' {
                i += 1;
            }
            let text = xml_unescape(&input[start..i])?;
            events.push(XmlEvent::Text(text));
            continue;
        }
        let rest = &input[i..];
        if rest.starts_with("<!--") {
            let Some(end) = rest.find("-->") else {
                return Err("unterminated XML comment".into());
            };
            i += end + 3;
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            let Some(end) = rest.find("]]>") else {
                return Err("unterminated CDATA section".into());
            };
            events.push(XmlEvent::Text(rest[9..end].to_string()));
            i += end + 3;
            continue;
        }
        if rest.starts_with("<?") {
            let Some(end) = rest.find("?>") else {
                return Err("unterminated XML processing instruction".into());
            };
            i += end + 2;
            continue;
        }
        if rest.starts_with("<!") {
            let mut j = i + 2;
            let mut bracket_depth = 0usize;
            let mut quote: Option<u8> = None;
            let mut found = false;
            while j < bytes.len() {
                let b = bytes[j];
                if let Some(q) = quote {
                    if b == q {
                        quote = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'[' {
                    bracket_depth += 1;
                } else if b == b']' && bracket_depth > 0 {
                    bracket_depth -= 1;
                } else if b == b'>' && bracket_depth == 0 {
                    j += 1;
                    found = true;
                    break;
                }
                j += 1;
            }
            if !found {
                return Err("unterminated XML declaration".into());
            }
            i = j;
            continue;
        }
        if rest.starts_with("</") {
            i += 2;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let name_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                i += 1;
            }
            let name = xml_local_name(&input[name_start..i]).to_string();
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() || bytes[i] != b'>' {
                return Err(format!("malformed closing tag </{name}>"));
            }
            i += 1;
            let Some(opened) = stack.pop() else {
                return Err(format!("unexpected closing tag </{name}>"));
            };
            if opened != name {
                return Err(format!("mismatched closing tag </{name}> for <{opened}>"));
            }
            events.push(XmlEvent::End(name));
            continue;
        }

        i += 1;
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'>'
            && bytes[i] != b'/'
        {
            i += 1;
        }
        if i == name_start {
            return Err("empty XML tag name".into());
        }
        let name = xml_local_name(&input[name_start..i]).to_string();
        let mut attrs = Vec::new();
        let mut self_closing = false;

        loop {
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                return Err(format!("unterminated tag <{name}>"));
            }
            if bytes[i] == b'>' {
                i += 1;
                break;
            }
            if bytes[i] == b'/' {
                if i + 1 >= bytes.len() || bytes[i + 1] != b'>' {
                    return Err(format!("malformed self-closing tag <{name}/>"));
                }
                i += 2;
                self_closing = true;
                break;
            }
            let key_start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && bytes[i] != b'='
                && bytes[i] != b'>'
                && bytes[i] != b'/'
            {
                i += 1;
            }
            if i == key_start {
                return Err(format!("invalid attribute in <{name}>"));
            }
            let key = xml_local_name(&input[key_start..i]).to_string();
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() || bytes[i] != b'=' {
                return Err(format!("missing '=' after attribute {key}"));
            }
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() || (bytes[i] != b'"' && bytes[i] != b'\'') {
                return Err(format!("unquoted attribute value for {key}"));
            }
            let quote = bytes[i];
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            if i >= bytes.len() {
                return Err(format!("unterminated attribute value for {key}"));
            }
            let val = xml_unescape(&input[val_start..i])?;
            i += 1;
            attrs.push(XmlAttr {
                name: key,
                value: val,
            });
        }

        if !self_closing {
            stack.push(name.clone());
        }
        events.push(XmlEvent::Start {
            name,
            attrs,
            self_closing,
        });
    }

    if let Some(unclosed) = stack.pop() {
        return Err(format!("unclosed XML tag <{unclosed}>"));
    }
    Ok(events)
}

fn find_attr<'a>(attrs: &'a [XmlAttr], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|a| a.name == key)
        .map(|a| a.value.as_str())
}

fn parse_raw_nzb(xml: &str) -> Result<RawNzb, String> {
    let events = tokenize_xml(xml)?;
    let mut nzb: Option<RawNzb> = None;
    let mut in_head = false;
    let mut cur_meta: Option<(Option<String>, String)> = None;
    let mut cur_file: Option<RawFile> = None;
    let mut in_groups = false;
    let mut cur_group: Option<String> = None;
    let mut in_segments = false;
    let mut cur_segment: Option<(u64, u32, String)> = None;
    let mut depth = 0usize;

    for ev in events {
        match ev {
            XmlEvent::Start {
                name,
                attrs,
                self_closing,
            } => {
                if depth == 0 {
                    if name != "nzb" {
                        return Err(format!("expected <nzb> root element, found <{name}>"));
                    }
                    nzb = Some(RawNzb {
                        head: None,
                        files: Vec::new(),
                    });
                } else if depth == 1 {
                    match name.as_str() {
                        "head" => {
                            if let Some(ref mut doc) = nzb {
                                doc.head.get_or_insert(RawHead { meta: Vec::new() });
                            }
                            if !self_closing {
                                in_head = true;
                            }
                        }
                        "file" => {
                            let file = RawFile {
                                poster: find_attr(&attrs, "poster").map(str::to_string),
                                date: find_attr(&attrs, "date").map(str::to_string),
                                subject: find_attr(&attrs, "subject")
                                    .unwrap_or_default()
                                    .to_string(),
                                groups: None,
                                segments: None,
                            };
                            if self_closing {
                                if let Some(ref mut doc) = nzb {
                                    doc.files.push(file);
                                }
                            } else {
                                cur_file = Some(file);
                            }
                        }
                        _ => {}
                    }
                } else if depth == 2 {
                    if in_head && name == "meta" {
                        let kind = find_attr(&attrs, "type").map(str::to_string);
                        if self_closing {
                            if let Some(head) = nzb.as_mut().and_then(|d| d.head.as_mut()) {
                                head.meta.push(RawMeta { kind, value: None });
                            }
                        } else {
                            cur_meta = Some((kind, String::new()));
                        }
                    } else if let Some(ref mut file) = cur_file {
                        match name.as_str() {
                            "groups" => {
                                file.groups.get_or_insert(RawGroups { groups: Vec::new() });
                                if !self_closing {
                                    in_groups = true;
                                }
                            }
                            "segments" => {
                                file.segments.get_or_insert(RawSegments {
                                    segments: Vec::new(),
                                });
                                if !self_closing {
                                    in_segments = true;
                                }
                            }
                            _ => {}
                        }
                    }
                } else if depth == 3 {
                    if in_groups && name == "group" {
                        if self_closing {
                            if let Some(groups) = cur_file.as_mut().and_then(|f| f.groups.as_mut())
                            {
                                groups.groups.push(String::new());
                            }
                        } else {
                            cur_group = Some(String::new());
                        }
                    } else if in_segments && name == "segment" {
                        let bytes = find_attr(&attrs, "bytes")
                            .ok_or_else(|| "missing @bytes on <segment>".to_string())?
                            .trim()
                            .parse::<u64>()
                            .map_err(|_| "invalid @bytes on <segment>".to_string())?;
                        let number = find_attr(&attrs, "number")
                            .ok_or_else(|| "missing @number on <segment>".to_string())?
                            .trim()
                            .parse::<u32>()
                            .map_err(|_| "invalid @number on <segment>".to_string())?;
                        if self_closing {
                            if let Some(segs) = cur_file.as_mut().and_then(|f| f.segments.as_mut())
                            {
                                segs.segments.push(RawSegment {
                                    bytes,
                                    number,
                                    message_id: None,
                                });
                            }
                        } else {
                            cur_segment = Some((bytes, number, String::new()));
                        }
                    }
                }
                if !self_closing {
                    depth += 1;
                }
            }
            XmlEvent::Text(text) => {
                if let Some((_, ref mut buf)) = cur_meta {
                    buf.push_str(&text);
                } else if let Some(ref mut buf) = cur_group {
                    buf.push_str(&text);
                } else if let Some((_, _, ref mut buf)) = cur_segment {
                    buf.push_str(&text);
                }
            }
            XmlEvent::End(name) => {
                depth = depth.saturating_sub(1);
                if depth == 3 {
                    if name == "group" {
                        if let Some(val) = cur_group.take() {
                            if let Some(groups) = cur_file.as_mut().and_then(|f| f.groups.as_mut())
                            {
                                groups.groups.push(val);
                            }
                        }
                    } else if name == "segment" {
                        if let Some((bytes, number, val)) = cur_segment.take() {
                            if let Some(segs) = cur_file.as_mut().and_then(|f| f.segments.as_mut())
                            {
                                segs.segments.push(RawSegment {
                                    bytes,
                                    number,
                                    message_id: if val.is_empty() { None } else { Some(val) },
                                });
                            }
                        }
                    }
                } else if depth == 2 {
                    if in_head && name == "meta" {
                        if let Some((kind, val)) = cur_meta.take() {
                            if let Some(head) = nzb.as_mut().and_then(|d| d.head.as_mut()) {
                                head.meta.push(RawMeta {
                                    kind,
                                    value: if val.is_empty() { None } else { Some(val) },
                                });
                            }
                        }
                    } else if name == "groups" {
                        in_groups = false;
                    } else if name == "segments" {
                        in_segments = false;
                    }
                } else if depth == 1 {
                    if name == "head" {
                        in_head = false;
                    } else if name == "file" {
                        if let Some(file) = cur_file.take() {
                            if let Some(ref mut doc) = nzb {
                                doc.files.push(file);
                            }
                        }
                    }
                }
            }
        }
    }

    nzb.ok_or_else(|| "missing <nzb> root element".into())
}

pub fn parse(bytes: &[u8]) -> Result<NzbDocument, String> {
    if bytes.is_empty() {
        return Err("NZB payload is empty".into());
    }
    if bytes.len() > MAX_NZB_BYTES {
        return Err(format!("NZB payload exceeds {} bytes", MAX_NZB_BYTES));
    }
    let xml = std::str::from_utf8(bytes).map_err(|e| format!("NZB is not UTF-8: {e}"))?;
    let raw = parse_raw_nzb(xml).map_err(|e| format!("NZB parse error: {e}"))?;
    if raw.files.is_empty() {
        return Err("NZB has no files".into());
    }
    if raw.files.len() > MAX_NZB_FILES {
        return Err(format!("NZB contains more than {MAX_NZB_FILES} files"));
    }

    let (title, category) = raw
        .head
        .map(|head| {
            head.meta
                .into_iter()
                .fold((None, None), |(title, category), meta| {
                    let kind = meta.kind.unwrap_or_default();
                    let value = meta.value.unwrap_or_default().trim().to_string();
                    if value.is_empty() {
                        return (title, category);
                    }
                    if (kind.eq_ignore_ascii_case("title") || kind.eq_ignore_ascii_case("name"))
                        && title.is_none()
                    {
                        (Some(value), category)
                    } else if kind.eq_ignore_ascii_case("category") && category.is_none() {
                        (title, Some(value))
                    } else {
                        (title, category)
                    }
                })
        })
        .unwrap_or((None, None));

    let mut files = Vec::with_capacity(raw.files.len());
    for raw_file in raw.files {
        let subject = raw_file.subject.trim().to_string();
        let name = subject_filename(&subject)
            .ok_or_else(|| "NZB file has no usable filename".to_string())?;
        let groups = raw_file
            .groups
            .map(|groups| {
                groups
                    .groups
                    .into_iter()
                    .map(|group| group.trim().to_string())
                    .filter(|group| !group.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if groups.is_empty() {
            return Err(format!("NZB file {name:?} has no newsgroup"));
        }
        let mut segments = raw_file
            .segments
            .ok_or_else(|| format!("NZB file {name:?} has no segments"))?
            .segments
            .into_iter()
            .map(|segment| {
                let message_id = segment
                    .message_id
                    .ok_or_else(|| format!("NZB file {name:?} has a segment without a message id"))?
                    .trim()
                    .to_string();
                if message_id.is_empty() {
                    return Err(format!("NZB file {name:?} has an empty message id"));
                }
                if segment.number == 0 {
                    return Err(format!("NZB file {name:?} has segment number 0"));
                }
                if segment.bytes == 0 {
                    return Err(format!(
                        "NZB file {name:?} has a segment with no byte count"
                    ));
                }
                Ok(NzbSegment {
                    number: segment.number,
                    bytes: segment.bytes,
                    message_id,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        if segments.is_empty() {
            return Err(format!("NZB file {name:?} has no usable segments"));
        }
        if segments.len() > MAX_SEGMENTS_PER_FILE {
            return Err(format!("NZB file {name:?} has too many segments"));
        }
        segments.sort_by_key(|segment| segment.number);
        if segments
            .windows(2)
            .any(|window| window[0].number == window[1].number)
        {
            return Err(format!("NZB file {name:?} has duplicate segment numbers"));
        }
        files.push(NzbFile {
            name,
            subject,
            poster: raw_file
                .poster
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty()),
            date: raw_file.date.and_then(|value| value.trim().parse().ok()),
            groups,
            segments,
        });
    }

    Ok(NzbDocument {
        title,
        category,
        files,
    })
}

fn last_quoted(subject: &str) -> Option<&str> {
    let parts: Vec<&str> = subject.split('"').collect();
    parts
        .iter()
        .enumerate()
        .rev()
        .find(|(i, part)| i % 2 == 1 && i + 1 < parts.len() && !part.trim().is_empty())
        .map(|(_, part)| part.trim())
}

fn unquoted_tail(subject: &str) -> &str {
    let mut value = subject.trim();
    if let Some((_, suffix)) = value.rsplit_once(" - ") {
        value = suffix.trim();
    }
    for marker in [" yEnc", " yEnc) ", " yEnc]"] {
        if let Some((prefix, _)) = value.split_once(marker) {
            value = prefix.trim();
        }
    }
    value
}

fn has_extension(name: &str) -> bool {
    name.trim_matches(['"', '\''])
        .rsplit_once('.')
        .is_some_and(|(stem, ext)| {
            !stem.is_empty()
                && (1..=8).contains(&ext.len())
                && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

fn subject_filename(subject: &str) -> Option<String> {
    let tail = unquoted_tail(subject);
    let mut value = match last_quoted(subject) {
        Some(quoted) if has_extension(quoted) || !has_extension(tail) => quoted,
        _ => tail,
    };
    value = value.trim_matches(['"', '\'']);
    let value = value
        .replace("[1/1]", "")
        .replace("[1/", "")
        .trim()
        .to_string();
    let base = Path::new(&value)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or(value);
    let safe = crate::engine::util::safe_filename(&base, "");
    (!safe.is_empty()).then_some(safe)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileRole {
    Data,
    Par2Index,
    Par2Volume { blocks: Option<u32> },
}

pub fn file_role(name: &str) -> FileRole {
    let lower = name.to_ascii_lowercase();
    let Some(stem) = lower.strip_suffix(".par2") else {
        return FileRole::Data;
    };
    let Some(at) = stem.rfind(".vol") else {
        return FileRole::Par2Index;
    };
    let range = &stem[at + 4..];
    if !range.starts_with(|c: char| c.is_ascii_digit()) {
        return FileRole::Par2Index;
    }
    let blocks = range
        .split_once(['+', '-'])
        .filter(|(first, count)| {
            !first.is_empty()
                && !count.is_empty()
                && first.bytes().all(|b| b.is_ascii_digit())
                && count.bytes().all(|b| b.is_ascii_digit())
        })
        .and_then(|(_, count)| count.parse().ok());
    FileRole::Par2Volume { blocks }
}

pub fn deferred_par2_volumes<S: AsRef<str>>(names: &[S]) -> Vec<usize> {
    let roles: Vec<FileRole> = names.iter().map(|name| file_role(name.as_ref())).collect();
    let mut deferred: Vec<usize> = roles
        .iter()
        .enumerate()
        .filter(|(_, role)| matches!(role, FileRole::Par2Volume { .. }))
        .map(|(index, _)| index)
        .collect();
    if !roles.contains(&FileRole::Par2Index) {
        let smallest = (0..deferred.len()).min_by_key(|position| {
            let index = deferred[*position];
            let blocks = match roles[index] {
                FileRole::Par2Volume { blocks } => blocks.unwrap_or(u32::MAX),
                _ => u32::MAX,
            };
            (blocks, index)
        });
        if let Some(position) = smallest {
            deferred.remove(position);
        }
    }
    deferred
}

#[cfg(test)]
mod tests {
    #[test]
    fn deferral_keeps_one_volume_when_the_set_has_no_index() {
        let with_index = ["a.mkv", "a.par2", "a.vol0+1.par2", "a.vol1+2.par2"];
        assert_eq!(deferred_par2_volumes(&with_index), [2, 3]);
        let without_index = ["a.mkv", "a.vol1+2.par2", "a.vol0+1.par2"];
        assert_eq!(deferred_par2_volumes(&without_index), [1]);
        assert!(deferred_par2_volumes(&["a.mkv"]).is_empty());
    }

    #[test]
    fn file_roles_separate_par2_index_and_recovery_volumes() {
        assert_eq!(file_role("movie.mkv"), FileRole::Data);
        assert_eq!(file_role("movie.par2"), FileRole::Par2Index);
        assert_eq!(file_role("MOVIE.PAR2"), FileRole::Par2Index);
        assert_eq!(
            file_role("movie.vol003+004.par2"),
            FileRole::Par2Volume { blocks: Some(4) }
        );
        assert_eq!(
            file_role("movie.mkv.vol00+01.PAR2"),
            FileRole::Par2Volume { blocks: Some(1) }
        );
        assert_eq!(
            file_role("movie.vol1.par2"),
            FileRole::Par2Volume { blocks: None }
        );
        assert_eq!(file_role("movie.volume.par2"), FileRole::Par2Index);
        assert_eq!(file_role("movie.par2.txt"), FileRole::Data);
    }

    use super::*;

    const SAMPLE: &[u8] = br#"<?xml version="1.0"?>
<nzb xmlns="http://www.newzbin.com/DTD/2003/nzb">
  <head><meta type="title">Release Name</meta><meta type="category">TV</meta><meta type="password">private</meta></head>
  <file poster="poster@example" date="1700000000" subject="Release.part01.rar yEnc">
    <groups><group>alt.binaries.example</group></groups>
    <segments><segment bytes="42" number="1">&lt;one@example&gt;</segment></segments>
  </file>
</nzb>"#;

    #[test]
    fn parses_title_groups_and_segments() {
        let doc = parse(SAMPLE).unwrap();
        assert_eq!(doc.title.as_deref(), Some("Release Name"));
        assert_eq!(doc.category.as_deref(), Some("TV"));
        assert_eq!(doc.files[0].name, "Release.part01.rar");
        assert_eq!(doc.files[0].segments[0].message_id, "<one@example>");
        assert_eq!(doc.files[0].date, Some(1_700_000_000));
        let encoded = serde_json::to_string(&doc).unwrap();
        assert!(!encoded.contains("private"));
    }

    #[test]
    fn rejects_missing_group_and_duplicate_numbers() {
        let missing_group = br#"<nzb><file subject="x.bin"><segments><segment number="1">a</segment></segments></file></nzb>"#;
        assert!(parse(missing_group).is_err());
        let duplicate = br#"<nzb><file subject="x.bin"><groups><group>a</group></groups><segments><segment number="1">a</segment><segment number="1">b</segment></segments></file></nzb>"#;
        assert!(parse(duplicate).is_err());

        let missing_id = br#"<nzb><file subject="x.bin"><groups><group>a</group></groups><segments><segment number="1"/></segments></file></nzb>"#;
        assert!(parse(missing_id).is_err());
    }

    #[test]
    fn extracts_quoted_filename_after_a_multipart_subject_prefix() {
        assert_eq!(
            subject_filename(
                r#"reftestnzb 100MB [01/13] - "rar-files.part01.rar" yEnc (1/37) 26214400"#,
            )
            .as_deref(),
            Some("rar-files.part01.rar")
        );
        assert_eq!(
            subject_filename(r#"[1/5] - "Artist - Track.mp3" yEnc (1/9)"#).as_deref(),
            Some("Artist - Track.mp3")
        );
        assert_eq!(
            subject_filename("some post - plain.bin yEnc (1/2)").as_deref(),
            Some("plain.bin")
        );
    }

    #[test]
    fn a_quoted_release_title_does_not_hide_the_attachment_name() {
        assert_eq!(
            subject_filename(r#""Release Name" - movie.part01.rar yEnc (1/9)"#).as_deref(),
            Some("movie.part01.rar")
        );
        assert_eq!(
            subject_filename(r#""Release Name" [01/10] - "movie.part01.rar" yEnc (1/9)"#)
                .as_deref(),
            Some("movie.part01.rar")
        );
        assert_eq!(
            subject_filename(r#"[1/5] - "file.rar" - 1.2 GB yEnc (1/10)"#).as_deref(),
            Some("file.rar")
        );
    }

    #[test]
    fn an_obfuscated_quoted_name_without_an_extension_is_kept() {
        assert_eq!(
            subject_filename(r#"Title [01/10] "5a8f3b2c9d" yEnc (1/5)"#).as_deref(),
            Some("5a8f3b2c9d")
        );
        assert_eq!(
            subject_filename(r#""5a8f3b2c9d" yEnc (1/1)"#).as_deref(),
            Some("5a8f3b2c9d")
        );
    }

    #[test]
    fn an_unbalanced_quote_falls_back_to_the_unquoted_tail() {
        assert_eq!(
            subject_filename(r#"post - "plain.bin yEnc (1/2)"#).as_deref(),
            Some("plain.bin")
        );
    }

    #[test]
    fn rejects_missing_or_zero_segment_byte_counts() {
        let missing = br#"<nzb><file subject="x.bin"><groups><group>a</group></groups><segments><segment number="1">a</segment></segments></file></nzb>"#;
        assert!(parse(missing).is_err());
        let zero = br#"<nzb><file subject="x.bin"><groups><group>a</group></groups><segments><segment bytes="0" number="1">a</segment></segments></file></nzb>"#;
        assert!(parse(zero).is_err());
    }

    #[test]
    fn rejects_subjects_without_a_usable_filename() {
        let empty = br#"<nzb><file subject="..."><groups><group>a</group></groups><segments><segment bytes="1" number="1">a</segment></segments></file></nzb>"#;
        assert!(parse(empty).is_err());
    }

    #[test]
    fn plain_transport_requires_explicit_opt_in() {
        let mut profile = UsenetProviderProfile {
            id: "p".into(),
            name: "Provider".into(),
            host: "news.example".into(),
            port: 119,
            security_mode: "plain".into(),
            enabled: true,
            priority: 0,
            max_connections: 4,
            allow_plain: false,
            deleted_at: None,
            updated_at: None,
        };
        assert!(validate_provider_profile(&profile).is_err());
        profile.allow_plain = true;
        assert!(validate_provider_profile(&profile).is_ok());
    }
}
