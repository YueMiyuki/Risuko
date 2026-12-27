mod files;
mod sound;
mod ts;

use std::io::{self, BufWriter, Write};
use std::path::PathBuf;

use tokio_util::sync::CancellationToken;

use sound::Sound;
use ts::{Packets, Sender, Stream, Tables};

const WRITE_BUFFER_BYTES: usize = 1024 * 1024;
const SECOND: i64 = 90_000;
const LONGEST_STEP: i64 = 10 * SECOND;

#[derive(Clone, Copy)]
struct Place {
    stamp: u64,
    run: i64,
    step: i64,
}

impl Place {
    // A step back or a very long one is a break: the stamps count from somewhere else after it,
    // and the track is taken to go on at its pace
    fn go_to(&mut self, stamp: u64) {
        let step = ts::distance(self.stamp, stamp);
        if (0..LONGEST_STEP).contains(&step) {
            self.step = step;
        }
        self.run += self.step;
        self.stamp = stamp;
    }
}

struct Queue<'a> {
    sound: Sound<'a>,
    next: Option<Vec<u8>>,
    place: Place,
    picture: Place,
}

impl<'a> Queue<'a> {
    fn open(audio: &'a [PathBuf], start: u64) -> io::Result<Self> {
        let picture = Place {
            stamp: start,
            run: 0,
            step: 0,
        };
        let mut queue = Self {
            sound: Sound::open(audio, start)?,
            next: None,
            place: picture,
            picture,
        };
        queue.take()?;
        let lead = ts::distance(start, queue.place.stamp);
        if lead.abs() < LONGEST_STEP {
            queue.place.run = lead;
        }
        Ok(queue)
    }

    fn take(&mut self) -> io::Result<Option<Vec<u8>>> {
        let next = self.sound.next()?;
        if let Some(stamp) = next.as_deref().and_then(ts::stamp_of) {
            self.place.go_to(stamp);
        }
        Ok(std::mem::replace(&mut self.next, next))
    }

    fn take_due(&mut self) -> io::Result<Option<Vec<u8>>> {
        let lead = ts::distance(self.picture.stamp, self.place.stamp);
        let expected = self.place.run - self.picture.run;
        // otherwise only one of the tracks is past a break yet, and the stamps do not compare
        if (lead - expected).abs() < SECOND {
            self.place.run = self.picture.run + lead;
        }
        if self.next.is_none() || self.place.run > self.picture.run {
            return Ok(None);
        }
        self.take()
    }
}

fn picture_stamp(piece: &[u8]) -> Option<u64> {
    ts::stamp_of(piece).filter(|_| matches!(piece[3], 0xe0..=0xef))
}

pub(super) fn first_picture(video: &[PathBuf]) -> io::Result<Option<u64>> {
    for packet in Packets::of(video) {
        let packet = packet?;
        if let Some(stamp) = packet.start().and_then(picture_stamp) {
            return Ok(Some(stamp));
        }
    }
    match Sound::open(video, 0)?.next()? {
        Some(_) => Ok(None),
        None => Err(io::Error::other("the picture has an unknown format")),
    }
}

pub(super) fn tracks(
    video: &[PathBuf],
    audio: &[PathBuf],
    start: u64,
    out: impl Write,
    cancel: &CancellationToken,
) -> io::Result<()> {
    let mut out = BufWriter::with_capacity(WRITE_BUFFER_BYTES, out);
    let mut queue = Queue::open(audio, start)?;
    let (mut tables, mut sender) = (Tables::default(), Sender::default());
    let (mut kept, mut clock_pid, mut sound_pid) = (Vec::new(), 0, None);

    for packet in Packets::of(video) {
        let packet = packet?;
        let pid = packet.pid();
        if let Some(mut program) = tables.add(&packet) {
            let Some(sound) = queue.sound.stream.clone() else {
                return Err(io::Error::other("the sound has an unknown format"));
            };
            let free_pid = program.free_pid();
            program.streams.retain(|stream| !stream.is_sound());
            kept = program.streams.iter().map(Stream::pid).collect();
            clock_pid = program.clock_pid;
            sound_pid = Some(free_pid);
            program.streams.push(sound.at(free_pid));
            sender.send_table(&program, &mut out)?;
        } else if pid == 0 || sound_pid.is_none() || kept.contains(&pid) {
            if let Some(stamp) = packet.start().and_then(picture_stamp) {
                if cancel.is_cancelled() {
                    return Ok(());
                }
                queue.picture.go_to(stamp);
                if let Some(sound_pid) = sound_pid {
                    while let Some(piece) = queue.take_due()? {
                        sender.send(sound_pid, &piece, &mut out)?;
                    }
                }
            }
            out.write_all(packet.bytes())?;
        } else if pid == clock_pid {
            if let Some(clock) = packet.clock() {
                out.write_all(clock.bytes())?;
            }
        }
    }
    let Some(sound_pid) = sound_pid else {
        return Err(io::Error::other("the picture has no list of its streams"));
    };
    while let Some(piece) = queue.take()? {
        sender.send(sound_pid, &piece, &mut out)?;
    }
    out.flush()
}

#[cfg(test)]
mod tests;
