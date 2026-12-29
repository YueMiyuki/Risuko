use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use md5::{Digest, Md5};
use memchr::memmem;

use super::{ensure_regular_file, limit, Par2Error, Watch};

const MAGIC: &[u8; 8] = b"PAR2\0PKT";
const TYPE_MAIN: &[u8; 16] = b"PAR 2.0\0Main\0\0\0\0";
const TYPE_FILE_DESC: &[u8; 16] = b"PAR 2.0\0FileDesc";
const TYPE_IFSC: &[u8; 16] = b"PAR 2.0\0IFSC\0\0\0\0";
const TYPE_RECOVERY: &[u8; 16] = b"PAR 2.0\0RecvSlic";
const HEADER_BYTES: u64 = 64;
pub(super) const MAX_SLICE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PACKET_BYTES: u64 = HEADER_BYTES + 4 + MAX_SLICE_BYTES;
const MAX_METADATA_PACKET_BYTES: u64 = 8 * 1024 * 1024;
const MAX_PACKETS: u64 = 100_000;
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_INPUT_BYTES: u64 = 16 * 1024 * 1024 * 1024;
pub(super) const MAX_SOURCE_FILES: usize = 65_535;
const MAX_RECOVERY_BLOCKS: usize = 4_096;
const HEADER_BUFFER_BYTES: usize = 4 * 1024;
const BUFFER_BYTES: usize = 64 * 1024;

pub(super) type Id = [u8; 16];

pub(super) struct Description {
    pub(super) md5: Id,
    pub(super) size: u64,
    pub(super) name: String,
}

#[derive(Clone, Copy)]
pub(super) struct RecoverySlice {
    pub(super) parity_file: usize,
    pub(super) offset: u64,
    pub(super) len: u64,
}

#[derive(Default)]
pub(super) struct RawSet {
    pub(super) slice_size: Option<u64>,
    pub(super) order: Vec<Id>,
    pub(super) descriptions: HashMap<Id, Description>,
    pub(super) slices: HashMap<Id, Vec<Id>>,
    pub(super) recovery: BTreeMap<u32, RecoverySlice>,
}

impl RawSet {
    pub(super) fn names(&self) -> impl Iterator<Item = &str> {
        (self.order.iter())
            .filter_map(|id| self.descriptions.get(id))
            .map(|description| description.name.as_str())
    }

    pub(super) fn is_within(&self, claimed: &HashSet<String>) -> bool {
        self.names().next().is_some() && self.names().all(|name| claimed.contains(name))
    }
}

#[derive(Default)]
pub(super) struct Parity {
    pub(super) sets: Vec<RawSet>,
    pub(super) bytes: u64,
    positions: HashMap<Id, usize>,
    packets: u64,
    recovery_blocks: usize,
    metadata_bytes: u64,
}

// Damaged and cut off packets are left out, the same data is usually in another volume
pub(super) fn read(paths: &[PathBuf], watch: &Watch) -> Result<Parity, Par2Error> {
    let mut parity = Parity::default();
    for (index, path) in paths.iter().enumerate() {
        ensure_regular_file(path)?;
        let len = fs::metadata(path)?.len();
        if len > MAX_FILE_BYTES {
            return Err(limit(format!(
                "{} exceeds the per-file parity limit",
                path.display()
            )));
        }
        parity.bytes = parity.bytes.saturating_add(len);
        if parity.bytes > MAX_INPUT_BYTES {
            return Err(limit("parity input is too large"));
        }
        parity.read_file(index, path, len, watch)?;
    }
    Ok(parity)
}

struct Header {
    len: u64,
    md5: Id,
    set_id: Id,
    kind: Id,
}

struct Body<'a> {
    parity_file: usize,
    offset: u64,
    header: &'a Header,
}

fn parse_header(bytes: &[u8; HEADER_BYTES as usize], remaining: u64) -> Option<Header> {
    let (magic, rest) = bytes.split_first_chunk::<8>()?;
    let (len, rest) = rest.split_first_chunk::<8>()?;
    let (md5, rest) = rest.split_first_chunk::<16>()?;
    let (set_id, rest) = rest.split_first_chunk::<16>()?;
    let len = u64::from_le_bytes(*len);
    let is_valid = magic == MAGIC
        && len >= HEADER_BYTES
        && len % 4 == 0
        && len <= remaining.min(MAX_PACKET_BYTES);
    is_valid.then_some(Header {
        len,
        md5: *md5,
        set_id: *set_id,
        kind: *rest.first_chunk()?,
    })
}

