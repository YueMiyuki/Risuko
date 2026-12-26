use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path};

use super::packets::{Id, RawSet, RecoverySlice, MAX_SLICE_BYTES, MAX_SOURCE_FILES};
use super::{ensure_regular_file, limit, Par2Error, Par2InputFile};
use crate::engine::usenet::limits::{validate_member_path, ArchiveLimits};

const MAX_SOURCE_BLOCKS: u64 = 65_535;

pub(super) struct Inputs<'a>(HashMap<&'a str, &'a Par2InputFile>);

impl<'a> Inputs<'a> {
    pub(super) fn new(
        files: &'a [Par2InputFile],
        limits: ArchiveLimits,
    ) -> Result<Self, Par2Error> {
        let mut by_name = HashMap::new();
        let mut portable_names = HashSet::new();
        for input in files {
            let name = input.manifest_name.as_str();
            check_name(name)?;
            if !portable_names.insert(name.to_lowercase()) {
                return Err(Par2Error::UnusableNames(format!(
                    "NZB output name {name} collides on case-insensitive filesystems"
                )));
            }
            ensure_regular_file(&input.source_path)?;
            let size = fs::metadata(&input.source_path)?.len();
            if size.max(input.expected_size.unwrap_or(0)) > limits.max_entry_bytes {
                return Err(limit(format!("{name} exceeds the per-file limit")));
            }
            by_name.insert(name, input);
        }
        if by_name.is_empty() {
            return Err(Par2Error::Malformed("no data files were supplied".into()));
        }
        Ok(Self(by_name))
    }
}

pub(super) struct SourceFile<'a> {
    pub(super) input: &'a Par2InputFile,
    pub(super) size: u64,
    pub(super) md5: Id,
    pub(super) slices: Vec<Id>,
}

impl SourceFile<'_> {
    pub(super) fn name(&self) -> &str {
        &self.input.manifest_name
    }
}

pub(super) struct RecoverySet<'a> {
    pub(super) slice_size: u64,
    // In the order of the main packet, which numbers the blocks
    pub(super) files: Vec<SourceFile<'a>>,
    pub(super) recovery: BTreeMap<u32, RecoverySlice>,
}

impl<'a> RecoverySet<'a> {
    pub(super) fn new(
        mut raw: RawSet,
        inputs: &Inputs<'a>,
        claimed: &HashSet<String>,
        limits: ArchiveLimits,
    ) -> Result<Self, Par2Error> {
        let Some(slice_size) = raw.slice_size else {
            return Err(Par2Error::Malformed("no PAR2 main packet".into()));
        };
        if slice_size == 0 || slice_size > MAX_SLICE_BYTES || slice_size % 2 != 0 {
            return Err(limit("invalid PAR2 slice size"));
        }
        let count = raw.order.len();
        if count as u64 > limits.max_entries || count > MAX_SOURCE_FILES {
            return Err(limit("too many PAR2 source files"));
        }
        if count == 0 || raw.order.iter().collect::<HashSet<_>>().len() != count {
            return Err(Par2Error::Malformed("incomplete PAR2 file order".into()));
        }
        let mut names = HashSet::new();
        for name in raw.names() {
            check_name(name)?;
            if !names.insert(name.to_lowercase()) {
                return Err(Par2Error::Malformed(format!(
                    "PAR2 source filename {name} collides on case-insensitive filesystems"
                )));
            }
        }
        let mut files = Vec::with_capacity(count);
        let mut blocks = 0u64;
        for id in &raw.order {
            let Some(description) = raw.descriptions.remove(id) else {
                return Err(Par2Error::Malformed("incomplete PAR2 file order".into()));
            };
            let name = description.name;
            let input = (inputs.0.get(name.as_str()))
                .filter(|_| !claimed.contains(&name))
                .ok_or_else(|| {
                    Par2Error::Malformed(format!("PAR2 source file {name} is not an NZB output"))
                })?;
            let slices = raw.slices.remove(id).unwrap_or_default();
            check_size(input, description.size, limits)?;
            let expected = description.size.div_ceil(slice_size);
            if slices.len() as u64 != expected {
                return Err(Par2Error::Malformed(format!(
                    "PAR2 slice metadata is incomplete for {name}"
                )));
            }
            blocks += expected;
            if blocks > MAX_SOURCE_BLOCKS {
                return Err(limit(
                    "PAR2 source set has too many blocks for in-process repair",
                ));
            }
            files.push(SourceFile {
                input,
                size: description.size,
                md5: description.md5,
                slices,
            });
        }
        raw.recovery.retain(|_, slice| slice.len >= slice_size);
        Ok(Self {
            slice_size,
            files,
            recovery: raw.recovery,
        })
    }
}

fn check_size(input: &Par2InputFile, size: u64, limits: ArchiveLimits) -> Result<(), Par2Error> {
    let name = &input.manifest_name;
    if input.expected_size.is_some_and(|expected| expected != size) {
        return Err(Par2Error::Malformed(format!(
            "PAR2 size does not match yEnc size for {name}"
        )));
    }
    if size > limits.max_entry_bytes {
        return Err(limit(format!("{name} exceeds the per-file limit")));
    }
    let carried = input
        .listed_bytes
        .saturating_mul(limits.max_compression_ratio);
    if size > carried {
        return Err(limit(format!(
            "{name} declares more data than its articles carry at the {}:1 ratio limit",
            limits.max_compression_ratio
        )));
    }
    if fs::metadata(&input.source_path)?.len() > size {
        return Err(limit(format!("{name} is larger than its PAR2 source size")));
    }
    Ok(())
}

fn check_name(name: &str) -> Result<(), Par2Error> {
    let mut components = Path::new(name).components();
    let is_plain = validate_member_path(name).is_ok()
        && matches!(components.next(), Some(Component::Normal(_)))
        && components.next().is_none();
    if !is_plain {
        return Err(Par2Error::UnsafePath(name.to_string()));
    }
    Ok(())
}
