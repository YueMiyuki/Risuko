use url::Url;

pub(super) enum Playlist {
    Master(Vec<Variant>),
    Media(MediaPlaylist),
}

pub(super) struct MediaPlaylist {
    pub segments: Vec<Segment>,
    pub media_sequence: u64,
    pub is_complete: bool,
}

pub(super) struct Variant {
    pub bandwidth: u64,
    pub url: String,
    pub audio_url: Option<String>,
}

#[derive(Clone)]
pub(super) struct Segment {
    pub url: String,
    pub byte_range: Option<ByteRange>,
    pub key: Option<Key>,
}

#[derive(Clone, Copy)]
pub(super) struct ByteRange {
    pub length: u64,
    pub offset: u64,
}

#[derive(Clone)]
pub(super) struct Key {
    pub url: String,
    pub iv: Option<[u8; 16]>,
}

pub fn is_m3u8_uri(uri: &str) -> bool {
    let uri = uri.trim();
    let path = match Url::parse(uri) {
        Ok(url) => url.path().to_lowercase(),
        Err(_) => uri.split(['?', '#']).next().unwrap_or(uri).to_lowercase(),
    };
    path.ends_with(".m3u8") || path.ends_with(".m3u")
}

fn resolve(base: &str, uri: &str) -> String {
    Url::parse(base)
        .and_then(|base| base.join(uri))
        .map_or_else(|_| uri.to_string(), |url| url.to_string())
}

pub(super) fn parse(bytes: &[u8], base: &str) -> Result<Playlist, String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|e| format!("Failed to parse M3U8 playlist: invalid UTF-8: {e}"))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if !lines.contains(&"#EXTM3U") {
        return Err("Failed to parse M3U8 playlist: missing #EXTM3U header".to_string());
    }
    let is_master = lines.iter().any(|line| {
        line.starts_with("#EXT-X-STREAM-INF:") || line.starts_with("#EXT-X-I-FRAME-STREAM-INF:")
    });
    if is_master {
        return Ok(Playlist::Master(variants(&lines, base)));
    }
    media(&lines, base).map(Playlist::Media)
}

fn variants(lines: &[&str], base: &str) -> Vec<Variant> {
    let audio: Vec<Attributes> = lines
        .iter()
        .filter_map(|line| line.strip_prefix("#EXT-X-MEDIA:"))
        .map(Attributes::parse)
        .filter(|media| media.has("TYPE", "AUDIO"))
        .collect();

    let mut variants = Vec::new();
    let mut announced = None;
    for line in lines {
        if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            announced = Some(Attributes::parse(rest));
        } else if line.starts_with('#') {
            continue;
        } else if let Some(attributes) = announced.take() {
            let url = resolve(base, line);
            let audio_url = attributes
                .get("AUDIO")
                .and_then(|group| separate_audio(&audio, group))
                .map(|uri| resolve(base, uri))
                .filter(|audio| *audio != url);
            variants.push(Variant {
                bandwidth: attributes
                    .get("BANDWIDTH")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(0),
                url,
                audio_url,
            });
        }
    }
    variants
}

// A track without a link is part of the variant itself, which then has sound already
fn separate_audio<'a>(audio: &[Attributes<'a>], group: &str) -> Option<&'a str> {
    let tracks = audio
        .iter()
        .filter(|track| track.get("GROUP-ID") == Some(group));
    let default = tracks.clone().find(|track| track.has("DEFAULT", "YES"));
    let chosen = default.or_else(|| tracks.clone().next())?;
    chosen.get("URI").filter(|uri| !uri.is_empty())
}