impl Parity {
    fn read_file(
        &mut self,
        index: usize,
        path: &Path,
        len: u64,
        watch: &Watch,
    ) -> Result<(), Par2Error> {
        let mut reader = BufReader::with_capacity(HEADER_BUFFER_BYTES, fs::File::open(path)?);
        let mut position = 0;
        let mut damaged_bytes = 0u64;
        while len.saturating_sub(position) >= HEADER_BYTES {
            watch.check()?;
            reader.seek(SeekFrom::Start(position))?;
            let mut bytes = [0u8; HEADER_BYTES as usize];
            reader.read_exact(&mut bytes)?;
            // False starts count too, or a file full of them would be searched without end
            self.packets += 1;
            if self.packets > MAX_PACKETS {
                return Err(limit("too many PAR2 packets"));
            }
            if let Some(header) = parse_header(&bytes, len - position) {
                let mut hasher = Md5::new();
                hasher.update(&bytes[32..]);
                let body = Body {
                    parity_file: index,
                    offset: position + HEADER_BYTES,
                    header: &header,
                };
                let is_intact = self.read_body(&mut reader, body, hasher, watch)?;
                // The length of a damaged packet may reach over good ones, so they are
                // searched for, but never for longer than reading the file once more
                if is_intact || damaged_bytes > len {
                    position += header.len;
                    continue;
                }
                damaged_bytes += header.len;
            }
            match find_magic(&mut reader, position + 1, watch)? {
                Some(next) => position = next,
                None => break,
            }
        }
        Ok(())
    }

    // Tells whether the checksum held, of the packets that are used
    fn read_body(
        &mut self,
        reader: &mut impl Read,
        body: Body,
        mut hasher: Md5,
        watch: &Watch,
    ) -> Result<bool, Par2Error> {
        let header = body.header;
        let len = header.len - HEADER_BYTES;
        if header.kind == *TYPE_RECOVERY && len >= 4 {
            let mut exponent = [0u8; 4];
            reader.read_exact(&mut exponent)?;
            hasher.update(exponent);
            hash_bytes(reader, len - 4, &mut hasher, watch)?;
            let is_intact = Id::from(hasher.finalize()) == header.md5;
            if is_intact {
                let slice = RecoverySlice {
                    parity_file: body.parity_file,
                    offset: body.offset + 4,
                    len: len - 4,
                };
                self.add_recovery(header.set_id, u32::from_le_bytes(exponent), slice)?;
            }
            return Ok(is_intact);
        }
        if ![TYPE_MAIN, TYPE_FILE_DESC, TYPE_IFSC].contains(&&header.kind) {
            return Ok(true);
        }
        if header.len > MAX_METADATA_PACKET_BYTES {
            return Err(limit("a PAR2 metadata packet is too large"));
        }
        let mut bytes = vec![0u8; len as usize];
        reader.read_exact(&mut bytes)?;
        hasher.update(&bytes);
        let is_intact = Id::from(hasher.finalize()) == header.md5;
        if is_intact {
            self.add_metadata(header, &bytes)?;
        }
        Ok(is_intact)
    }

    fn set(&mut self, id: Id) -> &mut RawSet {
        let index = *self.positions.entry(id).or_insert_with(|| {
            self.sets.push(RawSet::default());
            self.sets.len() - 1
        });
        &mut self.sets[index]
    }

    fn add_recovery(
        &mut self,
        set_id: Id,
        exponent: u32,
        slice: RecoverySlice,
    ) -> Result<(), Par2Error> {
        let recovery = &mut self.set(set_id).recovery;
        if recovery.contains_key(&exponent) {
            return Ok(());
        }
        recovery.insert(exponent, slice);
        self.recovery_blocks += 1;
        if self.recovery_blocks > MAX_RECOVERY_BLOCKS {
            return Err(limit(
                "PAR2 recovery set has too many blocks for in-process repair",
            ));
        }
        Ok(())
    }

