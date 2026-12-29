use std::collections::HashMap;
use std::io::{self, Write};
use std::path::PathBuf;

use super::files::Files;

const LENGTH: usize = 188;
const SYNC: u8 = 0x47;
const FIRST_FREE_PID: u16 = 0x1e00;
pub(super) const STAMP_MASK: u64 = (1 << 33) - 1;

fn pid_in(high: u8, low: u8) -> u16 {
    u16::from_be_bytes([high & 0x1f, low])
}

fn length_in(bytes: &[u8]) -> Option<usize> {
    let [high, low] = bytes.first_chunk()?;
    Some(usize::from(high & 0x0f) << 8 | usize::from(*low))
}

// The polynomial of crc32 with the bits the other way round
fn checksum(table: &[u8]) -> u32 {
    let turned: Vec<u8> = table.iter().map(|byte| byte.reverse_bits()).collect();
    (!crc32fast::hash(&turned)).reverse_bits()
}

pub(super) struct Packet([u8; LENGTH]);

impl Packet {
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn pid(&self) -> u16 {
        pid_in(self.0[1], self.0[2])
    }

    fn is_start(&self) -> bool {
        self.0[1] & 0x40 != 0
    }

    pub fn payload(&self) -> &[u8] {
        let start = match self.0[3] >> 4 & 3 {
            1 => 4,
            3 => 5 + usize::from(self.0[4]),
            _ => LENGTH,
        };
        self.0.get(start..).unwrap_or_default()
    }

    // The payload, when a new piece begins with it
    pub fn start(&self) -> Option<&[u8]> {
        self.is_start().then(|| self.payload())
    }

    // The same packet without its payload, when it carries the clock of the program
    pub fn clock(&self) -> Option<Self> {
        let has_clock = self.0[3] & 0x20 != 0 && self.0[4] > 0 && self.0[5] & 0x10 != 0;
        let mut bytes = self.0;
        bytes[1] &= 0x1f;
        bytes[3] = 0x20;
        bytes[4] = (LENGTH - 5) as u8;
        bytes.get_mut(5 + usize::from(self.0[4])..)?.fill(0xff);
        has_clock.then_some(Self(bytes))
    }
}

pub(super) struct Packets<'a> {
    files: Files<'a>,
    is_in_step: bool,
}

impl<'a> Packets<'a> {
    pub fn new(files: Files<'a>) -> Self {
        Self {
            files,
            is_in_step: false,
        }
    }

    pub fn of(paths: &'a [PathBuf]) -> Self {
        Self::new(Files::new(paths))
    }

    // Some servers put other bytes before the first packet, so two in a row have to fit there
    fn read(&mut self) -> io::Result<Option<Packet>> {
        loop {
            let ahead = self.files.ahead(LENGTH + 1)?;
            let Some((packet, after)) = ahead.split_first_chunk::<LENGTH>() else {
                self.is_in_step = false;
                match self.files.open_next()? {
                    true => continue,
                    false => return Ok(None),
                }
            };
            let is_followed = after.first().is_none_or(|byte| *byte == SYNC);
            if packet[0] == SYNC && (self.is_in_step || is_followed) {
                let packet = Packet(*packet);
                self.is_in_step = true;
                self.files.skip(LENGTH);
                return Ok(Some(packet));
            }
            let next = ahead[1..].iter().position(|byte| *byte == SYNC);
            let skipped = next.map_or(ahead.len(), |at| at + 1);
            self.is_in_step = false;
            self.files.skip(skipped);
        }
    }
}

impl Iterator for Packets<'_> {
    type Item = io::Result<Packet>;

    fn next(&mut self) -> Option<Self::Item> {
        self.read().transpose()
    }
}

#[derive(Default)]
struct Table(Vec<u8>);

impl Table {
    // Some once its last packet is in. Its checksum is left off unread, as some servers get it wrong
    fn add(&mut self, packet: &Packet) -> Option<Vec<u8>> {
        if let Some(start) = packet.start() {
            let (pointer, rest) = start.split_first()?;
            self.0 = rest.get(usize::from(*pointer)..)?.to_vec();
        } else if !self.0.is_empty() {
            self.0.extend_from_slice(packet.payload());
        }
        let length = 3 + length_in(self.0.get(1..)?)?;
        if self.0.len() < length {
            return None;
        }
        let mut table = std::mem::take(&mut self.0);
        table.truncate(length.checked_sub(4)?);
        Some(table)
    }
}

#[derive(Default)]
pub(super) struct Tables {
    programs: Table,
    program: Table,
    program_pid: Option<u16>,
}

impl Tables {
    pub fn add(&mut self, packet: &Packet) -> Option<Program> {
        let pid = packet.pid();
        if pid == 0 {
            let table = self.programs.add(packet)?;
            let (programs, _) = table.get(8..)?.as_chunks::<4>();
            // number 0 is no program
            self.program_pid = programs
                .iter()
                .find(|program| program[..2] != [0, 0])
                .map(|program| pid_in(program[2], program[3]));
            return None;
        }
        if Some(pid) != self.program_pid {
            return None;
        }
        Program::parse(pid, &self.program.add(packet)?)
    }
}