fn media(lines: &[&str], base: &str) -> Result<MediaPlaylist, String> {
    let mut playlist = MediaPlaylist {
        segments: Vec::new(),
        media_sequence: 0,
        is_complete: false,
    };
    let mut key = None;
    let mut range: Option<(u64, Option<u64>)> = None;
    // a range without an offset goes on where the last one of the same file ended
    let (mut range_url, mut range_end) = (String::new(), 0u64);
    for line in lines {
        if line.starts_with("#EXT-X-MAP:") {
            return Err("fMP4/CMAF HLS playlists (EXT-X-MAP) are not supported".to_string());
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            playlist.media_sequence = rest.trim().parse().unwrap_or(playlist.media_sequence);
        } else if *line == "#EXT-X-ENDLIST" {
            playlist.is_complete = true;
        } else if let Some(rest) = line.strip_prefix("#EXT-X-KEY:") {
            key = parse_key(rest, base)?;
        } else if let Some(rest) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            range = parse_byte_range(rest.trim());
        } else if !line.starts_with('#') {
            let url = resolve(base, line);
            if range_url != url {
                range_url.clone_from(&url);
                range_end = 0;
            }
            let byte_range = range.take().map(|(length, offset)| {
                let offset = offset.unwrap_or(range_end);
                range_end = offset.saturating_add(length);
                ByteRange { length, offset }
            });
            playlist.segments.push(Segment {
                url,
                byte_range,
                key: key.clone(),
            });
        }
    }
    Ok(playlist)
}

struct Attributes<'a>(Vec<(&'a str, &'a str)>);

impl<'a> Attributes<'a> {
    fn parse(list: &'a str) -> Self {
        let mut is_quoted = false;
        let pairs = list.split(|c| {
            is_quoted ^= c == '"';
            c == ',' && !is_quoted
        });
        Self(
            pairs
                .filter_map(|pair| pair.split_once('='))
                .map(|(key, value)| {
                    let value = value.trim();
                    let unquoted = value.strip_prefix('"').and_then(|v| v.strip_suffix('"'));
                    (key.trim(), unquoted.unwrap_or(value))
                })
                .collect(),
        )
    }

    fn has(&self, name: &str, value: &str) -> bool {
        self.get(name)
            .is_some_and(|given| given.eq_ignore_ascii_case(value))
    }

    fn get(&self, name: &str) -> Option<&'a str> {
        self.0
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| *value)
    }
}

fn parse_byte_range(raw: &str) -> Option<(u64, Option<u64>)> {
    match raw.split_once('@') {
        Some((length, offset)) => Some((
            length.trim().parse().ok()?,
            Some(offset.trim().parse().ok()?),
        )),
        None => Some((raw.trim().parse().ok()?, None)),
    }
}

fn parse_key(list: &str, base: &str) -> Result<Option<Key>, String> {
    let attributes = Attributes::parse(list);
    let method = attributes.get("METHOD").unwrap_or("NONE");
    let format = attributes.get("KEYFORMAT").unwrap_or("identity");
    let unsupported = |what: String| Err(format!("Unsupported HLS encryption{what}"));
    if method.eq_ignore_ascii_case("NONE") {
        return Ok(None);
    }
    if method.eq_ignore_ascii_case("SAMPLE-AES") {
        return unsupported(format!(" SAMPLE-AES with KEYFORMAT {format}"));
    }
    if !method.eq_ignore_ascii_case("AES-128") {
        return unsupported(format!(" {method}"));
    }
    if !format.eq_ignore_ascii_case("identity") {
        return unsupported(format!(" AES-128 with KEYFORMAT {format}"));
    }
    let Some(uri) = attributes.get("URI").filter(|uri| !uri.is_empty()) else {
        return unsupported(": AES-128 key has no URI".to_string());
    };
    let iv = match attributes.get("IV") {
        Some(text) => match parse_iv(text) {
            Some(iv) => Some(iv),
            None => return unsupported(": AES-128 key has an invalid IV".to_string()),
        },
        None => None,
    };
    Ok(Some(Key {
        url: resolve(base, uri),
        iv,
    }))
}

fn parse_iv(text: &str) -> Option<[u8; 16]> {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    // from_str_radix alone would accept a sign
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u128::from_str_radix(digits, 16).ok().map(u128::to_be_bytes)
}

#[cfg(test)]
mod tests;
