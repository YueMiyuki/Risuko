use std::io;
use std::path::PathBuf;

use memchr::memmem;

use super::files::Files;
use super::ts::{self, Packets, Stream, Tables, STAMP_MASK};

const TAG: &[u8] = b"ID3";
const TAG_HEAD: usize = 10;
const STAMP_OWNER: &[u8] = b"com.apple.streaming.transportStreamTimestamp\0";
const FRAME_HEAD: usize = 7;
const PIECE_BYTES: usize = 2800;
const MAX_PIECE_BYTES: usize = 16 * 1024 * 1024;

pub(super) struct Sound<'a> {
    source: Source<'a>,
    pub stream: Option<Stream>,
}

enum Source<'a> {
    Packets(Packets<'a>, Tables, Vec<u8>),
    Frames(Files<'a>, f64),
}

impl<'a> Sound<'a> {
    pub fn open(paths: &'a [PathBuf], start: u64) -> io::Result<Self> {
        let mut files = Files::new(paths);
        while files.ahead(FRAME_HEAD)?.is_empty() && files.open_next()? {}
        let ahead = files.ahead(FRAME_HEAD)?;
        let source = if ahead.starts_with(TAG) || Frame::parse(ahead).is_some() {
            Source::Frames(files, start as f64)
        } else {
            Source::Packets(Packets::new(files), Tables::default(), Vec::new())
        };
        Ok(Self {
            source,
            stream: None,
        })
    }

    pub fn next(&mut self) -> io::Result<Option<Vec<u8>>> {
        let piece = match &mut self.source {
            Source::Packets(packets, tables, piece) => {
                next_from_packets(packets, tables, piece, &mut self.stream)?
            }
            Source::Frames(files, clock) => next_from_frames(files, clock, &mut self.stream)?,
        };
        Ok(Some(piece).filter(|piece| !piece.is_empty()))
    }
}

fn next_from_packets(
    packets: &mut Packets,
    tables: &mut Tables,
    piece: &mut Vec<u8>,
    stream: &mut Option<Stream>,
) -> io::Result<Vec<u8>> {
    for packet in packets {
        let packet = packet?;
        if let Some(program) = tables.add(&packet) {
            let streams = &program.streams;
            let sound = streams.iter().find(|stream| stream.is_sound());
            *stream = sound
                .or_else(|| streams.iter().find(|stream| !stream.is_metadata()))
                .cloned();
        }
        let is_start = packet.start().is_some();
        let is_ours = stream.as_ref().map(Stream::pid) == Some(packet.pid());
        if !is_ours || piece.is_empty() && !is_start {
            continue;
        }
        if piece.len() > MAX_PIECE_BYTES {
            return Err(io::Error::other("the sound has an unknown format"));
        }
        let whole = is_start.then(|| std::mem::take(piece));
        piece.extend_from_slice(packet.payload());
        if let Some(whole) = whole.filter(|whole| !whole.is_empty()) {
            return Ok(whole);
        }
    }
    Ok(std::mem::take(piece))
}

fn next_from_frames(
    files: &mut Files,
    clock: &mut f64,
    stream: &mut Option<Stream>,
) -> io::Result<Vec<u8>> {
    let (mut content, mut start, mut codec) = (Vec::new(), *clock, Codec::Aac);
    while content.len() < PIECE_BYTES {
        let ahead = files.ahead(TAG_HEAD)?;
        let is_end = ahead.len() < FRAME_HEAD;
        let tag = tag_length(ahead);
        // the next file and its tag have a time of their own
        if (is_end || tag.is_some()) && !content.is_empty() {
            break;
        }
        if is_end {
            match files.open_next()? {
                true => continue,
                false => break,
            }
        }
        if let Some(length) = tag {
            if let Some(stamp) = tag_stamp(files.ahead(length)?) {
                (*clock, start) = (stamp as f64, stamp as f64);
            }
            files.skip(length);
            continue;
        }
        let Some(frame) = Frame::parse(ahead) else {
            files.skip(1);
            continue;
        };
        let ahead = files.ahead(frame.length + FRAME_HEAD)?;
        let Some(whole) = ahead.get(..frame.length).filter(|_| {
            let after = &ahead[frame.length..];
            after.len() < FRAME_HEAD || after.starts_with(TAG) || Frame::parse(after).is_some()
        }) else {
            files.skip(1);
            continue;
        };
        content.extend_from_slice(whole);
        codec = frame.codec;
        *clock += frame.duration;
        files.skip(frame.length);
    }
    if content.is_empty() {
        return Ok(content);
    }
    *stream = Some(codec.stream());
    let stamp = start.round() as u64 & STAMP_MASK;
    Ok(ts::piece(codec.piece_id(), stamp, &content))
}

fn tag_length(ahead: &[u8]) -> Option<usize> {
    let head: &[u8; TAG_HEAD] = ahead.first_chunk().filter(|head| head.starts_with(TAG))?;
    let digits = head[6..].iter().map(|byte| usize::from(byte & 0x7f));
    let foot = if head[5] & 0x10 == 0 { 0 } else { TAG_HEAD };
    Some(TAG_HEAD + digits.fold(0, |length, digit| length << 7 | digit) + foot)
}

fn tag_stamp(ahead: &[u8]) -> Option<u64> {
    let tag = &ahead[..tag_length(ahead)?.min(ahead.len())];
    let stamp = &tag[memmem::find(tag, STAMP_OWNER)? + STAMP_OWNER.len()..];
    Some(u64::from_be_bytes(*stamp.first_chunk()?) & STAMP_MASK)
}

#[derive(Clone, Copy)]
enum Codec {
    Aac,
    Mp3,
    Ac3,
    Eac3,
}

impl Codec {
    fn stream(self) -> Stream {
        match self {
            Self::Aac => Stream::new(0x0f, &[]),
            Self::Mp3 => Stream::new(0x03, &[]),
            Self::Ac3 => Stream::new(0x81, b"\x05\x04AC-3"),
            Self::Eac3 => Stream::new(0x87, b"\x05\x04EAC3"),
        }
    }

    fn piece_id(self) -> u8 {
        match self {
            Self::Aac | Self::Mp3 => 0xc0,
            Self::Ac3 | Self::Eac3 => 0xbd,
        }
    }
}

struct Frame {
    codec: Codec,
    length: usize,
    // in steps of 1/90000 s
    duration: f64,
}

impl Frame {
    fn new(codec: Codec, length: u32, samples: u32, rate: u32) -> Option<Self> {
        let length = length as usize;
        (length > FRAME_HEAD).then(|| Self {
            codec,
            length,
            duration: f64::from(samples) * 90_000.0 / f64::from(rate),
        })
    }

    fn parse(ahead: &[u8]) -> Option<Self> {
        let head: &[u8; FRAME_HEAD] = ahead.first_chunk()?;
        match head {
            [0xff, kind, ..] if kind & 0xf6 == 0xf0 => Self::aac(head),
            [0xff, kind, ..] if kind & 0xe6 == 0xe2 => Self::mp3(head),
            [0x0b, 0x77, ..] if head[5] >> 3 <= 10 => Self::ac3(head),
            [0x0b, 0x77, ..] if head[5] >> 3 <= 16 => Self::eac3(head),
            _ => None,
        }
    }

    fn aac(head: &[u8; FRAME_HEAD]) -> Option<Self> {
        const RATES: [u32; 13] = [
            96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025,
            8_000, 7_350,
        ];
        let rate = *RATES.get(usize::from(head[2] >> 2 & 0x0f))?;
        let [high, middle, low] = [head[3] & 3, head[4], head[5] >> 5].map(u32::from);
        let samples = 1024 * (u32::from(head[6] & 3) + 1);
        Self::new(Codec::Aac, high << 11 | middle << 3 | low, samples, rate)
    }

    fn mp3(head: &[u8; FRAME_HEAD]) -> Option<Self> {
        const FULL: [u32; 14] = [
            32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ];
        const LOW: [u32; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
        let (kbps, samples, divisor) = match head[1] >> 3 & 3 {
            3 => (FULL, 1152, 1),
            2 => (LOW, 576, 2),
            0 => (LOW, 576, 4),
            _ => return None,
        };
        let kbps = kbps.get(usize::from(head[2] >> 4).checked_sub(1)?)?;
        let rate = [44_100, 48_000, 32_000].get(usize::from(head[2] >> 2 & 3))? / divisor;
        let padding = u32::from(head[2] >> 1 & 1);
        let length = samples / 8 * kbps * 1000 / rate + padding;
        Self::new(Codec::Mp3, length, samples, rate)
    }

    fn ac3(head: &[u8; FRAME_HEAD]) -> Option<Self> {
        const KBPS: [u32; 19] = [
            32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
        ];
        let rate = *[48_000, 44_100, 32_000].get(usize::from(head[4] >> 6))?;
        let kbps = KBPS.get(usize::from(head[4] >> 1 & 0x1f))?;
        let odd = if rate == 44_100 { head[4] & 1 } else { 0 };
        let words = kbps * 96_000 / rate + u32::from(odd);
        Self::new(Codec::Ac3, 2 * words, 1536, rate)
    }

    fn eac3(head: &[u8; FRAME_HEAD]) -> Option<Self> {
        let words = u32::from(head[2] & 7) << 8 | u32::from(head[3]);
        let (rate, blocks) = match usize::from(head[4] >> 4) {
            code @ 0..12 => ([48_000, 44_100, 32_000][code >> 2], [1, 2, 3, 6][code & 3]),
            code => (*[24_000, 22_050, 16_000].get(code & 3)?, 6),
        };
        // the other parts of a frame add channels to the first one, but no time
        let is_first = head[2] >> 6 != 1 && head[2] >> 3 & 7 == 0;
        let samples = if is_first { blocks * 256 } else { 0 };
        Self::new(Codec::Eac3, 2 * (words + 1), samples, rate)
    }
}
