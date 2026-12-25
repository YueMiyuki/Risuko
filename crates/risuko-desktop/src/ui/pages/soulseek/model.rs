use risuko_core::i18n::ltr_value;
use risuko_core::utils::format::bytes_to_size;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Mp3,
    Flac,
    Ogg,
    Aac,
    Wav,
    Other,
}

impl Format {
    pub const ALL: [Format; 6] = [
        Format::Mp3,
        Format::Flac,
        Format::Ogg,
        Format::Aac,
        Format::Wav,
        Format::Other,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Format::Mp3 => "MP3",
            Format::Flac => "FLAC",
            Format::Ogg => "OGG",
            Format::Aac => "AAC",
            Format::Wav => "WAV",
            Format::Other => "Other",
        }
    }

    fn of(name: &str) -> Self {
        let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
        match extension {
            "mp3" | "mp2" => Format::Mp3,
            "flac" => Format::Flac,
            "ogg" | "opus" | "oga" => Format::Ogg,
            "m4a" | "aac" | "mp4" | "m4b" => Format::Aac,
            "wav" | "aif" | "aiff" | "ape" | "wv" | "alac" => Format::Wav,
            _ => Format::Other,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Audio {
    pub bitrate: Option<u32>,
    pub duration: Option<u32>,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u32>,
}

#[derive(Debug)]
pub struct File {
    pub path: String,
    pub size: u64,
    pub audio: Audio,
    pub format: Format,
    // Lowercased once, sorting and filtering read it for every file
    pub key: String,
}

impl File {
    pub fn new(path: String, size: u64, audio: Audio) -> Self {
        let key = base_name(&path).to_lowercase();
        let format = Format::of(&key);
        Self {
            path,
            size,
            audio,
            format,
            key,
        }
    }

    pub fn name(&self) -> &str {
        base_name(&self.path)
    }

    pub fn facts(&self, locale: &str) -> String {
        let quality = self.quality();
        let length = self.audio.duration.map(clock);
        let size = bytes_to_size(self.size);
        let parts = quality.into_iter().chain(length).chain([size]);
        let parts: Vec<String> = parts.map(|part| ltr_value(locale, &part)).collect();
        parts.join(" · ")
    }

    fn quality(&self) -> Option<String> {
        let lossless = matches!(self.format, Format::Flac | Format::Wav);
        let audio = self.audio;
        Some(match (audio.bitrate, audio.sample_rate, audio.bit_depth) {
            (_, Some(rate), Some(depth)) if lossless => format!("{depth}-bit {}", khz(rate)),
            (Some(bitrate), Some(rate), _) => format!("{bitrate} kbps {}", khz(rate)),
            (Some(bitrate), None, _) => format!("{bitrate} kbps"),
            (None, Some(rate), _) => khz(rate),
            (None, None, _) => return None,
        })
    }
}

fn khz(rate: u32) -> String {
    let value = f64::from(rate) / 1000.0;
    if (value - value.round()).abs() < 0.05 {
        format!("{value:.0} kHz")
    } else {
        format!("{value:.1} kHz")
    }
}

fn clock(seconds: u32) -> String {
    let (minutes, seconds) = (seconds / 60, seconds % 60);
    if minutes >= 60 {
        format!("{}:{:02}:{seconds:02}", minutes / 60, minutes % 60)
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

pub fn base_name(path: &str) -> &str {
    path.rsplit('\\').next().unwrap_or(path)
}

pub fn parent_folder(path: &str) -> &str {
    path.rsplit_once('\\').map_or("", |(folder, _)| folder)
}

pub fn short_folder(path: &str) -> String {
    let parts: Vec<&str> = path.split('\\').collect();
    if parts.len() <= 3 {
        return path.replace('\\', " / ");
    }
    format!("… / {}", parts[parts.len() - 3..].join(" / "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_line_reads_naturally() {
        let audio = |bitrate, duration, sample_rate, bit_depth| Audio {
            bitrate,
            duration,
            sample_rate,
            bit_depth,
        };
        let flac = File::new(
            "a\\B.FLAC".into(),
            1,
            audio(None, Some(3725), Some(44_100), Some(16)),
        );
        assert_eq!((flac.name(), flac.format), ("B.FLAC", Format::Flac));
        assert_eq!(flac.facts("en-US"), "16-bit 44.1 kHz · 1:02:05 · 1 B");
        let mp3 = File::new("b.mp3".into(), 1, audio(Some(320), Some(225), None, None));
        assert_eq!(mp3.facts("en-US"), "320 kbps · 3:45 · 1 B");
        assert_eq!(short_folder("a\\b\\c\\d\\e"), "… / c / d / e");
    }
}
