use std::borrow::Cow;
use std::path::Path;

use super::xml::{Token, Xml};
use crate::engine::task::{UsenetTaskFile, UsenetTaskSegment};

const MAX_NZB_BYTES: usize = 16 * 1024 * 1024;
const MAX_NZB_FILES: usize = 100_000;
const MAX_SEGMENTS_PER_FILE: usize = 100_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nzb {
    pub title: Option<String>,
    pub files: Vec<UsenetTaskFile>,
}

#[derive(Default)]
struct Reader {
    path: Vec<String>,
    text: String,
    title: Option<String>,
    meta_type: String,
    files: Vec<UsenetTaskFile>,
    subject: String,
    groups: Vec<String>,
    segments: Vec<UsenetTaskSegment>,
    has_segment_list: bool,
    segment: (u32, u64),
}

impl Reader {
    fn inside(&self, path: &[&str]) -> bool {
        self.path
            .iter()
            .map(String::as_str)
            .eq(path.iter().copied())
    }

    fn open(&mut self, name: &str, attributes: Vec<(&str, String)>) -> Result<(), String> {
        if self.path.is_empty() && name != "nzb" {
            return Err(format!("expected <nzb> root element, found <{name}>"));
        }
        self.path.push(name.to_string());
        self.text.clear();
        let attribute = |key: &str| {
            attributes
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| value.as_str())
        };
        if self.inside(&["nzb", "head", "meta"]) {
            self.meta_type = attribute("type").unwrap_or_default().to_ascii_lowercase();
        } else if self.inside(&["nzb", "file"]) {
            self.subject = attribute("subject").unwrap_or_default().trim().to_string();
            self.groups.clear();
            self.segments.clear();
            self.has_segment_list = false;
        } else if self.inside(&["nzb", "file", "segments"]) {
            self.has_segment_list = true;
        } else if self.inside(&["nzb", "file", "segments", "segment"]) {
            let number = |key: &str| -> Result<u64, String> {
                attribute(key)
                    .ok_or_else(|| format!("missing @{key} on <segment>"))?
                    .trim()
                    .parse()
                    .map_err(|_| format!("invalid @{key} on <segment>"))
            };
            let index = u32::try_from(number("number")?)
                .map_err(|_| "invalid @number on <segment>".to_string())?;
            self.segment = (index, number("bytes")?);
        }
        Ok(())
    }

    fn close(&mut self) -> Result<(), String> {
        let value = self.text.trim();
        if self.inside(&["nzb", "head", "meta"]) {
            let names_it = matches!(self.meta_type.as_str(), "title" | "name");
            if names_it && self.title.is_none() && !value.is_empty() {
                self.title = Some(value.to_string());
            }
        } else if self.inside(&["nzb", "file", "groups", "group"]) {
            if !value.is_empty() {
                self.groups.push(value.to_string());
            }
        } else if self.inside(&["nzb", "file", "segments", "segment"]) {
            let (number, bytes) = self.segment;
            self.segments.push(UsenetTaskSegment {
                number,
                bytes,
                message_id: value.to_string(),
            });
            if self.segments.len() > MAX_SEGMENTS_PER_FILE {
                return Err("NZB file has too many segments".into());
            }
        } else if self.inside(&["nzb", "file"]) {
            let file = self.finish_file()?;
            self.files.push(file);
            if self.files.len() > MAX_NZB_FILES {
                return Err(format!("NZB contains more than {MAX_NZB_FILES} files"));
            }
        }
        self.path.pop();
        self.text.clear();
        Ok(())
    }

    fn finish_file(&mut self) -> Result<UsenetTaskFile, String> {
        let subject = std::mem::take(&mut self.subject);
        let name = subject_filename(&subject).ok_or("NZB file has no usable filename")?;
        let fail = |problem: &str| Err(format!("NZB file {name:?} {problem}"));
        if self.groups.is_empty() {
            return fail("has no newsgroup");
        }
        if !self.has_segment_list {
            return fail("has no segments");
        }
        if self.segments.is_empty() {
            return fail("has no usable segments");
        }
        for segment in &self.segments {
            if segment.message_id.is_empty() {
                return fail("has a segment without a message id");
            }
            if segment.number == 0 {
                return fail("has segment number 0");
            }
            if segment.bytes == 0 {
                return fail("has a segment with no byte count");
            }
        }
        self.segments.sort_by_key(|segment| segment.number);
        if self.segments.windows(2).any(|w| w[0].number == w[1].number) {
            return fail("has duplicate segment numbers");
        }
        Ok(UsenetTaskFile {
            name,
            subject,
            groups: std::mem::take(&mut self.groups),
            segments: std::mem::take(&mut self.segments),
        })
    }
}

