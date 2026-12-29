use std::fs::File;
use std::path::Path;

use super::*;

const PICTURE: u16 = 0x100;
const SOUND: u16 = 0x101;
const JOINED: u16 = 0x1e00;
// Both as ffmpeg writes them, for one program with a picture and sound
const PROGRAMS: &[u8] = b"\0\0\xb0\x0d\0\x01\xc1\0\0\0\x01\xf0\0\x2a\xb1\x04\xb2";
const PROGRAM: &[u8] =
    b"\0\x02\xb0\x17\0\x01\xc1\0\0\xe1\0\xf0\0\x1b\xe1\0\xf0\0\x0f\xe1\x01\xf0\0\x2f\x44\xb9\x9b";

type Piece = (u16, u64);

fn whole((pid, stamp): Piece) -> Vec<u8> {
    let id = if pid == PICTURE { 0xe0 } else { 0xc0 };
    ts::piece(id, stamp, &[stamp as u8; 400])
}

fn track(dir: &Path, name: &str, files: &[&[Piece]]) -> Vec<PathBuf> {
    let to_file = |(number, pieces): (usize, &&[Piece])| {
        let (mut sender, mut file) = (Sender::default(), Vec::new());
        sender.send(0, PROGRAMS, &mut file).unwrap();
        sender.send(0x1000, PROGRAM, &mut file).unwrap();
        for piece in *pieces {
            sender.send(piece.0, &whole(*piece), &mut file).unwrap();
        }
        let path = dir.join(format!("{name}{number}"));
        std::fs::write(&path, file).unwrap();
        path
    };
    files.iter().enumerate().map(to_file).collect()
}

fn joined(video: &[&[Piece]], audio: &[&[Piece]]) -> Vec<Piece> {
    let dir = tempfile::tempdir().unwrap();
    let (video, audio) = (track(dir.path(), "v", video), track(dir.path(), "a", audio));
    let output = dir.path().join("output");
    let (file, start) = (File::create(&output), first_picture(&video).unwrap());
    let cancel = CancellationToken::new();
    tracks(&video, &audio, start.unwrap(), file.unwrap(), &cancel).unwrap();

    let (mut tables, mut pieces, mut count) = (Tables::default(), Vec::new(), 0);
    for packet in Packets::of(&[output]).map(Result::unwrap) {
        if let Some(program) = tables.add(&packet) {
            let pids: Vec<_> = program.streams.iter().map(Stream::pid).collect();
            assert_eq!(pids, [PICTURE, JOINED]);
            assert!(program.streams[1].is_sound());
        } else if [0, 0x1000].contains(&packet.pid()) {
            continue;
        } else if let Some(start) = packet.start() {
            pieces.push((packet.pid(), start.to_vec()));
        } else {
            let (_, piece) = pieces
                .iter_mut()
                .rfind(|(pid, _)| *pid == packet.pid())
                .unwrap();
            piece.extend_from_slice(packet.payload());
        }
        if packet.pid() == JOINED {
            assert_eq!(packet.bytes()[3] & 0x0f, count % 16);
            count += 1;
        }
    }
    let stamped = pieces.into_iter().map(|(pid, piece)| {
        let stamp = ts::stamp_of(&piece).unwrap();
        assert_eq!(piece, whole((pid, stamp)));
        (pid, stamp)
    });
    stamped.collect()
}

#[test]
fn sound_goes_in_before_the_picture_of_its_time() {
    let video: [&[Piece]; 2] = [
        &[
            (PICTURE, 9000),
            (SOUND, 9100),
            (PICTURE, 12_600),
            (PICTURE, 16_200),
        ],
        &[(PICTURE, 19_800), (PICTURE, 23_400)],
    ];
    let audio: [&[Piece]; 2] = [
        &[(SOUND, 8000), (SOUND, 11_000), (SOUND, 13_000)],
        &[(SOUND, 19_000), (SOUND, 30_000)],
    ];
    let expected = [
        (JOINED, 8000),
        (PICTURE, 9000),
        (JOINED, 11_000),
        (PICTURE, 12_600),
        (JOINED, 13_000),
        (PICTURE, 16_200),
        (JOINED, 19_000),
        (PICTURE, 19_800),
        (PICTURE, 23_400),
        (JOINED, 30_000),
    ];
    assert_eq!(joined(&video, &audio), expected);
}

#[test]
fn tracks_stay_together_where_their_stamps_start_over() {
    let [a, b] = [ts::STAMP_MASK - 5399, 90_000_000];
    let video: [&[Piece]; 2] = [
        &[(PICTURE, a), (PICTURE, a + 3600), (PICTURE, 1800)],
        &[(PICTURE, b), (PICTURE, b + 3600)],
    ];
    let audio: [&[Piece]; 2] = [
        &[
            (SOUND, a),
            (SOUND, a + 2000),
            (SOUND, a + 4000),
            (SOUND, 600),
        ],
        &[(SOUND, b), (SOUND, b + 2000), (SOUND, b + 4000)],
    ];
    let expected = [
        (JOINED, a),
        (PICTURE, a),
        (JOINED, a + 2000),
        (PICTURE, a + 3600),
        (JOINED, a + 4000),
        (JOINED, 600),
        (PICTURE, 1800),
        (JOINED, b),
        (PICTURE, b),
        (JOINED, b + 2000),
        (PICTURE, b + 3600),
        (JOINED, b + 4000),
    ];
    assert_eq!(joined(&video, &audio), expected);
}

#[test]
fn plain_sound_gets_its_stamps_from_the_tag_and_the_frames() {
    const START: u64 = 900_000;
    let tag = [
        b"ID3\x04\0\0\0\0\0\x3f",
        b"PRIV\0\0\0\x35\0\0",
        &b"com.apple.streaming.transportStreamTimestamp\0"[..],
        &START.to_be_bytes(),
    ];
    let [aac, mp3, ac3, eac3] = [
        Stream::new(0x0f, &[]),
        Stream::new(0x03, &[]),
        Stream::new(0x81, b"\x05\x04AC-3"),
        Stream::new(0x87, b"\x05\x04EAC3"),
    ];
    for (stream, length, seconds, head) in [
        (aac, 287, 1024.0 / 48_000.0, b"\xff\xf1\x4c\x40\x23\xff\xfc"),
        (mp3, 209, 576.0 / 22_050.0, b"\xff\xf3\x82\xc4\xff\x55\x1c"),
        (ac3, 836, 1536.0 / 44_100.0, b"\x0b\x77\x12\x92\x55\x40\x2f"),
        (
            eac3,
            768,
            1536.0 / 48_000.0,
            b"\x0b\x77\x01\x7f\x32\x87\xc0",
        ),
    ] {
        let mut frame = head.to_vec();
        frame.resize(length, 0);
        let frames = frame.repeat(20);
        let dir = tempfile::tempdir().unwrap();
        let paths = [dir.path().join("a"), dir.path().join("b")];
        std::fs::write(&paths[0], [&tag.concat(), &frames[..]].concat()).unwrap();
        std::fs::write(&paths[1], &frames).unwrap();

        let (mut sound, mut content) = (Sound::open(&paths, 0).unwrap(), Vec::new());
        while let Some(piece) = sound.next().unwrap() {
            let time = (content.len() / length) as f64 * seconds;
            let stamp = START + (time * 90_000.0).round() as u64;
            assert_eq!(ts::stamp_of(&piece), Some(stamp), "{stream:?}");
            content.extend_from_slice(&piece[14..]);
        }
        assert_eq!(content, frames.repeat(2), "{stream:?}");
        assert_eq!(sound.stream, Some(stream));
    }
}