    // Every volume repeats these packets, only the first copy is kept and counted
    fn add_metadata(&mut self, header: &Header, body: &[u8]) -> Result<(), Par2Error> {
        let set = self.set(header.set_id);
        let is_new = if header.kind == *TYPE_MAIN {
            set.add_main(body)?
        } else if header.kind == *TYPE_FILE_DESC {
            set.add_description(body)
        } else {
            set.add_slices(body)
        };
        if is_new {
            self.metadata_bytes += header.len;
        }
        let budget = if cfg!(target_os = "android") {
            16 * 1024 * 1024
        } else {
            64 * 1024 * 1024
        };
        if self.metadata_bytes > budget {
            return Err(limit("the parity files contain too much PAR2 metadata"));
        }
        Ok(())
    }
}

impl RawSet {
    fn add_main(&mut self, body: &[u8]) -> Result<bool, Par2Error> {
        let Some((slice_size, rest)) = body.split_first_chunk::<8>() else {
            return Ok(false);
        };
        let Some((count, ids)) = rest.split_first_chunk::<4>() else {
            return Ok(false);
        };
        let count = u32::from_le_bytes(*count) as usize;
        if count > MAX_SOURCE_FILES {
            return Err(limit(
                "PAR2 source set has too many files for in-process repair",
            ));
        }
        let (ids, _) = ids.as_chunks::<16>();
        if self.slice_size.is_some() || ids.len() < count {
            return Ok(false);
        }
        self.slice_size = Some(u64::from_le_bytes(*slice_size));
        self.order = ids[..count].to_vec();
        Ok(true)
    }

    fn add_description(&mut self, body: &[u8]) -> bool {
        let Some((fields, name)) = body.split_first_chunk::<56>() else {
            return false;
        };
        let (ids, size) = fields.split_at(48);
        let ((ids, _), Ok(size)) = (ids.as_chunks::<16>(), size.try_into()) else {
            return false;
        };
        if self.descriptions.contains_key(&ids[0]) {
            return false;
        }
        let name = name.split(|&byte| byte == 0).next().unwrap_or_default();
        let description = Description {
            md5: ids[1],
            size: u64::from_le_bytes(size),
            name: String::from_utf8_lossy(name).into_owned(),
        };
        self.descriptions.insert(ids[0], description);
        true
    }

    fn add_slices(&mut self, body: &[u8]) -> bool {
        let Some((id, checksums)) = body.split_first_chunk::<16>() else {
            return false;
        };
        let (checksums, rest) = checksums.as_chunks::<20>();
        if !rest.is_empty() || self.slices.contains_key(id) {
            return false;
        }
        let md5s = checksums
            .iter()
            .filter_map(|sum| sum.first_chunk().copied());
        self.slices.insert(*id, md5s.collect());
        true
    }
}

fn hash_bytes(
    reader: &mut impl Read,
    mut count: u64,
    hasher: &mut Md5,
    watch: &Watch,
) -> Result<(), Par2Error> {
    let mut buffer = vec![0u8; BUFFER_BYTES];
    while count > 0 {
        watch.check()?;
        let chunk = count.min(BUFFER_BYTES as u64) as usize;
        reader.read_exact(&mut buffer[..chunk])?;
        hasher.update(&buffer[..chunk]);
        count -= chunk as u64;
    }
    Ok(())
}

fn find_magic(
    reader: &mut (impl Read + Seek),
    mut from: u64,
    watch: &Watch,
) -> Result<Option<u64>, Par2Error> {
    let mut buffer = [0u8; HEADER_BUFFER_BYTES];
    loop {
        watch.check()?;
        reader.seek(SeekFrom::Start(from))?;
        let mut filled = 0;
        while filled < buffer.len() {
            match reader.read(&mut buffer[filled..]) {
                Ok(0) => break,
                Ok(read) => filled += read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error.into()),
            }
        }
        if let Some(found) = memmem::find(&buffer[..filled], MAGIC) {
            return Ok(Some(from + found as u64));
        }
        if filled < buffer.len() {
            return Ok(None);
        }
        // A magic may sit across the end of this read
        from += (filled - (MAGIC.len() - 1)) as u64;
    }
}