fn decode_text(bytes: &[u8]) -> Result<Cow<'_, str>, String> {
    let error = match std::str::from_utf8(bytes) {
        Ok(text) => return Ok(Cow::Borrowed(text)),
        Err(error) => error,
    };
    let prolog = bytes.split(|&byte| byte == b'>').next().unwrap_or_default();
    let prolog = String::from_utf8_lossy(prolog).to_ascii_lowercase();
    if ["iso-8859-1", "latin1", "windows-1252"]
        .iter()
        .any(|name| prolog.contains(name))
    {
        return Ok(Cow::Owned(bytes.iter().map(|&b| char::from(b)).collect()));
    }
    Err(format!("NZB is not UTF-8: {error}"))
}

fn read(xml: &str) -> Result<Reader, String> {
    let mut reader = Reader::default();
    let mut tokens = Xml::new(xml);
    let mut has_root = false;
    while let Some(token) = tokens.next()? {
        match token {
            Token::Open(name, attributes) => {
                has_root = true;
                reader.open(name, attributes)?;
            }
            Token::Text(text) => reader.text.push_str(&text),
            Token::Close => reader.close()?,
        }
    }
    if !has_root {
        return Err("missing <nzb> root element".into());
    }
    Ok(reader)
}

pub fn parse(bytes: &[u8]) -> Result<Nzb, String> {
    if bytes.is_empty() {
        return Err("NZB payload is empty".into());
    }
    if bytes.len() > MAX_NZB_BYTES {
        return Err(format!("NZB payload exceeds {MAX_NZB_BYTES} bytes"));
    }
    let reader = read(&decode_text(bytes)?).map_err(|error| format!("NZB parse error: {error}"))?;
    if reader.files.is_empty() {
        return Err("NZB has no files".into());
    }
    Ok(Nzb {
        title: reader.title,
        files: reader.files,
    })
}

fn last_quoted(subject: &str) -> Option<&str> {
    let parts: Vec<&str> = subject.split('"').collect();
    // The part after the last quote character was never closed
    let closed = parts.len().saturating_sub(1);
    parts[..closed]
        .iter()
        .enumerate()
        .rev()
        .find(|(index, part)| index % 2 == 1 && !part.trim().is_empty())
        .map(|(_, part)| part.trim())
}

fn unquoted_tail(subject: &str) -> &str {
    let mut value = subject.trim();
    if let Some((_, suffix)) = value.rsplit_once(" - ") {
        value = suffix.trim();
    }
    value
        .split_once(" yEnc")
        .map_or(value, |(prefix, _)| prefix.trim())
}