pub(super) struct Program {
    pub pid: u16,
    pub clock_pid: u16,
    head: Vec<u8>,
    pub streams: Vec<Stream>,
}

impl Program {
    fn parse(pid: u16, table: &[u8]) -> Option<Self> {
        let (head, mut rest) = table.split_at_checked(12 + length_in(table.get(10..)?)?)?;
        let mut streams = Vec::new();
        while !rest.is_empty() {
            let (stream, after) = rest.split_at_checked(5 + length_in(rest.get(3..)?)?)?;
            streams.push(Stream(stream.to_vec()));
            rest = after;
        }
        (head[0] == 2).then(|| Self {
            pid,
            clock_pid: pid_in(head[8], head[9]),
            head: head.to_vec(),
            streams,
        })
    }

    pub fn free_pid(&self) -> u16 {
        let is_taken = |pid: &u16| {
            [self.pid, self.clock_pid].contains(pid)
                || self.streams.iter().any(|stream| stream.pid() == *pid)
        };
        (FIRST_FREE_PID..)
            .find(|pid| !is_taken(pid))
            .unwrap_or(FIRST_FREE_PID)
    }

    fn table(&self) -> Vec<u8> {
        let streams = self.streams.iter().map(|stream| stream.0.as_slice());
        let mut table = self.head.clone();
        table.extend(streams.flatten());
        let length = table.len() + 4 - 3;
        table[1] = table[1] & 0xf0 | (length >> 8) as u8;
        table[2] = length as u8;
        table.extend(checksum(&table).to_be_bytes());
        table
    }
}

#[derive(Clone, PartialEq, Debug)]
pub(super) struct Stream(Vec<u8>);

impl Stream {
    pub fn new(kind: u8, descriptors: &[u8]) -> Self {
        let head = [kind, 0xe0, 0, 0xf0, descriptors.len() as u8];
        Self([&head, descriptors].concat())
    }

    pub fn pid(&self) -> u16 {
        pid_in(self.0[1], self.0[2])
    }

    pub fn at(mut self, pid: u16) -> Self {
        let [high, low] = pid.to_be_bytes();
        self.0[1] = 0xe0 | high;
        self.0[2] = low;
        self
    }

    pub fn is_sound(&self) -> bool {
        matches!(
            self.0[0],
            0x03 | 0x04 | 0x0f | 0x11 | 0x1c | 0x81..=0x85 | 0x87 | 0x8a
        )
    }

    pub fn is_metadata(&self) -> bool {
        self.0[0] == 0x15
    }
}

#[derive(Default)]
pub(super) struct Sender(HashMap<u16, u8>);

impl Sender {
    pub fn send(&mut self, pid: u16, piece: &[u8], out: &mut impl Write) -> io::Result<()> {
        let count = self.0.entry(pid).or_default();
        let [high, low] = pid.to_be_bytes();
        let mut start_bit = 0x40;
        for payload in piece.chunks(LENGTH - 4) {
            let mut packet = [0xff; LENGTH];
            packet[..4].copy_from_slice(&[SYNC, start_bit | high, low, 0x10 | *count & 0x0f]);
            let free = LENGTH - 4 - payload.len();
            if free > 0 {
                packet[3] |= 0x20;
                packet[4] = (free - 1) as u8;
            }
            if free > 1 {
                packet[5] = 0;
            }
            packet[4 + free..].copy_from_slice(payload);
            out.write_all(&packet)?;
            *count = count.wrapping_add(1);
            start_bit = 0;
        }
        Ok(())
    }

    pub fn send_table(&mut self, program: &Program, out: &mut impl Write) -> io::Result<()> {
        let mut section = vec![0];
        section.extend(program.table());
        section.resize(section.len().next_multiple_of(LENGTH - 4), 0xff);
        self.send(program.pid, &section, out)
    }
}

// When a piece is due at the decoder, in steps of 1/90000 s
pub(super) fn stamp_of(piece: &[u8]) -> Option<u64> {
    if !piece.starts_with(&[0, 0, 1]) {
        return None;
    }
    let at = match piece.get(7)? >> 6 {
        2 => 9,
        3 => 14,
        _ => return None,
    };
    let [a, b, c, d, e] = piece.get(at..)?.first_chunk()?.map(u64::from);
    Some((a >> 1 & 7) << 30 | b << 22 | (c >> 1) << 15 | d << 7 | e >> 1)
}

pub(super) fn piece(id: u8, stamp: u64, content: &[u8]) -> Vec<u8> {
    let length = u16::try_from(content.len() + 8).unwrap_or(0).to_be_bytes();
    let head = [0, 0, 1, id, length[0], length[1], 0x84, 0x80, 5];
    let bits = |shift: u32| (stamp >> shift) as u8;
    let stamp = [
        0x21 | bits(29) & 0x0e,
        bits(22),
        1 | bits(14) & 0xfe,
        bits(7),
        1 | bits(0) << 1,
    ];
    [&head[..], &stamp, content].concat()
}

// From one stamp to another. They start again at 0 after 26 hours
pub(super) fn distance(from: u64, to: u64) -> i64 {
    let ahead = (to.wrapping_sub(from) & STAMP_MASK) as i64;
    if ahead < 1 << 32 {
        ahead
    } else {
        ahead - (1 << 33)
    }
}
