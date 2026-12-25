use std::fs;
use std::path::{Path, PathBuf};

use risuko_http::header::HeaderMap;

use super::PART_SUFFIX;
use crate::engine::CHUNK_META_SUFFIX;

const MAX_FILENAME_BYTES: usize = 255 - PART_SUFFIX.len() - CHUNK_META_SUFFIX.len() - 8;

pub fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty() && name != "." && name != "..")
        .unwrap_or_else(|| "download".to_string());
    let safe = if cfg!(windows) {
        crate::engine::util::safe_filename(&base, "download")
    } else {
        base.chars()
            .map(|c| {
                if risuko_util::is_invisible_format_char(c) || c.is_control() {
                    '_'
                } else {
                    c
                }
            })
            .collect()
    };
    risuko_util::truncate_filename(&safe, MAX_FILENAME_BYTES)
}

fn decode(text: &str) -> String {
    percent_encoding::percent_decode_str(text)
        .decode_utf8_lossy()
        .into_owned()
}

pub fn infer_filename_from_uri(uri: &str) -> String {
    let address = uri.split(['#', '?']).next().unwrap_or(uri);
    // The host of a link is not a file name
    let path = match address.split_once("://") {
        Some((_, rest)) => rest.split_once('/').map_or("", |(_, path)| path),
        None => address,
    };
    let name = path.rsplit('/').next().unwrap_or("").trim();
    if name.contains('.') {
        decode(name)
    } else {
        "download".to_string()
    }
}

pub(super) fn link_name(dir: &Path, uri: &str) -> String {
    // 2.1.0 named the file of a link without a path after its host, and may have left it unfinished
    let host = uri.split_once("://").map(|(_, rest)| rest);
    let begun = host
        .filter(|rest| rest.contains('.') && !rest.contains(['/', '?', '#']))
        .map(|host| sanitize_filename(&decode(host)))
        .filter(|name| has_bytes(&part_path(dir, name)));
    begun.unwrap_or_else(|| sanitize_filename(&infer_filename_from_uri(uri)))
}

// A name we made up, which a better one from the server may replace
pub(super) fn is_placeholder(name: &str) -> bool {
    let name = name.strip_suffix(PART_SUFFIX).unwrap_or(name);
    name == "download"
        || name
            .strip_prefix("download-")
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_hexdigit()))
}

// Splits at the semicolons that are not inside quotes
fn parameters(header: &str) -> impl Iterator<Item = &str> {
    let mut is_quoted = false;
    let mut is_escaped = false;
    header.split(move |c: char| {
        match c {
            _ if is_escaped => is_escaped = false,
            '\\' => is_escaped = is_quoted,
            '"' => is_quoted = !is_quoted,
            ';' => return !is_quoted,
            _ => {}
        }
        false
    })
}

pub fn filename_from_content_disposition(headers: &HeaderMap) -> Option<String> {
    let header = String::from_utf8_lossy(headers.get("content-disposition")?.as_bytes());
    let (mut extended, mut plain) = (None, None);
    for parameter in parameters(&header) {
        let Some((key, value)) = parameter.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "filename*" => {
                if let Some((_, encoded)) = value
                    .split_once('\'')
                    .and_then(|(_, rest)| rest.split_once('\''))
                {
                    extended = Some(decode(encoded.trim_matches('"')));
                }
            }
            "filename" => {
                let value = value.trim_matches('"').trim_matches('\'');
                if !value.is_empty() {
                    plain = Some(decode(value));
                }
            }
            _ => {}
        }
    }
    let name = extended.or(plain)?;
    Some(name.trim())
        .filter(|name| !name.is_empty())
        .map(sanitize_filename)
}

fn has_extension(name: &str) -> bool {
    let base = name.strip_suffix(PART_SUFFIX).unwrap_or(name);
    Path::new(base)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| !extension.trim().is_empty())
}

fn extension_for(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "image/svg+xml" => "svg",
        "image/avif" => "avif",
        "video/mp4" => "mp4",
        "video/x-matroska" => "mkv",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        "video/x-msvideo" => "avi",
        "audio/mpeg" => "mp3",
        "audio/aac" => "aac",
        "audio/ogg" => "ogg",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/flac" => "flac",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        "application/gzip" => "gz",
        "application/x-7z-compressed" => "7z",
        "application/vnd.rar" => "rar",
        "application/json" => "json",
        "application/xml" | "text/xml" => "xml",
        "application/x-bittorrent" => "torrent",
        "text/plain" => "txt",
        "text/html" => "html",
        "text/css" => "css",
        "text/csv" => "csv",
        "text/vtt" => "vtt",
        _ => return None,
    })
}

pub(super) fn with_extension_for(name: &str, mime: Option<&str>) -> Option<String> {
    if has_extension(name) {
        return None;
    }
    let extension = extension_for(mime?)?;
    let base = name.strip_suffix(PART_SUFFIX).unwrap_or(name);
    Some(format!("{base}.{extension}"))
}

pub(super) fn better_name(
    dir: &Path,
    current: &str,
    suggested: Option<&str>,
    mime: Option<&str>,
) -> Option<(String, PathBuf)> {
    let mut name = current.to_string();
    let mut part = part_path(dir, current);
    if let Some(suggested) = suggested.map(sanitize_filename) {
        let path = part_path(dir, &suggested);
        if !has_bytes(&part) && !has_bytes(&path) {
            (name, part) = (suggested, path);
        }
    }
    if let Some(longer) = with_extension_for(&name, mime) {
        let path = part_path(dir, &longer);
        if has_bytes(&part) {
            name = longer;
        } else if !has_bytes(&path) {
            (name, part) = (longer, path);
        }
    }
    (name != current).then_some((name, part))
}

pub(super) fn part_path(dir: &Path, name: &str) -> PathBuf {
    if name.ends_with(PART_SUFFIX) {
        dir.join(name)
    } else {
        dir.join(format!("{name}{PART_SUFFIX}"))
    }
}

pub(super) fn has_bytes(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|file| file.len() > 0)
}

pub(crate) fn initial_part_path(dir: &str, out: &str, uri: &str) -> PathBuf {
    let dir = Path::new(dir);
    let name = if out.is_empty() {
        link_name(dir, uri)
    } else {
        sanitize_filename(out)
    };
    part_path(dir, &name)
}

#[cfg(test)]
mod tests;