fn has_extension(name: &str) -> bool {
    name.trim_matches(['"', '\''])
        .rsplit_once('.')
        .is_some_and(|(stem, extension)| {
            !stem.is_empty()
                && (1..=8).contains(&extension.len())
                && extension.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

fn subject_filename(subject: &str) -> Option<String> {
    let tail = unquoted_tail(subject);
    let value = match last_quoted(subject) {
        Some(quoted) if has_extension(quoted) || !has_extension(tail) => quoted,
        _ => tail,
    };
    let value = value
        .trim_matches(['"', '\''])
        .replace("[1/1]", "")
        .replace("[1/", "");
    let value = value.trim();
    let base = Path::new(value)
        .file_name()
        .map_or(Cow::Borrowed(value), |name| name.to_string_lossy());
    let safe = crate::engine::util::safe_filename(&base, "");
    (!safe.is_empty()).then_some(safe)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nzb(files: &str) -> Vec<u8> {
        format!(
            r#"<?xml version="1.0"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb">{files}</nzb>"#
        )
        .into_bytes()
    }

    fn file(subject: &str, segments: &str) -> String {
        format!(
            r#"<file subject="{subject}"><groups><group>a.b</group></groups><segments>{segments}</segments></file>"#
        )
    }

    fn segment(number: u32, id: &str) -> String {
        format!(r#"<segment bytes="10" number="{number}">{id}</segment>"#)
    }

    fn name_of(subject: &str) -> Result<String, String> {
        let parsed = parse(&nzb(&file(subject, &segment(1, "a@t"))))?;
        Ok(parsed.files[0].name.clone())
    }

    #[test]
    fn parses_title_groups_and_segments() {
        let head = r#"<!DOCTYPE nzb PUBLIC "-//newzBin//DTD NZB 1.1//EN" "x.dtd"><head><meta type="password">p</meta><meta type="title"><![CDATA[My & post]]></meta></head>"#;
        let body = file(
            "&quot;a&amp;b.mkv&quot; yEnc",
            &format!("{}{}", segment(2, "two@t"), segment(1, " one&#64;t ")),
        );
        let parsed = parse(&nzb(&format!("{head}{body}"))).unwrap();
        assert_eq!(parsed.title.as_deref(), Some("My & post"));
        assert_eq!(parsed.files[0].name, "a&b.mkv");
        assert_eq!(parsed.files[0].groups, ["a.b"]);
        let ids: Vec<&str> = parsed.files[0]
            .segments
            .iter()
            .map(|s| s.message_id.as_str())
            .collect();
        assert_eq!(ids, ["one@t", "two@t"]);
    }

    #[test]
    fn a_latin_1_file_keeps_its_accented_names() {
        let mut bytes =
            br#"<?xml version="1.0" encoding="ISO-8859-1"?><nzb><file subject="caf"#.to_vec();
        bytes.push(0xe9);
        bytes.extend_from_slice(br#".bin"><groups><group>a</group></groups><segments><segment bytes="1" number="1">a@t</segment></segments></file></nzb>"#);
        assert_eq!(parse(&bytes).unwrap().files[0].name, "caf\u{e9}.bin");
    }

    #[test]
    fn rejects_broken_files() {
        let no_group = r#"<file subject="a.bin"><segments><segment bytes="1" number="1">a</segment></segments></file>"#;
        let twice = file("a.bin", &format!("{}{}", segment(1, "a"), segment(1, "b")));
        let no_bytes = file("a.bin", r#"<segment number="1">a</segment>"#);
        let zero = file("a.bin", &segment(0, "a"));
        for broken in [no_group.to_string(), twice, no_bytes, zero, String::new()] {
            assert!(parse(&nzb(&broken)).is_err(), "{broken}");
        }
        assert!(parse(b"<nzb><file></nzb>").is_err());
        assert!(name_of("...").is_err());
    }

    #[test]
    fn the_file_name_comes_out_of_the_subject() {
        for (subject, name) in [
            (
                "[1/8] - &quot;movie.part1.rar&quot; yEnc (1/99)",
                "movie.part1.rar",
            ),
            ("&quot;My Release&quot; [1/2] - movie.mkv yEnc", "movie.mkv"),
            ("post - &quot;x8f3k2&quot; yEnc (1/2)", "x8f3k2"),
            ("Some &quot;broken - movie.mkv yEnc", "movie.mkv"),
        ] {
            assert_eq!(name_of(subject).unwrap(), name, "{subject}");
        }
    }
}
