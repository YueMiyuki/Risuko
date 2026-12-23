use crate::engine::archive_pipeline::{Par2Outcome, Par2Report};
use crate::engine::archive_safety::{validate_member_path, ArchiveLimits};
use crate::engine::http::sync_directory;
use md5::{Digest, Md5};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};
use tokio_util::sync::CancellationToken;

const PAR2_MAGIC: &[u8; 8] = b"PAR2\0PKT";
const PAR2_HEADER_BYTES: u64 = 64;
const PAR2_TYPE_MAIN: &[u8; 16] = b"PAR 2.0\0Main\0\0\0\0";
const PAR2_TYPE_FILE_DESC: &[u8; 16] = b"PAR 2.0\0FileDesc";
const PAR2_TYPE_IFSC: &[u8; 16] = b"PAR 2.0\0IFSC\0\0\0\0";
const PAR2_TYPE_RECOVERY: &[u8; 16] = b"PAR 2.0\0RecvSlic";
const MAX_PAR2_PACKET_COUNT: u64 = 100_000;
const MAX_PAR2_INPUT_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const MAX_PAR2_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_PAR2_SLICE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PAR2_METADATA_PACKET_BYTES: u64 = 8 * 1024 * 1024;
const MAX_PAR2_SOURCE_BLOCKS: u64 = 65_535;
const MAX_PAR2_SOURCE_FILES: u64 = 65_535;
const MAX_PAR2_RECOVERY_BLOCKS: u32 = 4_096;
const MAX_PAR2_REPAIR_BLOCKS: u32 = 1_024;
const PAR2_REPAIR_MATRIX_BYTES_PER_CELL: u64 = 8;
const PAR2_REPAIR_BATCH_BLOCKS: u64 = 24;
const SPARSE_COPY_BUFFER_BYTES: usize = 256 * 1024;
const SPARSE_COPY_ZERO_CHUNK_BYTES: usize = 128 * 1024;
const PAR2_INDEX_BUFFER_BYTES: usize = 4 * 1024;
const VERIFY_HASH_BUFFER_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Par2InputFile {
    pub manifest_name: String,
    pub source_path: PathBuf,
    pub output_path: PathBuf,
    pub expected_size: Option<u64>,
    pub listed_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct Par2RepairRequest {
    pub destination: PathBuf,
    pub data_files: Vec<Par2InputFile>,
    pub parity_files: Vec<PathBuf>,
    pub required_incomplete_names: BTreeSet<String>,
    pub limits: ArchiveLimits,
    pub active_started_at: Option<Instant>,
    pub active_elapsed_before_repair: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Par2RepairResult {
    pub report: Par2Report,
    pub promoted_outputs: Vec<PathBuf>,
}

#[derive(Debug)]
pub enum Par2Error {
    MissingParity,
    Malformed(String),
    UnusableNames(String),
    UnsafePath(String),
    Limits(String),
    InsufficientRecovery { needed: u32, available: u32 },
    Cancelled,
    Repair(String),
    Io(io::Error),
}

impl std::fmt::Display for Par2Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingParity => {
                formatter.write_str("PAR2 repair requires a complete index and recovery volume")
            }
            Self::Malformed(message) => write!(formatter, "malformed PAR2: {message}"),
            Self::UnusableNames(message) => formatter.write_str(message),
            Self::UnsafePath(path) => write!(formatter, "unsafe PAR2 filename: {path}"),
            Self::Limits(message) => write!(formatter, "PAR2 safety limit: {message}"),
            Self::InsufficientRecovery { needed, available } => write!(
                formatter,
                "PAR2 recovery is insufficient: need {needed} blocks, have {available}"
            ),
            Self::Cancelled => formatter.write_str("Download cancelled"),
            Self::Repair(message) => write!(formatter, "PAR2 repair failed: {message}"),
            Self::Io(error) => write!(formatter, "PAR2 I/O: {error}"),
        }
    }
}

impl std::error::Error for Par2Error {}

impl From<io::Error> for Par2Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

type VerifyKey = (PathBuf, [u8; 16], u64);
type VerifyRecord = (u64, SystemTime, Option<Vec<u32>>);

#[derive(Default)]
pub struct VerifyMemo {
    records: Mutex<HashMap<VerifyKey, VerifyRecord>>,
    promoted: Mutex<Vec<PathBuf>>,
}

impl VerifyMemo {
    // Has the files of the sets that went well even when a later set failed
    pub fn take_promoted(&self) -> Vec<PathBuf> {
        let mut promoted = (self.promoted.lock()).unwrap_or_else(|error| error.into_inner());
        std::mem::take(&mut *promoted)
    }
}

#[derive(Default)]
struct VerifyInputs<'a> {
    in_place: HashMap<String, PathBuf>,
    incomplete: Option<&'a BTreeSet<String>>,
    memo: Option<&'a VerifyMemo>,
}

#[cfg(test)]
pub fn verify_or_repair(request: &Par2RepairRequest) -> Result<Par2RepairResult, Par2Error> {
    verify_or_repair_with_cancel(request, &VerifyMemo::default(), None)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SetMode {
    Apply,
    CheckOnly,
}

struct SetRequest<'a> {
    request: Par2RepairRequest,
    data_by_name: HashMap<String, &'a Par2InputFile>,
    parity: ValidatedParityFiles,
}

pub fn verify_or_repair_with_cancel(
    request: &Par2RepairRequest,
    memo: &VerifyMemo,
    cancel: Option<&CancellationToken>,
) -> Result<Par2RepairResult, Par2Error> {
    check_cancel(cancel)?;
    check_active_time(request)?;
    if request.parity_files.is_empty() {
        return Err(Par2Error::MissingParity);
    }
    fs::create_dir_all(&request.destination)?;
    let limits = request.limits;
    let data_by_name = validate_input_files(&request.data_files, limits)?;
    let parity = validate_parity_files(&request.parity_files)?;
    let sets = group_by_recovery_set(&parity.files);
    if sets.len() < 2 {
        return verify_or_repair_one_set(
            request,
            &data_by_name,
            &parity,
            memo,
            cancel,
            SetMode::Apply,
        );
    }
    verify_or_repair_sets(request, &data_by_name, &parity, sets, memo, cancel)
}

fn group_by_recovery_set(files: &[ValidatedParityFile]) -> Vec<ValidatedParityFiles> {
    let mut sets: Vec<([u8; 16], ValidatedParityFiles)> = Vec::new();
    for file in files {
        let position = match sets.iter().position(|(id, _)| *id == file.set_id) {
            Some(position) => position,
            None => {
                sets.push((
                    file.set_id,
                    ValidatedParityFiles {
                        total: ParityStats::default(),
                        files: Vec::new(),
                    },
                ));
                sets.len() - 1
            }
        };
        let set = &mut sets[position].1;
        set.total.bytes = set.total.bytes.saturating_add(file.stats.bytes);
        set.total.packets = set.total.packets.saturating_add(file.stats.packets);
        set.total.recovery_blocks = set
            .total
            .recovery_blocks
            .saturating_add(file.stats.recovery_blocks);
        set.files.push(file.clone());
    }
    sets.into_iter().map(|(_, set)| set).collect()
}

fn recovery_set_sources(set: &ValidatedParityFiles) -> BTreeMap<String, u64> {
    let mut files = set.files.iter().collect::<Vec<_>>();
    files.sort_by_key(|file| file.stats.bytes);
    files
        .into_iter()
        .filter_map(|file| rust_par2::parse(&file.path).ok())
        .find(|file_set| !file_set.files.is_empty())
        .map(|file_set| {
            file_set
                .files
                .into_values()
                .map(|file| (file.filename, file.size))
                .collect()
        })
        .unwrap_or_default()
}

fn verify_or_repair_sets<'a>(
    request: &'a Par2RepairRequest,
    data_by_name: &HashMap<String, &'a Par2InputFile>,
    parity: &ValidatedParityFiles,
    sets: Vec<ValidatedParityFiles>,
    memo: &VerifyMemo,
    cancel: Option<&CancellationToken>,
) -> Result<Par2RepairResult, Par2Error> {
    let mut owned = HashSet::new();
    let mut source_bytes = 0u64;
    let mut set_requests = Vec::new();
    for set in sets {
        check_cancel(cancel)?;
        let names = recovery_set_sources(&set)
            .into_iter()
            .filter(|(name, _)| owned.insert(name.clone()))
            .collect::<BTreeMap<_, _>>();
        let set_data = data_by_name
            .iter()
            .filter(|(name, _)| names.contains_key(*name))
            .map(|(name, input)| (name.clone(), *input))
            .collect::<HashMap<_, _>>();
        if set_data.is_empty() {
            continue;
        }
        for size in names.values() {
            source_bytes = source_bytes
                .checked_add(*size)
                .ok_or_else(|| Par2Error::Limits("PAR2 source size overflowed".into()))?;
        }
        set_requests.push(SetRequest {
            request: Par2RepairRequest {
                destination: request.destination.clone(),
                data_files: request
                    .data_files
                    .iter()
                    .filter(|input| names.contains_key(&input.manifest_name))
                    .cloned()
                    .collect(),
                parity_files: set.files.iter().map(|file| file.path.clone()).collect(),
                required_incomplete_names: request
                    .required_incomplete_names
                    .iter()
                    .filter(|name| names.contains_key(*name))
                    .cloned()
                    .collect(),
                limits: request.limits,
                active_started_at: request.active_started_at,
                active_elapsed_before_repair: request.active_elapsed_before_repair,
            },
            data_by_name: set_data,
            parity: set,
        });
    }
    if set_requests.is_empty() {
        return verify_or_repair_one_set(
            request,
            data_by_name,
            parity,
            memo,
            cancel,
            SetMode::Apply,
        );
    }
    validate_task_budget(
        request,
        SourceStats {
            bytes: source_bytes,
        },
        parity.total,
    )?;

    let mut usable = Vec::new();
    let mut skipped = Vec::new();
    let mut short: Option<(u32, u32)> = None;
    for set in set_requests {
        check_cancel(cancel)?;
        check_active_time(request)?;
        match verify_or_repair_one_set(
            &set.request,
            &set.data_by_name,
            &set.parity,
            memo,
            cancel,
            SetMode::CheckOnly,
        ) {
            Ok(_) => usable.push(set),
            Err(Par2Error::InsufficientRecovery { needed, available }) => {
                let (total_needed, total_available) = short.unwrap_or_default();
                short = Some((
                    total_needed.saturating_add(needed),
                    total_available.saturating_add(available),
                ));
                usable.push(set);
            }
            Err(Par2Error::Malformed(message)) => {
                tracing::warn!(%message, "skipping a PAR2 recovery set that cannot be used");
                skipped.push(message);
            }
            Err(error) => return Err(error),
        }
    }
    let uncovered = request
        .required_incomplete_names
        .iter()
        .filter(|name| {
            !usable
                .iter()
                .any(|set| set.request.required_incomplete_names.contains(*name))
        })
        .cloned()
        .collect::<Vec<_>>();
    if !uncovered.is_empty() {
        return Err(Par2Error::Repair(format!(
            "no complete PAR2 recovery set covers incomplete files {}",
            uncovered.join(", ")
        )));
    }
    if let Some((needed, available)) = short {
        return Err(Par2Error::InsufficientRecovery { needed, available });
    }
    if usable.is_empty() {
        return Err(Par2Error::Malformed(skipped.join("; ")));
    }

    let mut outcome = Par2Outcome::Verified;
    let mut recovered_bytes = 0u64;
    let mut promoted_outputs = Vec::new();
    for set in &usable {
        check_cancel(cancel)?;
        check_active_time(request)?;
        let result = verify_or_repair_one_set(
            &set.request,
            &set.data_by_name,
            &set.parity,
            memo,
            cancel,
            SetMode::Apply,
        )?;
        if result.report.outcome == Par2Outcome::Repaired {
            outcome = Par2Outcome::Repaired;
        }
        recovered_bytes = recovered_bytes.saturating_add(result.report.recovered_bytes);
        promoted_outputs.extend(result.promoted_outputs);
    }
    Ok(Par2RepairResult {
        report: Par2Report {
            outcome,
            recovered_bytes,
        },
        promoted_outputs,
    })
}

fn verify_or_repair_one_set(
    request: &Par2RepairRequest,
    data_by_name: &HashMap<String, &Par2InputFile>,
    parity: &ValidatedParityFiles,
    memo: &VerifyMemo,
    cancel: Option<&CancellationToken>,
    mode: SetMode,
) -> Result<Par2RepairResult, Par2Error> {
    let links_work = hard_links_work(&request.destination);
    let result = verify_or_repair_one_set_with(
        request,
        data_by_name,
        parity,
        memo,
        cancel,
        mode,
        links_work,
        &|path| risuko_util::available_space(path),
    )?;
    let mut promoted = (memo.promoted.lock()).unwrap_or_else(|error| error.into_inner());
    promoted.extend_from_slice(&result.promoted_outputs);
    Ok(result)
}

fn verify_or_repair_one_set_with(
    request: &Par2RepairRequest,
    data_by_name: &HashMap<String, &Par2InputFile>,
    parity: &ValidatedParityFiles,
    memo: &VerifyMemo,
    cancel: Option<&CancellationToken>,
    mode: SetMode,
    links_work: bool,
    available_space: &dyn Fn(&Path) -> io::Result<u64>,
) -> Result<Par2RepairResult, Par2Error> {
    let limits = request.limits;
    let (file_set, source) = parse_index(
        &parity.files,
        data_by_name,
        &request.required_incomplete_names,
        limits,
    )?;
    validate_task_budget(request, source, parity.total)?;
    validate_verification_resources(&file_set)?;
    let mut inputs = VerifyInputs {
        in_place: HashMap::new(),
        incomplete: Some(&request.required_incomplete_names),
        memo: Some(memo),
    };
    let mut unpromoted = BTreeMap::new();
    for file in file_set.files.values() {
        let input = data_by_name
            .get(&file.filename)
            .ok_or_else(|| Par2Error::UnsafePath(file.filename.clone()))?;
        ensure_regular_file(&input.source_path)?;
        inputs
            .in_place
            .insert(file.filename.clone(), input.source_path.clone());
        if input.source_path != input.output_path {
            unpromoted.insert(file.filename.clone(), file.size);
        }
    }
    let unpromoted_bytes = unpromoted
        .values()
        .fold(0u64, |total, size| total.saturating_add(*size));
    ensure_staging_space(
        request,
        staging_write_bytes(links_work, unpromoted_bytes, 0)?,
        parity.total.bytes,
        available_space,
    )?;
    let stage =
        StageTempDir::create_in(&request.destination, ".risuko-par2-").map_err(Par2Error::Io)?;
    let work = stage.path().join("work");
    fs::create_dir(&work)?;
    stage_parity_files(&work, &request.parity_files, cancel, false)?;

    check_cancel(cancel)?;
    check_active_time(request)?;
    let verification = verify_with_cancel_inner(&file_set, &work, &inputs, cancel, None, None)?;
    check_cancel(cancel)?;
    check_active_time(request)?;
    if verification.all_correct() {
        if mode == SetMode::CheckOnly {
            return Ok(checked_result(Par2Outcome::Verified));
        }
        let mut promoted_outputs = Vec::new();
        for name in file_set_names(&file_set)? {
            let input = data_by_name
                .get(&name)
                .ok_or_else(|| Par2Error::UnsafePath(name.clone()))?;
            if input.source_path == input.output_path {
                promoted_outputs.push(input.output_path.clone());
            }
        }
        let moved = unpromoted.into_keys().collect();
        stage_intact_files(&work, &file_set, data_by_name, &moved, cancel)?;
        promoted_outputs.extend(promote_outputs(&work, &moved, data_by_name, cancel)?);
        return Ok(Par2RepairResult {
            report: Par2Report {
                outcome: Par2Outcome::Verified,
                recovered_bytes: 0,
            },
            promoted_outputs,
        });
    }
    validate_repair_resources(&verification, &file_set)?;
    if !verification.repair_possible {
        return Err(Par2Error::InsufficientRecovery {
            needed: verification.blocks_needed(),
            available: verification.recovery_blocks_available,
        });
    }
    if mode == SetMode::CheckOnly {
        return Ok(checked_result(Par2Outcome::Repaired));
    }

    let changed_names: BTreeSet<String> = verification
        .damaged
        .iter()
        .map(|file| file.filename.clone())
        .chain(
            verification
                .missing
                .iter()
                .map(|file| file.filename.clone()),
        )
        .collect();
    let changed_bytes = file_set
        .files
        .values()
        .filter(|file| changed_names.contains(&file.filename))
        .fold(0u64, |total, file| total.saturating_add(file.size));
    unpromoted.retain(|name, _| !changed_names.contains(name));
    let unpromoted_bytes = unpromoted
        .values()
        .fold(0u64, |total, size| total.saturating_add(*size));
    ensure_staging_space(
        request,
        staging_write_bytes(links_work, unpromoted_bytes, changed_bytes)?,
        0,
        available_space,
    )?;
    let moved = unpromoted.into_keys().collect();
    stage_intact_files(&work, &file_set, data_by_name, &moved, cancel)?;
    for name in &changed_names {
        check_cancel(cancel)?;
        let input = data_by_name
            .get(name)
            .ok_or_else(|| Par2Error::UnsafePath(name.clone()))?;
        sparse_copy(&input.source_path, &work.join(name), cancel, true)?;
    }
    inputs
        .in_place
        .retain(|name, _| !changed_names.contains(name));
    check_cancel(cancel)?;
    check_active_time(request)?;
    let repair =
        repair_from_verify_with_cancel(&file_set, &work, &inputs.in_place, &verification, cancel)
            .map_err(|error| match error {
            Par2Error::Cancelled => Par2Error::Cancelled,
            error => Par2Error::Repair(error.to_string()),
        })?;
    check_cancel(cancel)?;
    check_active_time(request)?;

    let promoted_names = changed_names.into_iter().chain(moved).collect();
    let promoted_outputs = promote_outputs(&work, &promoted_names, data_by_name, cancel)?;
    Ok(Par2RepairResult {
        report: Par2Report {
            outcome: Par2Outcome::Repaired,
            recovered_bytes: (repair.blocks_repaired as u64).saturating_mul(file_set.slice_size),
        },
        promoted_outputs,
    })
}

fn checked_result(outcome: Par2Outcome) -> Par2RepairResult {
    Par2RepairResult {
        report: Par2Report {
            outcome,
            recovered_bytes: 0,
        },
        promoted_outputs: Vec::new(),
    }
}

fn check_cancel(cancel: Option<&CancellationToken>) -> Result<(), Par2Error> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        Err(Par2Error::Cancelled)
    } else {
        Ok(())
    }
}

#[cfg(test)]
fn verify_with_cancel(
    file_set: &rust_par2::Par2FileSet,
    dir: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<rust_par2::VerifyResult, Par2Error> {
    verify_with_cancel_inner(file_set, dir, &VerifyInputs::default(), cancel, None, None)
}

#[cfg(test)]
fn verify_with_cancel_hook(
    file_set: &rust_par2::Par2FileSet,
    dir: &Path,
    cancel: Option<&CancellationToken>,
    hook: &mut dyn FnMut(),
) -> Result<rust_par2::VerifyResult, Par2Error> {
    verify_with_cancel_inner(
        file_set,
        dir,
        &VerifyInputs::default(),
        cancel,
        None,
        Some(hook),
    )
}

fn verify_with_cancel_inner(
    file_set: &rust_par2::Par2FileSet,
    dir: &Path,
    inputs: &VerifyInputs,
    cancel: Option<&CancellationToken>,
    only: Option<&HashSet<String>>,
    mut hook: Option<&mut dyn FnMut()>,
) -> Result<rust_par2::VerifyResult, Par2Error> {
    let mut files: Vec<_> = file_set
        .files
        .values()
        .filter(|file| only.is_none_or(|names| names.contains(&file.filename)))
        .collect();
    files.sort_by_key(|file| &file.filename);
    let mut intact = Vec::new();
    let mut damaged = Vec::new();
    let mut missing = Vec::new();

    if hook.is_none() && files.len() > 1 {
        let workers = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
            .clamp(1, 8)
            .min(files.len());
        let next_index = AtomicUsize::new(0);
        let mut collected: Vec<Option<FileVerifyOutcome>> =
            (0..files.len()).map(|_| None).collect();
        let outcomes = std::thread::scope(
            |scope| -> Result<Vec<Vec<(usize, FileVerifyOutcome)>>, Par2Error> {
                let mut handles = Vec::with_capacity(workers);
                let mut spawn_err: Option<io::Error> = None;
                for _ in 0..workers {
                    let files = &files;
                    let next_index = &next_index;
                    match std::thread::Builder::new().spawn_scoped(scope, move || {
                        let mut local = Vec::new();
                        loop {
                            let idx = next_index.fetch_add(1, Ordering::Relaxed);
                            if idx >= files.len() {
                                break;
                            }
                            let outcome = verify_one_file(
                                &member_path(dir, &inputs.in_place, &files[idx].filename),
                                inputs,
                                file_set.slice_size,
                                files[idx],
                                cancel,
                                None,
                            )?;
                            local.push((idx, outcome));
                        }
                        Ok::<_, Par2Error>(local)
                    }) {
                        Ok(handle) => handles.push(handle),
                        Err(err) => {
                            next_index.store(files.len(), Ordering::Relaxed);
                            spawn_err = Some(err);
                            break;
                        }
                    }
                }
                let mut all = Vec::with_capacity(handles.len());
                let mut first_err: Option<Par2Error> = None;
                for handle in handles {
                    match handle.join() {
                        Ok(Ok(local)) => all.push(local),
                        Ok(Err(err)) => {
                            if first_err.is_none() {
                                first_err = Some(err);
                            }
                        }
                        Err(_) => {
                            if first_err.is_none() {
                                first_err = Some(Par2Error::Repair(
                                    "PAR2 verification worker panicked".into(),
                                ));
                            }
                        }
                    }
                }
                if let Some(err) = first_err {
                    return Err(err);
                }
                if let Some(err) = spawn_err {
                    return Err(Par2Error::Io(err));
                }
                Ok(all)
            },
        )?;
        for batch in outcomes {
            for (idx, outcome) in batch {
                collected[idx] = Some(outcome);
            }
        }
        for outcome in collected.into_iter().flatten() {
            match outcome {
                FileVerifyOutcome::Intact(item) => intact.push(item),
                FileVerifyOutcome::Damaged(item) => damaged.push(item),
                FileVerifyOutcome::Missing(item) => missing.push(item),
            }
        }
    } else {
        for file in files {
            let path = member_path(dir, &inputs.in_place, &file.filename);
            let slice_size = file_set.slice_size;
            let outcome = if let Some(hook) = hook.as_mut() {
                verify_one_file(&path, inputs, slice_size, file, cancel, Some(&mut **hook))?
            } else {
                verify_one_file(&path, inputs, slice_size, file, cancel, None)?
            };
            match outcome {
                FileVerifyOutcome::Intact(item) => intact.push(item),
                FileVerifyOutcome::Damaged(item) => damaged.push(item),
                FileVerifyOutcome::Missing(item) => missing.push(item),
            }
        }
    }

    let recovery_blocks_available = if only.is_some() {
        file_set.recovery_block_count
    } else {
        recovery_block_count_with_cancel(dir, file_set, cancel)?
    };
    let blocks_needed = damaged
        .iter()
        .map(|file| file.damaged_block_count)
        .sum::<u32>()
        .saturating_add(missing.iter().map(|file| file.block_count).sum::<u32>());
    Ok(rust_par2::VerifyResult {
        intact,
        damaged,
        missing,
        recovery_blocks_available,
        repair_possible: blocks_needed <= recovery_blocks_available,
    })
}

enum FileVerifyOutcome {
    Intact(rust_par2::VerifiedFile),
    Damaged(rust_par2::DamagedFile),
    Missing(rust_par2::MissingFile),
}

fn member_path(dir: &Path, in_place: &HashMap<String, PathBuf>, name: &str) -> PathBuf {
    in_place
        .get(name)
        .cloned()
        .unwrap_or_else(|| dir.join(name))
}

fn verify_one_file(
    path: &Path,
    inputs: &VerifyInputs,
    slice_size: u64,
    file: &rust_par2::Par2File,
    cancel: Option<&CancellationToken>,
    hook: Option<&mut dyn FnMut()>,
) -> Result<FileVerifyOutcome, Par2Error> {
    check_cancel(cancel)?;
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(_) => {
            return Ok(FileVerifyOutcome::Missing(rust_par2::MissingFile {
                filename: file.filename.clone(),
                expected_size: file.size,
                block_count: blocks_for_size(file.size, slice_size),
            }));
        }
    };
    let total = blocks_for_size(file.size, slice_size);
    let outcome = |bad: Option<Vec<u32>>| match bad {
        None => FileVerifyOutcome::Intact(rust_par2::VerifiedFile {
            filename: file.filename.clone(),
            size: file.size,
        }),
        Some(indices) => FileVerifyOutcome::Damaged(rust_par2::DamagedFile {
            filename: file.filename.clone(),
            size: metadata.len(),
            damaged_block_count: indices.len() as u32,
            total_block_count: total,
            damaged_block_indices: indices,
        }),
    };
    if metadata.len() != file.size {
        return Ok(outcome(Some((0..total).collect())));
    }

    let memo = inputs
        .memo
        .zip(metadata.modified().ok())
        .map(|(memo, modified)| (memo, modified, (path.to_path_buf(), file.hash, slice_size)));
    if let Some((memo, modified, key)) = &memo {
        let records = (memo.records.lock()).unwrap_or_else(|error| error.into_inner());
        if let Some((len, seen, bad)) = records.get(key) {
            if *len == metadata.len() && seen == modified {
                return Ok(outcome(bad.clone()));
            }
        }
    }

    let mut read_failed = false;
    let mut slices_bad = || match damaged_blocks_with_cancel(path, &file.slices, slice_size, cancel)
    {
        Ok(indices) => Ok(indices),
        Err(Par2Error::Cancelled) => Err(Par2Error::Cancelled),
        Err(_) => {
            read_failed = true;
            Ok((0..file.slices.len() as u32).collect::<Vec<_>>())
        }
    };
    let mut bad = if inputs
        .incomplete
        .is_some_and(|names| names.contains(&file.filename))
    {
        Some(slices_bad()?)
    } else {
        None
    };
    let mut hash_failed = false;
    if bad.as_ref().is_none_or(Vec::is_empty) {
        match md5_file_with_cancel(path, cancel, hook) {
            Ok(hash) if hash == file.hash => bad = None,
            Ok(_) => {
                if bad.is_none() {
                    bad = Some(slices_bad()?);
                }
            }
            Err(Par2Error::Cancelled) => return Err(Par2Error::Cancelled),
            Err(_) => {
                hash_failed = true;
                bad = Some((0..total).collect());
            }
        }
    }
    if let Some((memo, modified, key)) = memo {
        if !read_failed && !hash_failed {
            memo.records
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .insert(key, (metadata.len(), modified, bad.clone()));
        }
    }
    Ok(outcome(bad))
}

fn blocks_for_size(size: u64, slice_size: u64) -> u32 {
    if slice_size == 0 {
        0
    } else {
        size.div_ceil(slice_size) as u32
    }
}

fn md5_file_with_cancel(
    path: &Path,
    cancel: Option<&CancellationToken>,
    mut hook: Option<&mut dyn FnMut()>,
) -> Result<[u8; 16], Par2Error> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Md5::new();
    let mut buffer = vec![0u8; VERIFY_HASH_BUFFER_BYTES as usize];
    loop {
        check_cancel(cancel)?;
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        if let Some(hook) = hook.as_deref_mut() {
            hook();
        }
    }
    Ok(hasher.finalize().into())
}

fn damaged_blocks_with_cancel(
    path: &Path,
    slices: &[rust_par2::SliceChecksum],
    slice_size: u64,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<u32>, Par2Error> {
    if slices.is_empty() {
        return Ok(Vec::new());
    }
    let mut file = fs::File::open(path)?;
    let mut buffer = vec![0u8; slice_size as usize];
    let mut damaged = Vec::new();
    for (index, expected) in slices.iter().enumerate() {
        check_cancel(cancel)?;
        let mut read = 0;
        let mut reached_eof = false;
        while read < buffer.len() {
            let chunk = file.read(&mut buffer[read..])?;
            if chunk == 0 {
                reached_eof = true;
                break;
            }
            read += chunk;
            check_cancel(cancel)?;
        }
        if read == 0 {
            damaged.extend(index as u32..slices.len() as u32);
            break;
        }
        let mut hasher = Md5::new();
        if read < buffer.len() {
            buffer[read..].fill(0);
            hasher.update(&buffer);
        } else {
            hasher.update(&buffer[..read]);
        }
        let hash: [u8; 16] = hasher.finalize().into();
        if hash != expected.md5 {
            damaged.push(index as u32);
        }
        if reached_eof {
            damaged.extend((index as u32 + 1)..slices.len() as u32);
            break;
        }
    }
    Ok(damaged)
}

fn recovery_block_count_with_cancel(
    dir: &Path,
    file_set: &rust_par2::Par2FileSet,
    cancel: Option<&CancellationToken>,
) -> Result<u32, Par2Error> {
    if fs::read_dir(dir).is_err() {
        return Ok(file_set.recovery_block_count);
    }
    let index =
        match index_recovery_packets(dir, &file_set.recovery_set_id, file_set.slice_size, cancel) {
            Ok((_, index)) => index,
            Err(Par2Error::Cancelled) => return Err(Par2Error::Cancelled),
            Err(_) => return Ok(file_set.recovery_block_count),
        };
    Ok(if index.is_empty() {
        file_set.recovery_block_count
    } else {
        index.len() as u32
    })
}

fn repair_from_verify_with_cancel(
    file_set: &rust_par2::Par2FileSet,
    dir: &Path,
    in_place: &HashMap<String, PathBuf>,
    verification: &rust_par2::VerifyResult,
    cancel: Option<&CancellationToken>,
) -> Result<rust_par2::RepairResult, Par2Error> {
    check_cancel(cancel)?;
    if verification.all_correct() {
        return Err(Par2Error::Repair(
            "No damage detected — nothing to repair".into(),
        ));
    }
    let blocks_needed = verification.blocks_needed() as usize;
    let block_map = CancellableBlockMap::new(file_set);
    let damaged_indices = cancellable_damaged_indices(verification, &block_map);
    let damaged_count = damaged_indices.len();
    let mut recovery_blocks = load_recovery_blocks_with_cancel(
        dir,
        &file_set.recovery_set_id,
        file_set.slice_size,
        blocks_needed.max(damaged_count),
        cancel,
    )?;
    if recovery_blocks.len() < blocks_needed {
        return Err(Par2Error::Repair(format!(
            "Insufficient recovery data: need {}, have {}",
            blocks_needed,
            recovery_blocks.len()
        )));
    }
    recovery_blocks.truncate(damaged_count);
    let recovery_exponents = recovery_blocks
        .iter()
        .map(|block| block.exponent)
        .collect::<Vec<_>>();
    let constants = rust_par2::matrix::par2_input_constants(block_map.total_blocks as usize);
    let mut matrix = rust_par2::matrix::GfMatrix::zeros(damaged_count, damaged_count);
    for (row, exponent) in recovery_exponents.iter().copied().enumerate() {
        check_cancel(cancel)?;
        for (column, index) in damaged_indices.iter().copied().enumerate() {
            matrix.set(row, column, rust_par2::gf::pow(constants[index], exponent));
        }
    }
    let inverse = invert_matrix_with_cancel(&matrix, cancel)?;
    let slice_size = file_set.slice_size as usize;
    let damaged_set = damaged_indices.iter().copied().collect::<HashSet<_>>();
    let mut adjusted = recovery_blocks
        .into_iter()
        .map(|block| block.data)
        .collect::<Vec<_>>();
    let intact_indices = (0..block_map.total_blocks as usize)
        .filter(|index| !damaged_set.contains(index))
        .collect::<Vec<_>>();
    let mut file_handles = HashMap::new();
    let max_batch = (PAR2_REPAIR_BATCH_BLOCKS as usize).min(intact_indices.len());
    let mut batch_buffers: Vec<Vec<u8>> = (0..max_batch).map(|_| vec![0u8; slice_size]).collect();
    for batch in intact_indices.chunks(PAR2_REPAIR_BATCH_BLOCKS as usize) {
        check_cancel(cancel)?;
        for (slot, &index) in batch.iter().enumerate() {
            read_source_block_into_with_cancel(
                dir,
                in_place,
                &block_map,
                index,
                slice_size,
                &mut file_handles,
                &mut batch_buffers[slot],
                cancel,
            )?;
        }
        let batch_refs: Vec<&[u8]> = batch_buffers[..batch.len()]
            .iter()
            .map(Vec::as_slice)
            .collect();
        let coeffs: Vec<Vec<u16>> = recovery_exponents
            .iter()
            .map(|&exponent| {
                batch
                    .iter()
                    .map(|&index| rust_par2::gf::pow(constants[index], exponent))
                    .collect()
            })
            .collect();
        gf_mul_add_tiled_parallel(&mut adjusted, &batch_refs, &coeffs, cancel)?;
    }
    drop(batch_buffers);

    let adjusted_refs = adjusted.iter().map(Vec::as_slice).collect::<Vec<_>>();
    let mut outputs = (0..damaged_count)
        .map(|_| vec![0u8; slice_size])
        .collect::<Vec<_>>();
    let inverse_coeffs: Vec<Vec<u16>> = (0..damaged_count)
        .map(|row| {
            (0..damaged_count)
                .map(|col| inverse.get(row, col))
                .collect()
        })
        .collect();
    gf_mul_add_tiled_parallel(&mut outputs, &adjusted_refs, &inverse_coeffs, cancel)?;

    let repaired_blocks = damaged_indices
        .iter()
        .copied()
        .zip(outputs)
        .collect::<Vec<_>>();
    let mut files_touched = HashSet::new();
    let mut current_write: Option<(String, fs::File)> = None;
    for (global_index, data) in &repaired_blocks {
        check_cancel(cancel)?;
        let (filename, offset, write_len) = block_map.global_to_file(*global_index, slice_size);
        let (open_name, mut file) = match current_write.take() {
            Some((open_name, file)) if open_name == filename => (open_name, file),
            previous => {
                if let Some((_, finished)) = previous {
                    risuko_util::sync_all(&finished)?;
                }
                let path = dir.join(&filename);
                let file = fs::OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .open(&path)?;
                let expected_size = block_map
                    .files
                    .iter()
                    .find(|entry| entry.filename == filename)
                    .map(|entry| entry.file_size)
                    .unwrap_or_default();
                if file.metadata()?.len() < expected_size {
                    file.set_len(expected_size)?;
                }
                (filename.clone(), file)
            }
        };
        file.seek(SeekFrom::Start(offset as u64))?;
        file.write_all(&data[..write_len])?;
        files_touched.insert(filename);
        current_write = Some((open_name, file));
    }
    if let Some((_, finished)) = current_write {
        risuko_util::sync_all(&finished)?;
    }

    let mut recheck = files_touched.clone();
    recheck.extend(
        verification
            .damaged
            .iter()
            .map(|file| file.filename.clone())
            .chain(
                verification
                    .missing
                    .iter()
                    .map(|file| file.filename.clone()),
            ),
    );
    let post_repair = verify_with_cancel_inner(
        file_set,
        dir,
        &VerifyInputs::default(),
        cancel,
        Some(&recheck),
        None,
    )?;
    if !post_repair.all_correct() {
        return Err(Par2Error::Repair(format!(
            "Verification after repair failed: {post_repair}"
        )));
    }
    Ok(rust_par2::RepairResult {
        success: true,
        blocks_repaired: repaired_blocks.len() as u32,
        files_repaired: files_touched.len(),
        message: "All files repaired and verified".into(),
    })
}

fn invert_matrix_with_cancel(
    matrix: &rust_par2::matrix::GfMatrix,
    cancel: Option<&CancellationToken>,
) -> Result<rust_par2::matrix::GfMatrix, Par2Error> {
    if matrix.rows != matrix.cols {
        return Err(Par2Error::Repair("Decode matrix is not square".into()));
    }
    let size = matrix.rows;
    let row_bytes = (size * 4).next_multiple_of(32);
    let mut augmented = (0..size)
        .map(|row| {
            let mut bytes = vec![0u8; row_bytes];
            let (cells, _) = bytes.as_chunks_mut::<2>();
            for (column, cell) in cells.iter_mut().take(size).enumerate() {
                *cell = matrix.get(row, column).to_le_bytes();
            }
            cells[size + row] = 1u16.to_le_bytes();
            bytes
        })
        .collect::<Vec<_>>();
    let cell =
        |row: &[u8], column: usize| u16::from_le_bytes([row[column * 2], row[column * 2 + 1]]);
    for column in 0..size {
        check_cancel(cancel)?;
        let pivot = (column..size)
            .find(|&row| cell(&augmented[row], column) != 0)
            .ok_or_else(|| Par2Error::Repair("Decode matrix is singular".into()))?;
        augmented.swap(column, pivot);
        let mut pivot_row = std::mem::take(&mut augmented[column]);
        let inverse = rust_par2::gf::inv(cell(&pivot_row, column));
        for value in pivot_row.as_chunks_mut::<2>().0 {
            *value = rust_par2::gf::mul(u16::from_le_bytes(*value), inverse).to_le_bytes();
        }
        for (row, values) in augmented.iter_mut().enumerate() {
            if row == column {
                continue;
            }
            let factor = cell(values, column);
            if factor != 0 {
                gf_mul_add(values, &pivot_row, factor);
            }
        }
        augmented[column] = pivot_row;
    }
    let mut inverse = rust_par2::matrix::GfMatrix::zeros(size, size);
    for (row, values) in augmented.iter().enumerate() {
        for column in 0..size {
            inverse.set(row, column, cell(values, size + column));
        }
    }
    Ok(inverse)
}

fn gf_mul_add(dst: &mut [u8], src: &[u8], coeff: u16) {
    #[cfg(target_arch = "x86_64")]
    rust_par2::gf_simd_public::mul_add_buffer(dst, src, coeff);
    #[cfg(not(target_arch = "x86_64"))]
    match coeff {
        0 => {}
        1 => rust_par2::gf_simd_public::xor_buffers(dst, src),
        _ => risuko_util::gf16::mul_add(dst, src, &gf_tables(coeff)),
    }
}

#[cfg(any(test, not(target_arch = "x86_64")))]
fn gf_tables(coeff: u16) -> [[u8; 16]; 8] {
    let t = rust_par2::gf_simd::GfMulTables::new(coeff);
    [
        t.lo_lo, t.lo_hi, t.hi_lo, t.hi_hi, t.ulo_lo, t.ulo_hi, t.uhi_lo, t.uhi_hi,
    ]
}

fn gf_mul_add_tiled_parallel(
    destinations: &mut [Vec<u8>],
    sources: &[&[u8]],
    coeffs: &[Vec<u16>],
    cancel: Option<&CancellationToken>,
) -> Result<(), Par2Error> {
    const MAX_TILE_BYTES: usize = 256 * 1024;
    let slice_size = destinations.first().map_or(0, Vec::len);
    if slice_size == 0 || destinations.is_empty() || sources.is_empty() {
        return Ok(());
    }
    let workers = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .clamp(1, 8);
    let total_work = destinations
        .len()
        .saturating_mul(sources.len())
        .saturating_mul(slice_size);
    let raw_tile = if workers > 1 && total_work >= 256 * 1024 {
        slice_size
            .div_ceil(workers)
            .clamp(16 * 1024, MAX_TILE_BYTES)
    } else {
        MAX_TILE_BYTES
    };
    let tile_bytes = ((raw_tile + 1) & !1).max(2);
    let num_tiles = slice_size.div_ceil(tile_bytes);
    let mut tiles: Vec<(usize, Vec<&mut [u8]>)> = (0..num_tiles)
        .map(|tile| (tile * tile_bytes, Vec::with_capacity(destinations.len())))
        .collect();
    for dst in destinations.iter_mut() {
        for (tile, chunk) in dst.chunks_mut(tile_bytes).enumerate() {
            tiles[tile].1.push(chunk);
        }
    }

    const CANCEL_CHECK_BYTES: usize = 1024 * 1024;
    let process_tile =
        |(offset, mut dst_chunks): (usize, Vec<&mut [u8]>)| -> Result<(), Par2Error> {
            for (row, dst_chunk) in dst_chunks.iter_mut().enumerate() {
                check_cancel(cancel)?;
                let len = dst_chunk.len();
                let row_coeffs = &coeffs[row];
                let mut work_since_check = 0usize;
                for (col, src) in sources.iter().enumerate() {
                    let coeff = row_coeffs[col];
                    if coeff != 0 {
                        if work_since_check >= CANCEL_CHECK_BYTES {
                            check_cancel(cancel)?;
                            work_since_check = 0;
                        }
                        gf_mul_add(dst_chunk, &src[offset..offset + len], coeff);
                        work_since_check = work_since_check.saturating_add(len);
                    }
                }
            }
            Ok(())
        };

    if workers == 1 || num_tiles == 1 || total_work < 256 * 1024 {
        for tile in tiles {
            process_tile(tile)?;
        }
        return Ok(());
    }

    let queue = Mutex::new(tiles.into_iter());
    let thread_count = workers.min(num_tiles);
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(thread_count);
        let mut spawn_err: Option<io::Error> = None;
        for _ in 0..thread_count {
            let queue = &queue;
            let process_tile = &process_tile;
            match std::thread::Builder::new().spawn_scoped(
                scope,
                move || -> Result<(), Par2Error> {
                    loop {
                        let next = queue
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .next();
                        let Some(tile) = next else {
                            break;
                        };
                        process_tile(tile)?;
                    }
                    Ok(())
                },
            ) {
                Ok(handle) => handles.push(handle),
                Err(err) => {
                    let mut guard = queue
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    for _ in &mut *guard {}
                    drop(guard);
                    spawn_err = Some(err);
                    break;
                }
            }
        }
        let mut first_err: Option<Par2Error> = None;
        for handle in handles {
            match handle.join() {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
                Err(_) => {
                    if first_err.is_none() {
                        first_err = Some(Par2Error::Repair("PAR2 repair worker panicked".into()));
                    }
                }
            }
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        if let Some(err) = spawn_err {
            return Err(Par2Error::Io(err));
        }
        Ok(())
    })
}

type RecoveryIndex = BTreeMap<u32, (usize, u64)>;

fn index_recovery_packets(
    dir: &Path,
    set_id: &[u8; 16],
    slice_size: u64,
    cancel: Option<&CancellationToken>,
) -> Result<(Vec<PathBuf>, RecoveryIndex), Par2Error> {
    let mut paths = fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("par2"))
        })
        .collect::<Vec<_>>();
    paths.sort();
    let mut index = RecoveryIndex::new();
    let mut header = [0u8; PAR2_HEADER_BYTES as usize];
    for (path_index, path) in paths.iter().enumerate() {
        check_cancel(cancel)?;
        let raw_file = fs::File::open(path)?;
        let file_size = raw_file.metadata()?.len();
        let mut reader = BufReader::with_capacity(PAR2_INDEX_BUFFER_BYTES, raw_file);
        let mut position = 0u64;
        let mut cursor = 0u64;
        while file_size.saturating_sub(position) >= PAR2_HEADER_BYTES {
            check_cancel(cancel)?;
            if position != cursor {
                let delta = position as i128 - cursor as i128;
                if let Ok(rel) = i64::try_from(delta) {
                    reader.seek_relative(rel)?;
                } else {
                    reader.seek(SeekFrom::Start(position))?;
                }
                cursor = position;
            }
            if reader.read_exact(&mut header).is_err() {
                break;
            }
            cursor = cursor.saturating_add(PAR2_HEADER_BYTES);
            if &header[..8] != PAR2_MAGIC {
                position = position.saturating_add(4);
                continue;
            }
            let packet_length = u64::from_le_bytes(header[8..16].try_into().unwrap());
            if packet_length < PAR2_HEADER_BYTES || packet_length % 4 != 0 {
                position = position.saturating_add(4);
                continue;
            }
            if header[32..48] != *set_id || &header[48..64] != b"PAR 2.0\0RecvSlic" {
                position = position.saturating_add(packet_length);
                continue;
            }
            let body_length = packet_length - PAR2_HEADER_BYTES;
            let expected_body = 4u64.saturating_add(slice_size);
            if body_length >= expected_body && expected_body <= usize::MAX as u64 {
                let mut exponent = [0u8; 4];
                reader.read_exact(&mut exponent)?;
                cursor = cursor.saturating_add(4);
                index
                    .entry(u32::from_le_bytes(exponent))
                    .or_insert((path_index, position + PAR2_HEADER_BYTES + 4));
            }
            position = position.saturating_add(packet_length);
        }
    }
    Ok((paths, index))
}

fn load_recovery_blocks_with_cancel(
    dir: &Path,
    set_id: &[u8; 16],
    slice_size: u64,
    wanted: usize,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<rust_par2::recovery::RecoveryBlock>, Par2Error> {
    let (paths, index) = index_recovery_packets(dir, set_id, slice_size, cancel)?;
    let mut chosen = index
        .into_iter()
        .take(wanted)
        .map(|(exponent, (path_index, offset))| (path_index, offset, exponent))
        .collect::<Vec<_>>();
    chosen.sort_unstable();
    let mut blocks = Vec::with_capacity(chosen.len());
    let mut open: Option<(usize, fs::File)> = None;
    for (path_index, offset, exponent) in chosen {
        check_cancel(cancel)?;
        if open.as_ref().map(|(index, _)| *index) != Some(path_index) {
            open = Some((path_index, fs::File::open(&paths[path_index])?));
        }
        let Some((_, file)) = open.as_mut() else {
            continue;
        };
        file.seek(SeekFrom::Start(offset))?;
        let mut data = vec![0u8; slice_size as usize];
        read_exact_with_cancel(file, &mut data, cancel)?;
        blocks.push(rust_par2::recovery::RecoveryBlock { exponent, data });
    }
    blocks.sort_by_key(|block| block.exponent);
    Ok(blocks)
}

fn read_exact_with_cancel(
    file: &mut fs::File,
    buffer: &mut [u8],
    cancel: Option<&CancellationToken>,
) -> Result<(), Par2Error> {
    let mut offset = 0;
    while offset < buffer.len() {
        check_cancel(cancel)?;
        let read = file.read(&mut buffer[offset..])?;
        if read == 0 {
            return Err(Par2Error::Io(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "short PAR2 recovery packet",
            )));
        }
        offset += read;
    }
    Ok(())
}

struct CancellableBlockMap {
    files: Vec<CancellableBlockFile>,
    total_blocks: u32,
}

struct CancellableBlockFile {
    filename: String,
    file_size: u64,
    block_count: u32,
    start_block: u32,
}

impl CancellableBlockMap {
    fn new(file_set: &rust_par2::Par2FileSet) -> Self {
        let ordered = if file_set.file_order.is_empty() {
            let mut files = file_set.files.values().collect::<Vec<_>>();
            files.sort_by_key(|file| file.file_id);
            files
        } else {
            file_set
                .file_order
                .iter()
                .filter_map(|id| file_set.files.get(id))
                .collect::<Vec<_>>()
        };
        let mut start_block = 0u32;
        let mut files = Vec::with_capacity(ordered.len());
        for file in ordered {
            let block_count = blocks_for_size(file.size, file_set.slice_size);
            files.push(CancellableBlockFile {
                filename: file.filename.clone(),
                file_size: file.size,
                block_count,
                start_block,
            });
            start_block = start_block.saturating_add(block_count);
        }
        Self {
            files,
            total_blocks: start_block,
        }
    }

    fn global_to_file(&self, global_index: usize, slice_size: usize) -> (String, usize, usize) {
        let global = global_index as u32;
        for file in &self.files {
            if global >= file.start_block && global < file.start_block + file.block_count {
                let local = (global - file.start_block) as usize;
                let offset = local * slice_size;
                let remaining = file.file_size as usize - offset;
                return (file.filename.clone(), offset, remaining.min(slice_size));
            }
        }
        panic!("global PAR2 block index {global_index} is out of range");
    }
}

fn cancellable_damaged_indices(
    verification: &rust_par2::VerifyResult,
    block_map: &CancellableBlockMap,
) -> Vec<usize> {
    let mut indices = Vec::new();
    for damaged in &verification.damaged {
        if let Some(file) = block_map
            .files
            .iter()
            .find(|file| file.filename == damaged.filename)
        {
            if damaged.damaged_block_indices.is_empty() {
                indices.extend(
                    (file.start_block..file.start_block + file.block_count)
                        .map(|index| index as usize),
                );
            } else {
                indices.extend(damaged.damaged_block_indices.iter().filter_map(|&index| {
                    (index < file.block_count).then_some((file.start_block + index) as usize)
                }));
            }
        }
    }
    for missing in &verification.missing {
        if let Some(file) = block_map
            .files
            .iter()
            .find(|file| file.filename == missing.filename)
        {
            indices.extend(
                (file.start_block..file.start_block + file.block_count).map(|index| index as usize),
            );
        }
    }
    indices.sort_unstable();
    indices.dedup();
    indices
}

fn read_source_block_into_with_cancel(
    dir: &Path,
    in_place: &HashMap<String, PathBuf>,
    block_map: &CancellableBlockMap,
    global_index: usize,
    slice_size: usize,
    file_handles: &mut HashMap<String, fs::File>,
    buffer: &mut [u8],
    cancel: Option<&CancellationToken>,
) -> Result<(), Par2Error> {
    let (filename, offset, _) = block_map.global_to_file(global_index, slice_size);
    let handle = match file_handles.entry(filename.clone()) {
        std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
        std::collections::hash_map::Entry::Vacant(entry) => {
            entry.insert(fs::File::open(member_path(dir, in_place, &filename))?)
        }
    };
    handle.seek(SeekFrom::Start(offset as u64))?;
    let mut read_total = 0;
    while read_total < slice_size {
        check_cancel(cancel)?;
        match handle.read(&mut buffer[read_total..slice_size])? {
            0 => break,
            read => read_total += read,
        }
    }
    if read_total < slice_size {
        buffer[read_total..slice_size].fill(0);
    }
    Ok(())
}

fn check_active_time(request: &Par2RepairRequest) -> Result<(), Par2Error> {
    let repair_elapsed = request
        .active_started_at
        .map(|started| started.elapsed())
        .unwrap_or_default();
    let active_elapsed = request
        .active_elapsed_before_repair
        .unwrap_or_default()
        .checked_add(repair_elapsed)
        .unwrap_or(Duration::MAX);
    if active_elapsed.as_secs() > request.limits.max_active_seconds {
        return Err(Par2Error::Limits(
            "PAR2 repair exceeded the active-time limit".into(),
        ));
    }
    Ok(())
}

pub fn platform_limits() -> ArchiveLimits {
    if cfg!(target_os = "android") {
        ArchiveLimits::android_defaults()
    } else {
        ArchiveLimits::desktop_defaults()
    }
}

fn repair_memory_limit() -> u64 {
    if cfg!(target_os = "android") {
        128 * 1024 * 1024
    } else {
        512 * 1024 * 1024
    }
}

fn metadata_memory_limit() -> u64 {
    if cfg!(target_os = "android") {
        16 * 1024 * 1024
    } else {
        64 * 1024 * 1024
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct ParityStats {
    bytes: u64,
    packets: u64,
    recovery_blocks: u64,
}

#[derive(Debug, Clone, Copy, Default)]
struct ParityFileStats {
    recovery_set_id: [u8; 16],
    packets: u64,
    recovery_blocks: u64,
    metadata_bytes: u64,
    source_file_descriptors: u64,
    source_blocks: u64,
}

#[derive(Debug, Clone)]
struct ValidatedParityFile {
    path: PathBuf,
    set_id: [u8; 16],
    stats: ParityStats,
}

#[derive(Debug, Clone)]
struct ValidatedParityFiles {
    total: ParityStats,
    files: Vec<ValidatedParityFile>,
}

#[derive(Debug, Clone, Copy)]
struct SourceStats {
    bytes: u64,
}

fn validate_task_budget(
    request: &Par2RepairRequest,
    source: SourceStats,
    parity: ParityStats,
) -> Result<(), Par2Error> {
    let total_entries = (request.data_files.len() as u64)
        .checked_add(request.parity_files.len() as u64)
        .ok_or_else(|| Par2Error::Limits("PAR2 entry count overflowed".into()))?;
    if total_entries > request.limits.max_entries {
        return Err(Par2Error::Limits("too many data and PAR2 files".into()));
    }
    if parity.packets > MAX_PAR2_PACKET_COUNT {
        return Err(Par2Error::Limits("too many PAR2 packets".into()));
    }
    if parity.recovery_blocks > u64::from(MAX_PAR2_RECOVERY_BLOCKS) {
        return Err(Par2Error::Limits(
            "PAR2 recovery set has too many blocks for in-process repair".into(),
        ));
    }
    if parity.bytes > MAX_PAR2_INPUT_BYTES {
        return Err(Par2Error::Limits("parity input is too large".into()));
    }
    let total_bytes = source
        .bytes
        .checked_add(parity.bytes)
        .ok_or_else(|| Par2Error::Limits("PAR2 task size overflowed".into()))?;
    if total_bytes > request.limits.max_expanded_bytes {
        return Err(Par2Error::Limits(
            "data and PAR2 files exceed the task-wide limit".into(),
        ));
    }
    Ok(())
}

struct StageTempDir(PathBuf);

impl StageTempDir {
    fn create_in(parent: &Path, prefix: &str) -> io::Result<Self> {
        for _ in 0..16 {
            let suffix = risuko_util::format_uuid_v4_simple(rand::random());
            let dir = parent.join(format!("{prefix}{suffix}"));
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not create unique staging directory",
        ))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for StageTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct TempProbeFile(PathBuf);

impl Drop for TempProbeFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn hard_links_work(dir: &Path) -> bool {
    let source = (0..16).find_map(|_| {
        let suffix = risuko_util::format_uuid_v4_simple(rand::random());
        let path = dir.join(format!(".risuko-par2-link-{suffix}"));
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .ok()
            .map(|_| TempProbeFile(path))
    });
    let Some(source) = source else {
        return false;
    };
    for _ in 0..16 {
        let suffix = risuko_util::format_uuid_v4_simple(rand::random());
        let dest = dir.join(format!(".risuko-par2-link-{suffix}"));
        match fs::hard_link(&source.0, &dest) {
            Ok(()) => {
                let _ = fs::remove_file(&dest);
                return true;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => return false,
        }
    }
    false
}

fn staging_write_bytes(
    links_work: bool,
    linked_bytes: u64,
    copied_bytes: u64,
) -> Result<u64, Par2Error> {
    if links_work {
        return Ok(copied_bytes);
    }
    copied_bytes
        .checked_add(linked_bytes)
        .ok_or_else(|| Par2Error::Limits("PAR2 staging size overflowed".into()))
}

fn ensure_staging_space(
    request: &Par2RepairRequest,
    source_bytes: u64,
    parity_bytes: u64,
    available_space: &dyn Fn(&Path) -> io::Result<u64>,
) -> Result<(), Par2Error> {
    let staging_bytes = source_bytes
        .checked_add(parity_bytes)
        .ok_or_else(|| Par2Error::Limits("PAR2 staging size overflowed".into()))?;
    let required = staging_bytes
        .checked_add(request.limits.free_space_reserve_bytes)
        .ok_or_else(|| Par2Error::Limits("PAR2 staging reserve overflowed".into()))?;
    let available = available_space(&request.destination)?;
    if available < required {
        return Err(Par2Error::Limits(
            "insufficient free space for PAR2 staging and reserve".into(),
        ));
    }
    Ok(())
}

fn validate_verification_resources(file_set: &rust_par2::Par2FileSet) -> Result<(), Par2Error> {
    let workers = std::thread::available_parallelism()
        .map(|count| count.get() as u64)
        .unwrap_or(1);
    let per_worker = file_set
        .slice_size
        .checked_add(VERIFY_HASH_BUFFER_BYTES.saturating_mul(2))
        .ok_or_else(|| Par2Error::Limits("PAR2 verification memory overflowed".into()))?;
    let working_set = workers
        .checked_mul(per_worker)
        .ok_or_else(|| Par2Error::Limits("PAR2 verification memory overflowed".into()))?;
    if working_set > repair_memory_limit() {
        return Err(Par2Error::Limits(
            "PAR2 verification would exceed the in-process memory limit".into(),
        ));
    }
    Ok(())
}

fn validate_repair_resources(
    verification: &rust_par2::VerifyResult,
    file_set: &rust_par2::Par2FileSet,
) -> Result<(), Par2Error> {
    let needed = verification.blocks_needed();
    let available = verification.recovery_blocks_available;
    if needed > MAX_PAR2_REPAIR_BLOCKS || available > MAX_PAR2_RECOVERY_BLOCKS {
        return Err(Par2Error::Limits(
            "PAR2 recovery set has too many blocks for in-process repair".into(),
        ));
    }
    let needed = u64::from(needed);
    let slice_size = file_set.slice_size;
    let matrix_cells = needed
        .checked_mul(needed)
        .ok_or_else(|| Par2Error::Limits("PAR2 repair matrix size overflowed".into()))?;
    let matrix_bytes = matrix_cells
        .checked_mul(PAR2_REPAIR_MATRIX_BYTES_PER_CELL)
        .ok_or_else(|| Par2Error::Limits("PAR2 repair matrix memory overflowed".into()))?;
    let recovery_bytes = needed
        .checked_mul(slice_size)
        .ok_or_else(|| Par2Error::Limits("PAR2 recovery memory calculation overflowed".into()))?;
    let repair_buffers = needed
        .checked_mul(slice_size)
        .and_then(|bytes| bytes.checked_mul(2))
        .ok_or_else(|| Par2Error::Limits("PAR2 repair buffer calculation overflowed".into()))?;
    let parallelism = std::thread::available_parallelism()
        .map(|count| count.get() as u64)
        .unwrap_or(1);
    let verification_buffers = parallelism
        .checked_mul(2)
        .and_then(|workers| workers.checked_add(PAR2_REPAIR_BATCH_BLOCKS))
        .and_then(|blocks| blocks.checked_mul(slice_size))
        .ok_or_else(|| {
            Par2Error::Limits("PAR2 verification buffer calculation overflowed".into())
        })?;
    let working_set = recovery_bytes
        .checked_add(repair_buffers)
        .and_then(|bytes| bytes.checked_add(matrix_bytes))
        .and_then(|bytes| bytes.checked_add(verification_buffers))
        .ok_or_else(|| Par2Error::Limits("PAR2 repair memory calculation overflowed".into()))?;
    if working_set > repair_memory_limit() {
        return Err(Par2Error::Limits(
            "PAR2 repair would exceed the in-process memory limit".into(),
        ));
    }
    Ok(())
}

fn validate_input_files(
    inputs: &[Par2InputFile],
    limits: ArchiveLimits,
) -> Result<HashMap<String, &Par2InputFile>, Par2Error> {
    let mut by_name = HashMap::new();
    let mut portable_names = HashSet::new();
    for input in inputs {
        validate_simple_filename(&input.manifest_name)?;
        if !portable_names.insert(portable_filename_key(&input.manifest_name)) {
            return Err(Par2Error::UnusableNames(format!(
                "NZB output name {} collides on case-insensitive filesystems",
                input.manifest_name
            )));
        }
        if input
            .expected_size
            .is_some_and(|size| size > limits.max_entry_bytes)
        {
            return Err(Par2Error::Limits(format!(
                "{} exceeds the per-file limit",
                input.manifest_name
            )));
        }
        ensure_regular_file(&input.source_path)?;
        if fs::metadata(&input.source_path)?.len() > limits.max_entry_bytes {
            return Err(Par2Error::Limits(format!(
                "{} exceeds the per-file limit",
                input.manifest_name
            )));
        }
        if by_name.insert(input.manifest_name.clone(), input).is_some() {
            return Err(Par2Error::UnusableNames(format!(
                "duplicate NZB output name {}",
                input.manifest_name
            )));
        }
    }
    if by_name.is_empty() {
        return Err(Par2Error::Malformed("no data files were supplied".into()));
    }
    Ok(by_name)
}

fn validate_parity_files(paths: &[PathBuf]) -> Result<ValidatedParityFiles, Par2Error> {
    let mut bytes = 0u64;
    let mut packets = 0u64;
    let mut recovery_blocks = 0u64;
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        ensure_regular_file(path)?;
        let size = fs::metadata(path)?.len();
        if size > MAX_PAR2_FILE_BYTES {
            return Err(Par2Error::Limits(format!(
                "{} exceeds the per-file parity limit",
                path.display()
            )));
        }
        bytes = bytes
            .checked_add(size)
            .ok_or_else(|| Par2Error::Limits("parity byte count overflowed".into()))?;
        let stats = validate_par2_packets(path)?;
        packets = packets
            .checked_add(stats.packets)
            .ok_or_else(|| Par2Error::Limits("PAR2 packet count overflowed".into()))?;
        recovery_blocks = recovery_blocks
            .checked_add(stats.recovery_blocks)
            .ok_or_else(|| Par2Error::Limits("PAR2 recovery block count overflowed".into()))?;
        files.push(ValidatedParityFile {
            path: path.clone(),
            set_id: stats.recovery_set_id,
            stats: ParityStats {
                bytes: size,
                packets: stats.packets,
                recovery_blocks: stats.recovery_blocks,
            },
        });
    }
    if bytes > MAX_PAR2_INPUT_BYTES {
        return Err(Par2Error::Limits("parity input is too large".into()));
    }
    if packets > MAX_PAR2_PACKET_COUNT {
        return Err(Par2Error::Limits("too many PAR2 packets".into()));
    }
    if recovery_blocks > u64::from(MAX_PAR2_RECOVERY_BLOCKS) {
        return Err(Par2Error::Limits(
            "PAR2 recovery set has too many blocks for in-process repair".into(),
        ));
    }
    Ok(ValidatedParityFiles {
        total: ParityStats {
            bytes,
            packets,
            recovery_blocks,
        },
        files,
    })
}

fn validate_par2_packets(path: &Path) -> Result<ParityFileStats, Par2Error> {
    let file_size = fs::metadata(path)?.len();
    if file_size < PAR2_HEADER_BYTES {
        return Err(Par2Error::Malformed(format!(
            "{} is smaller than one PAR2 packet",
            path.display()
        )));
    }
    let mut reader = BufReader::with_capacity(256 * 1024, fs::File::open(path)?);
    let mut position = 0u64;
    let mut stats = ParityFileStats::default();
    let mut recovery_set_id = None;
    let mut buffer = vec![0u8; SPARSE_COPY_BUFFER_BYTES];
    while position < file_size {
        if file_size - position < PAR2_HEADER_BYTES {
            return Err(Par2Error::Malformed(format!(
                "{} ends in a truncated packet header",
                path.display()
            )));
        }
        let mut magic = [0u8; 8];
        reader.read_exact(&mut magic)?;
        let mut length_bytes = [0u8; 8];
        reader.read_exact(&mut length_bytes)?;
        let packet_len = u64::from_le_bytes(length_bytes);
        if magic != *PAR2_MAGIC
            || packet_len < PAR2_HEADER_BYTES
            || packet_len % 4 != 0
            || packet_len > file_size - position
            || packet_len > MAX_PAR2_SLICE_BYTES + PAR2_HEADER_BYTES
        {
            return Err(Par2Error::Malformed(format!(
                "{} contains an invalid PAR2 packet length",
                path.display()
            )));
        }
        let mut expected_md5 = [0u8; 16];
        reader.read_exact(&mut expected_md5)?;
        let mut hasher = Md5::new();
        let mut packet_prefix = [0u8; 32];
        reader.read_exact(&mut packet_prefix)?;
        hasher.update(packet_prefix);
        let packet_set_id: [u8; 16] = packet_prefix[..16]
            .try_into()
            .map_err(|_| Par2Error::Malformed("invalid PAR2 recovery set id".into()))?;
        if let Some(expected) = recovery_set_id {
            if expected != packet_set_id {
                return Err(Par2Error::Malformed(format!(
                    "{} mixes PAR2 recovery set IDs",
                    path.display()
                )));
            }
        } else {
            recovery_set_id = Some(packet_set_id);
            stats.recovery_set_id = packet_set_id;
        }
        let packet_type: [u8; 16] = packet_prefix[16..]
            .try_into()
            .map_err(|_| Par2Error::Malformed("invalid PAR2 packet type".into()))?;
        let body_len = packet_len - PAR2_HEADER_BYTES;
        let mut remaining = body_len;

        if packet_type == *PAR2_TYPE_RECOVERY {
            if body_len < 4 {
                return Err(Par2Error::Malformed(format!(
                    "{} contains a truncated PAR2 recovery packet",
                    path.display()
                )));
            }
            stats.recovery_blocks = stats
                .recovery_blocks
                .checked_add(1)
                .ok_or_else(|| Par2Error::Limits("PAR2 recovery block count overflowed".into()))?;
        } else {
            if packet_len > MAX_PAR2_METADATA_PACKET_BYTES {
                return Err(Par2Error::Limits(format!(
                    "{} contains an oversized PAR2 metadata packet",
                    path.display()
                )));
            }
            stats.metadata_bytes = stats
                .metadata_bytes
                .checked_add(packet_len)
                .ok_or_else(|| Par2Error::Limits("PAR2 metadata byte count overflowed".into()))?;
            if stats.metadata_bytes > metadata_memory_limit() {
                return Err(Par2Error::Limits(format!(
                    "{} contains too much PAR2 metadata",
                    path.display()
                )));
            }
            if packet_type == *PAR2_TYPE_FILE_DESC {
                if body_len < 56 {
                    return Err(Par2Error::Malformed(format!(
                        "{} contains a truncated PAR2 file description",
                        path.display()
                    )));
                }
                stats.source_file_descriptors = stats
                    .source_file_descriptors
                    .checked_add(1)
                    .ok_or_else(|| Par2Error::Limits("PAR2 source file count overflowed".into()))?;
                if stats.source_file_descriptors > MAX_PAR2_SOURCE_FILES {
                    return Err(Par2Error::Limits(
                        "PAR2 source set has too many files for in-process repair".into(),
                    ));
                }
            } else if packet_type == *PAR2_TYPE_IFSC {
                if body_len < 16 || !(body_len - 16).is_multiple_of(20) {
                    return Err(Par2Error::Malformed(format!(
                        "{} contains malformed PAR2 slice checksums",
                        path.display()
                    )));
                }
                let slices = (body_len - 16) / 20;
                stats.source_blocks = stats.source_blocks.checked_add(slices).ok_or_else(|| {
                    Par2Error::Limits("PAR2 source block count overflowed".into())
                })?;
                if stats.source_blocks > MAX_PAR2_SOURCE_BLOCKS {
                    return Err(Par2Error::Limits(
                        "PAR2 source set has too many blocks for in-process repair".into(),
                    ));
                }
            } else if packet_type == *PAR2_TYPE_MAIN {
                if body_len < 12 {
                    return Err(Par2Error::Malformed(format!(
                        "{} contains a truncated PAR2 main packet",
                        path.display()
                    )));
                }
                let mut main_prefix = [0u8; 12];
                reader.read_exact(&mut main_prefix)?;
                hasher.update(main_prefix);
                remaining -= main_prefix.len() as u64;
                let source_files =
                    u64::from(u32::from_le_bytes(main_prefix[8..].try_into().unwrap()));
                let expected_body = 12u64
                    .checked_add(source_files.checked_mul(16).ok_or_else(|| {
                        Par2Error::Limits("PAR2 main packet file order overflowed".into())
                    })?)
                    .ok_or_else(|| Par2Error::Limits("PAR2 main packet size overflowed".into()))?;
                if source_files > MAX_PAR2_SOURCE_FILES || body_len != expected_body {
                    return Err(Par2Error::Malformed(format!(
                        "{} contains an invalid PAR2 main packet file order",
                        path.display()
                    )));
                }
            }
        }
        while remaining > 0 {
            let count = remaining.min(buffer.len() as u64) as usize;
            reader.read_exact(&mut buffer[..count])?;
            hasher.update(&buffer[..count]);
            remaining -= count as u64;
        }
        let actual_md5: [u8; 16] = hasher.finalize().into();
        if actual_md5 != expected_md5 {
            return Err(Par2Error::Malformed(format!(
                "{} contains a PAR2 packet with an invalid MD5",
                path.display()
            )));
        }
        position += packet_len;
        stats.packets += 1;
        if stats.packets > MAX_PAR2_PACKET_COUNT {
            return Err(Par2Error::Limits("too many PAR2 packets".into()));
        }
    }
    Ok(stats)
}

fn parse_index(
    parity_files: &[ValidatedParityFile],
    data_by_name: &HashMap<String, &Par2InputFile>,
    required_incomplete_names: &BTreeSet<String>,
    limits: ArchiveLimits,
) -> Result<(rust_par2::Par2FileSet, SourceStats), Par2Error> {
    let mut errors = Vec::new();
    for parity_file in parity_files {
        match rust_par2::parse(&parity_file.path) {
            Ok(file_set) => {
                if file_set.files.is_empty() {
                    errors.push(format!(
                        "{} has no source files",
                        parity_file.path.display()
                    ));
                    continue;
                }
                match validate_file_set(&file_set, data_by_name, limits).and_then(|source| {
                    validate_incomplete_coverage(&file_set, required_incomplete_names)?;
                    Ok(source)
                }) {
                    Ok(source) => return Ok((file_set, source)),
                    Err(
                        error
                        @ (Par2Error::UnsafePath(_) | Par2Error::Limits(_) | Par2Error::Io(_)),
                    ) => {
                        return Err(error);
                    }
                    Err(error) => errors.push(format!("{}: {error}", parity_file.path.display())),
                }
            }
            Err(error) => errors.push(format!("{}: {error}", parity_file.path.display())),
        }
    }
    Err(Par2Error::Malformed(if errors.is_empty() {
        "no PAR2 index file was found".into()
    } else {
        errors.join("; ")
    }))
}

fn validate_incomplete_coverage(
    file_set: &rust_par2::Par2FileSet,
    required_incomplete_names: &BTreeSet<String>,
) -> Result<(), Par2Error> {
    if required_incomplete_names.is_empty() {
        return Ok(());
    }
    let covered = file_set_names(file_set)?;
    let uncovered = required_incomplete_names
        .iter()
        .filter(|name| !covered.contains(*name))
        .cloned()
        .collect::<Vec<_>>();
    if uncovered.is_empty() {
        Ok(())
    } else {
        Err(Par2Error::Repair(format!(
            "no complete PAR2 recovery set covers incomplete files {}",
            uncovered.join(", ")
        )))
    }
}

fn validate_file_set(
    file_set: &rust_par2::Par2FileSet,
    data_by_name: &HashMap<String, &Par2InputFile>,
    limits: ArchiveLimits,
) -> Result<SourceStats, Par2Error> {
    if file_set.slice_size == 0
        || file_set.slice_size > MAX_PAR2_SLICE_BYTES
        || !file_set.slice_size.is_multiple_of(2)
    {
        return Err(Par2Error::Limits("invalid PAR2 slice size".into()));
    }
    if file_set.files.len() as u64 > limits.max_entries {
        return Err(Par2Error::Limits("too many PAR2 source files".into()));
    }
    if file_set.files.len() as u64 > MAX_PAR2_SOURCE_FILES {
        return Err(Par2Error::Limits(
            "PAR2 source set has too many files for in-process repair".into(),
        ));
    }
    let ordered_ids: HashSet<_> = file_set.file_order.iter().collect();
    if file_set.file_order.len() != file_set.files.len()
        || ordered_ids.len() != file_set.files.len()
        || file_set
            .file_order
            .iter()
            .any(|id| !file_set.files.contains_key(id))
    {
        return Err(Par2Error::Malformed("incomplete PAR2 file order".into()));
    }
    let mut names = HashSet::new();
    let mut portable_names = HashSet::new();
    let mut declared_bytes = 0u64;
    let mut source_blocks = 0u64;
    for file in file_set.files.values() {
        validate_simple_filename(&file.filename)?;
        validate_rust_par2_addressability(file.size, file_set.slice_size, usize::MAX as u64)?;
        if !portable_names.insert(portable_filename_key(&file.filename)) {
            return Err(Par2Error::Malformed(format!(
                "PAR2 source filename {} collides on case-insensitive filesystems",
                file.filename
            )));
        }
        let Some(input) = data_by_name.get(&file.filename) else {
            return Err(Par2Error::Malformed(format!(
                "PAR2 source file {} is not an NZB output",
                file.filename
            )));
        };
        if input.expected_size.is_some_and(|size| size != file.size) {
            return Err(Par2Error::Malformed(format!(
                "PAR2 size does not match yEnc size for {}",
                file.filename
            )));
        }
        if file.size > limits.max_entry_bytes {
            return Err(Par2Error::Limits(format!(
                "{} exceeds the per-file limit",
                file.filename
            )));
        }
        if file.size
            > input
                .listed_bytes
                .saturating_mul(limits.max_compression_ratio)
        {
            return Err(Par2Error::Limits(format!(
                "{} declares more data than its articles carry at the {}:1 ratio limit",
                file.filename, limits.max_compression_ratio
            )));
        }
        let expected_slices = file.size.div_ceil(file_set.slice_size);
        if file.slices.len() as u64 != expected_slices {
            return Err(Par2Error::Malformed(format!(
                "PAR2 slice metadata is incomplete for {}",
                file.filename
            )));
        }
        let source_len = fs::metadata(&input.source_path)?.len();
        if source_len > file.size {
            return Err(Par2Error::Limits(format!(
                "{} is larger than its PAR2 source size",
                input.manifest_name
            )));
        }
        declared_bytes = declared_bytes
            .checked_add(file.size)
            .ok_or_else(|| Par2Error::Limits("PAR2 source size overflowed".into()))?;
        if !names.insert(file.filename.as_str()) {
            return Err(Par2Error::Malformed(format!(
                "duplicate PAR2 source filename {}",
                file.filename
            )));
        }
        source_blocks = source_blocks
            .checked_add(expected_slices)
            .ok_or_else(|| Par2Error::Limits("PAR2 source block count overflowed".into()))?;
    }
    if source_blocks > MAX_PAR2_SOURCE_BLOCKS {
        return Err(Par2Error::Limits(
            "PAR2 source set has too many blocks for in-process repair".into(),
        ));
    }
    Ok(SourceStats {
        bytes: declared_bytes,
    })
}

fn file_set_names(file_set: &rust_par2::Par2FileSet) -> Result<BTreeSet<String>, Par2Error> {
    let mut names = BTreeSet::new();
    let mut portable_names = HashSet::new();
    for file in file_set.files.values() {
        validate_simple_filename(&file.filename)?;
        if !portable_names.insert(portable_filename_key(&file.filename)) {
            return Err(Par2Error::Malformed(format!(
                "PAR2 source filename {} collides on case-insensitive filesystems",
                file.filename
            )));
        }
        names.insert(file.filename.clone());
    }
    Ok(names)
}

fn portable_filename_key(name: &str) -> String {
    name.to_lowercase()
}

fn validate_rust_par2_addressability(
    file_size: u64,
    slice_size: u64,
    max_usize: u64,
) -> Result<(), Par2Error> {
    if file_size > max_usize || slice_size > max_usize {
        return Err(Par2Error::Limits(
            "PAR2 source size exceeds this platform's addressable range".into(),
        ));
    }
    Ok(())
}

fn validate_simple_filename(name: &str) -> Result<(), Par2Error> {
    validate_member_path(name).map_err(|_| Par2Error::UnsafePath(name.to_string()))?;
    let mut components = Path::new(name).components();
    if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
        return Err(Par2Error::UnsafePath(name.to_string()));
    }
    Ok(())
}

fn ensure_regular_file(path: &Path) -> Result<(), Par2Error> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(Par2Error::UnsafePath(path.display().to_string()));
    }
    Ok(())
}

fn stage_parity_files(
    stage: &Path,
    parity_files: &[PathBuf],
    cancel: Option<&CancellationToken>,
    sync: bool,
) -> Result<(), Par2Error> {
    for (index, source) in parity_files.iter().enumerate() {
        check_cancel(cancel)?;
        let destination = stage.join(format!("parity-{index:05}.par2"));
        link_or_copy_sync(source, &destination, cancel, sync)?;
    }
    Ok(())
}

fn stage_intact_files(
    stage: &Path,
    file_set: &rust_par2::Par2FileSet,
    data_by_name: &HashMap<String, &Par2InputFile>,
    names: &BTreeSet<String>,
    cancel: Option<&CancellationToken>,
) -> Result<(), Par2Error> {
    for name in names {
        check_cancel(cancel)?;
        let input = data_by_name
            .get(name)
            .ok_or_else(|| Par2Error::UnsafePath(name.clone()))?;
        link_or_copy_sync(&input.source_path, &stage.join(name), cancel, true)?;
    }
    let only = names.iter().cloned().collect();
    let staged = verify_with_cancel_inner(
        file_set,
        stage,
        &VerifyInputs::default(),
        cancel,
        Some(&only),
        None,
    )?;
    if !staged.all_correct() {
        return Err(Par2Error::Repair(format!(
            "Verification of the staged copy failed: {staged}"
        )));
    }
    Ok(())
}

#[cfg(all(test, unix))]
fn link_or_copy(
    source: &Path,
    destination: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<(), Par2Error> {
    link_or_copy_sync(source, destination, cancel, true)
}

fn link_or_copy_sync(
    source: &Path,
    destination: &Path,
    cancel: Option<&CancellationToken>,
    sync: bool,
) -> Result<(), Par2Error> {
    check_cancel(cancel)?;
    ensure_regular_file(source)?;
    match fs::hard_link(source, destination) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            Err(Par2Error::Malformed(format!(
                "PAR2 staging path already exists: {}",
                destination.display()
            )))
        }
        Err(_) => copy_file_with_cancel_sync(source, destination, cancel, None, sync),
    }
}

#[cfg(test)]
fn copy_file_with_cancel(
    source: &Path,
    destination: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<(), Par2Error> {
    copy_file_with_cancel_sync(source, destination, cancel, None, true)
}

#[cfg(test)]
fn copy_file_with_cancel_inner(
    source: &Path,
    destination: &Path,
    cancel: Option<&CancellationToken>,
    after_write: Option<&dyn Fn()>,
) -> Result<(), Par2Error> {
    copy_file_with_cancel_sync(source, destination, cancel, after_write, true)
}

fn copy_file_with_cancel_sync(
    source: &Path,
    destination: &Path,
    cancel: Option<&CancellationToken>,
    after_write: Option<&dyn Fn()>,
    sync: bool,
) -> Result<(), Par2Error> {
    check_cancel(cancel)?;
    let mut reader = fs::File::open(source)?;
    let mut writer = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(destination)?;
    let mut buffer = vec![0u8; SPARSE_COPY_BUFFER_BYTES];
    let result = (|| {
        loop {
            check_cancel(cancel)?;
            let read = reader.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            writer.write_all(&buffer[..read])?;
            if let Some(after_write) = after_write {
                after_write();
            }
            check_cancel(cancel)?;
        }
        if sync {
            risuko_util::sync_all(&writer)?;
        }
        Ok(())
    })();
    drop(writer);
    if result.is_err() {
        let _ = fs::remove_file(destination);
    }
    result
}

fn is_all_zero(bytes: &[u8]) -> bool {
    let (prefix, middle, suffix) = bytemuck_zero_chunks(bytes);
    prefix.iter().all(|&b| b == 0)
        && middle.iter().all(|&w| w == 0)
        && suffix.iter().all(|&b| b == 0)
}

fn bytemuck_zero_chunks(bytes: &[u8]) -> (&[u8], &[u128], &[u8]) {
    // SAFETY: u128 has no invalid bit patterns and align_to guarantees alignment
    unsafe { bytes.align_to::<u128>() }
}

fn sparse_copy(
    source: &Path,
    destination: &Path,
    cancel: Option<&CancellationToken>,
    sync: bool,
) -> Result<(), Par2Error> {
    ensure_regular_file(source)?;
    let source_length = fs::metadata(source)?.len();
    let mut reader = fs::File::open(source)?;
    let mut writer = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(destination)?;
    let mut buffer = vec![0u8; SPARSE_COPY_BUFFER_BYTES];
    let mut written = 0u64;
    let mut skipped_zeros = false;
    loop {
        check_cancel(cancel)?;
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        for chunk in buffer[..read].chunks(SPARSE_COPY_ZERO_CHUNK_BYTES) {
            if is_all_zero(chunk) {
                skipped_zeros = true;
            } else {
                if skipped_zeros {
                    writer.seek(SeekFrom::Start(written))?;
                    skipped_zeros = false;
                }
                writer.write_all(chunk)?;
            }
            written += chunk.len() as u64;
        }
    }
    if written != source_length {
        return Err(Par2Error::Io(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "short read while staging PAR2 input",
        )));
    }
    writer.set_len(source_length)?;
    if sync {
        risuko_util::sync_all(&writer)?;
    }
    Ok(())
}

fn promote_outputs(
    stage: &Path,
    names: &BTreeSet<String>,
    data_by_name: &HashMap<String, &Par2InputFile>,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<PathBuf>, Par2Error> {
    let mut promotions = Vec::new();
    for name in names {
        if let Err(error) = check_cancel(cancel) {
            rollback_promotions(&mut promotions);
            return Err(error);
        }
        let input = match data_by_name.get(name) {
            Some(input) => input,
            None => {
                rollback_promotions(&mut promotions);
                return Err(Par2Error::UnsafePath(name.clone()));
            }
        };
        let source = stage.join(name);
        if let Err(error) = ensure_regular_file(&source) {
            rollback_promotions(&mut promotions);
            return Err(error);
        }
        if input.output_path.exists() && input.output_path != input.source_path {
            rollback_promotions(&mut promotions);
            return Err(Par2Error::Repair(format!(
                "repair output {} appeared while the task was running",
                input.output_path.display()
            )));
        }
        let promotion = match promote_one(&source, &input.output_path) {
            Ok(promotion) => promotion,
            Err(error) => {
                rollback_promotions(&mut promotions);
                return Err(error);
            }
        };
        promotions.push(promotion);
    }
    if let Err(error) = check_cancel(cancel) {
        rollback_promotions(&mut promotions);
        return Err(error);
    }
    let outputs = promotions
        .iter()
        .map(|promotion| promotion.destination.clone())
        .collect();
    remove_backups(&promotions, sync_directory);
    Ok(outputs)
}

fn remove_backups(promotions: &[OutputPromotion], sync: impl Fn(&Path) -> Result<(), String>) {
    let replaced = || promotions.iter().filter(|p| p.backup.is_some());
    let folders: BTreeSet<&Path> = replaced().filter_map(|p| p.destination.parent()).collect();
    // The backup is the only other copy, so a power cut must not undo the renames once it is gone
    for folder in folders {
        if let Err(error) = sync(folder) {
            tracing::debug!("[usenet] {error}");
        }
    }
    for backup in replaced().filter_map(|p| p.backup.as_ref()) {
        let _ = fs::remove_file(backup);
    }
}

struct OutputPromotion {
    source: PathBuf,
    destination: PathBuf,
    backup: Option<PathBuf>,
}

fn promote_one(source: &Path, destination: &Path) -> Result<OutputPromotion, Par2Error> {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    if !destination.exists() {
        fs::rename(source, destination)?;
        return Ok(OutputPromotion {
            source: source.to_path_buf(),
            destination: destination.to_path_buf(),
            backup: None,
        });
    }
    let file_name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("output");
    let backup = destination.with_file_name(format!(
        ".{file_name}.risuko-par2-backup-{}",
        risuko_util::format_uuid_v4_simple(rand::random())
    ));
    fs::rename(destination, &backup)?;
    if let Err(error) = fs::rename(source, destination) {
        let _ = fs::rename(&backup, destination);
        return Err(Par2Error::Io(error));
    }
    Ok(OutputPromotion {
        source: source.to_path_buf(),
        destination: destination.to_path_buf(),
        backup: Some(backup),
    })
}

fn rollback_promotions(promotions: &mut Vec<OutputPromotion>) {
    for promotion in promotions.drain(..).rev() {
        if promotion.destination.exists() {
            let _ = fs::rename(&promotion.destination, &promotion.source);
        }
        if let Some(backup) = promotion.backup {
            if backup.exists() {
                let _ = fs::rename(backup, promotion.destination);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const TYPE_MAIN: &[u8; 16] = b"PAR 2.0\0Main\0\0\0\0";
    const TYPE_FILE_DESC: &[u8; 16] = b"PAR 2.0\0FileDesc";
    const TYPE_IFSC: &[u8; 16] = b"PAR 2.0\0IFSC\0\0\0\0";
    const TYPE_RECOVERY: &[u8; 16] = b"PAR 2.0\0RecvSlic";
    const FIXTURE_SLICE_BYTES: usize = 4;

    fn build_packet(set_id: [u8; 16], packet_type: &[u8; 16], body: &[u8]) -> Vec<u8> {
        let mut data = Vec::with_capacity(32 + body.len());
        data.extend_from_slice(&set_id);
        data.extend_from_slice(packet_type);
        data.extend_from_slice(body);
        let mut packet = Vec::with_capacity(64 + body.len());
        packet.extend_from_slice(PAR2_MAGIC);
        packet.extend_from_slice(&((64 + body.len()) as u64).to_le_bytes());
        packet.extend_from_slice(&Md5::digest(&data));
        packet.extend_from_slice(&data);
        packet
    }

    fn md5(bytes: &[u8]) -> [u8; 16] {
        Md5::digest(bytes).into()
    }

    pub(crate) fn write_fixture(
        parity_dir: &Path,
        name: &str,
        data: &[u8],
        recovery: bool,
    ) -> Vec<PathBuf> {
        write_set_fixture(
            parity_dir, [0x5a; 16], [0x11; 16], name, "sample", data, recovery,
        )
    }

    fn index_packets(set_id: [u8; 16], files: &[([u8; 16], &str, &[u8])]) -> Vec<u8> {
        let mut index = Vec::new();
        let mut main = Vec::new();
        main.extend_from_slice(&(FIXTURE_SLICE_BYTES as u64).to_le_bytes());
        main.extend_from_slice(&(files.len() as u32).to_le_bytes());
        for (file_id, _, _) in files {
            main.extend_from_slice(file_id);
        }
        index.extend_from_slice(&build_packet(set_id, TYPE_MAIN, &main));

        for (file_id, name, data) in files {
            let mut desc = Vec::new();
            desc.extend_from_slice(file_id);
            desc.extend_from_slice(&md5(data));
            desc.extend_from_slice(&md5(&data[..data.len().min(16_384)]));
            desc.extend_from_slice(&(data.len() as u64).to_le_bytes());
            desc.extend_from_slice(name.as_bytes());
            desc.push(0);
            while desc.len() % 4 != 0 {
                desc.push(0);
            }
            index.extend_from_slice(&build_packet(set_id, TYPE_FILE_DESC, &desc));

            let mut ifsc = Vec::new();
            ifsc.extend_from_slice(file_id);
            for chunk in data.chunks(FIXTURE_SLICE_BYTES) {
                let mut block = vec![0u8; FIXTURE_SLICE_BYTES];
                block[..chunk.len()].copy_from_slice(chunk);
                ifsc.extend_from_slice(&md5(&block));
                ifsc.extend_from_slice(
                    &crate::engine::usenet_pipeline::crc32(&block).to_le_bytes(),
                );
            }
            index.extend_from_slice(&build_packet(set_id, TYPE_IFSC, &ifsc));
        }
        index
    }

    pub(crate) fn write_set_fixture(
        parity_dir: &Path,
        set_id: [u8; 16],
        file_id: [u8; 16],
        name: &str,
        parity_base: &str,
        data: &[u8],
        recovery: bool,
    ) -> Vec<PathBuf> {
        let index = index_packets(set_id, &[(file_id, name, data)]);
        let index_path = parity_dir.join(format!("{parity_base}.par2"));
        fs::write(&index_path, &index).unwrap();
        if !recovery {
            return vec![index_path];
        }

        let mut recovery_data = vec![0u8; FIXTURE_SLICE_BYTES];
        for chunk in data.chunks(FIXTURE_SLICE_BYTES) {
            for (target, value) in recovery_data.iter_mut().zip(chunk) {
                *target ^= value;
            }
        }
        let mut recovery_body = 0u32.to_le_bytes().to_vec();
        recovery_body.extend_from_slice(&recovery_data);
        let mut volume = index;
        volume.extend_from_slice(&build_packet(set_id, TYPE_RECOVERY, &recovery_body));
        let volume_path = parity_dir.join(format!("{parity_base}.vol00+1.par2"));
        fs::write(&volume_path, volume).unwrap();
        vec![index_path, volume_path]
    }

    fn repair_request(dir: &Path, parity_files: Vec<PathBuf>) -> Par2RepairRequest {
        let mut limits = platform_limits();
        limits.free_space_reserve_bytes = 0;
        Par2RepairRequest {
            destination: dir.to_path_buf(),
            data_files: vec![Par2InputFile {
                manifest_name: "data.bin".into(),
                source_path: dir.join("data.bin.part"),
                output_path: dir.join("data.bin"),
                expected_size: Some(8),
                listed_bytes: u64::MAX,
            }],
            parity_files,
            required_incomplete_names: BTreeSet::from(["data.bin".to_string()]),
            limits,
            active_started_at: None,
            active_elapsed_before_repair: None,
        }
    }

    fn two_set_request(dir: &Path, parity: &Path, a_recovery: bool) -> Par2RepairRequest {
        let mut parity_files = write_set_fixture(
            parity,
            [0x5a; 16],
            [0x11; 16],
            "a.bin",
            "a",
            b"ABCDEFGH",
            a_recovery,
        );
        parity_files.extend(write_set_fixture(
            parity,
            [0x6b; 16],
            [0x22; 16],
            "b.bin",
            "b",
            b"IJKLMNOP",
            true,
        ));
        let mut request = repair_request(dir, parity_files);
        request.data_files = ["a.bin", "b.bin"]
            .into_iter()
            .map(|name| Par2InputFile {
                manifest_name: name.into(),
                source_path: dir.join(format!("{name}.part")),
                output_path: dir.join(name),
                expected_size: Some(8),
                listed_bytes: u64::MAX,
            })
            .collect();
        request.required_incomplete_names =
            BTreeSet::from(["a.bin".to_string(), "b.bin".to_string()]);
        request
    }

    fn unusable_set_request(dir: &Path, parity: &Path) -> Par2RepairRequest {
        let a_index = parity.join("a.par2");
        fs::write(
            &a_index,
            index_packets(
                [0x5a; 16],
                &[
                    ([0x11; 16], "a.bin", b"ABCDEFGH".as_slice()),
                    ([0x44; 16], "missing.bin", b"QRSTUVWX".as_slice()),
                ],
            ),
        )
        .unwrap();
        let b_index = parity.join("b.par2");
        fs::write(
            &b_index,
            index_packets(
                [0x6b; 16],
                &[
                    ([0x22; 16], "b.bin", b"IJKLMNOP".as_slice()),
                    ([0x33; 16], "c.bin", b"YZ012345".as_slice()),
                ],
            ),
        )
        .unwrap();
        let mut request = repair_request(dir, vec![a_index, b_index]);
        request.data_files = ["a.bin", "b.bin", "c.bin"]
            .into_iter()
            .map(|name| Par2InputFile {
                manifest_name: name.into(),
                source_path: dir.join(format!("{name}.part")),
                output_path: dir.join(name),
                expected_size: Some(8),
                listed_bytes: u64::MAX,
            })
            .collect();
        request.required_incomplete_names.clear();
        fs::write(dir.join("a.bin.part"), b"ABCDEFGH").unwrap();
        fs::write(dir.join("b.bin.part"), b"IJKLMNOP").unwrap();
        fs::write(dir.join("c.bin.part"), b"YZ012345").unwrap();
        request
    }

    fn test_limits(max_expanded_bytes: u64) -> ArchiveLimits {
        ArchiveLimits {
            max_entries: 10,
            max_expanded_bytes,
            max_entry_bytes: max_expanded_bytes,
            max_compression_ratio: 1,
            free_space_reserve_bytes: 0,
            max_active_seconds: 60,
        }
    }

    #[test]
    fn repair_time_accounts_for_active_assembly_time() {
        let dir = tempfile::tempdir().unwrap();
        let mut request = repair_request(dir.path(), Vec::new());
        request.limits.max_active_seconds = 60;
        request.active_elapsed_before_repair = Some(Duration::from_secs(61));

        let error = check_active_time(&request).unwrap_err();

        assert!(matches!(error, Par2Error::Limits(_)));
    }

    #[test]
    fn repairs_partial_file_without_changing_original_part_on_failure_paths() {
        let dir = tempfile::tempdir().unwrap();
        let parity = tempfile::tempdir().unwrap();
        let complete = b"ABCDEFGH";
        let parity_files = write_fixture(parity.path(), "data.bin", complete, true);
        let partial = b"ABCD\0\0\0\0";
        fs::write(dir.path().join("data.bin.part"), partial).unwrap();

        let result = verify_or_repair(&repair_request(dir.path(), parity_files)).unwrap();

        assert_eq!(result.report.outcome, Par2Outcome::Repaired);
        assert_eq!(fs::read(dir.path().join("data.bin")).unwrap(), complete);
        assert_eq!(fs::read(dir.path().join("data.bin.part")).unwrap(), partial);
    }

    #[test]
    fn verifies_complete_data_before_the_worker_accepts_it() {
        let dir = tempfile::tempdir().unwrap();
        let parity = tempfile::tempdir().unwrap();
        let complete = b"ABCDEFGH";
        let parity_files = write_fixture(parity.path(), "data.bin", complete, true);
        let output = dir.path().join("data.bin");
        fs::write(&output, complete).unwrap();
        let mut request = repair_request(dir.path(), parity_files);
        request.data_files[0].source_path = output.clone();
        request.required_incomplete_names.clear();

        let result = verify_or_repair(&request).unwrap();

        assert_eq!(result.report.outcome, Par2Outcome::Verified);
        assert_eq!(fs::read(output).unwrap(), complete);
    }

    #[test]
    fn a_set_that_declares_more_than_the_ratio_limit_allows_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let parity = tempfile::tempdir().unwrap();
        let complete = b"ABCDEFGH";
        let parity_files = write_fixture(parity.path(), "data.bin", complete, true);
        let output = dir.path().join("data.bin");
        fs::write(&output, complete).unwrap();
        let mut request = repair_request(dir.path(), parity_files);
        request.data_files[0].source_path = output.clone();
        request.data_files[0].expected_size = None;
        request.data_files[0].listed_bytes = 1;
        request.required_incomplete_names.clear();

        request.limits.max_compression_ratio = 7;
        let error = verify_or_repair(&request).unwrap_err();
        assert!(matches!(error, Par2Error::Limits(_)), "{error}");
        assert!(error.to_string().contains("ratio limit"), "{error}");
        assert_eq!(
            crate::engine::error_code::classify_error(&error.to_string(), "usenet"),
            crate::engine::error_code::ErrorCode::USENET_ARCHIVE_LIMIT
        );
        assert_eq!(fs::read(&output).unwrap(), complete);

        request.limits.max_compression_ratio = 8;
        verify_or_repair(&request).unwrap();
    }

    #[test]
    fn refuses_partial_repair_when_a_required_file_is_not_covered() {
        let dir = tempfile::tempdir().unwrap();
        let parity = tempfile::tempdir().unwrap();
        let complete = b"ABCDEFGH";
        let parity_files = write_fixture(parity.path(), "data.bin", complete, true);
        let partial = b"ABCD\0\0\0\0";
        fs::write(dir.path().join("data.bin.part"), partial).unwrap();
        fs::write(dir.path().join("other.bin.part"), b"\0\0\0\0").unwrap();
        let mut request = repair_request(dir.path(), parity_files);
        request.data_files.push(Par2InputFile {
            manifest_name: "other.bin".into(),
            source_path: dir.path().join("other.bin.part"),
            output_path: dir.path().join("other.bin"),
            expected_size: Some(4),
            listed_bytes: u64::MAX,
        });
        request
            .required_incomplete_names
            .insert("other.bin".to_string());

        let error = verify_or_repair(&request).unwrap_err();

        assert!(error
            .to_string()
            .contains("covers incomplete files other.bin"));
        assert_eq!(fs::read(dir.path().join("data.bin.part")).unwrap(), partial);
        assert!(!dir.path().join("data.bin").exists());
    }

    #[test]
    fn preserves_partial_file_when_recovery_is_insufficient() {
        let dir = tempfile::tempdir().unwrap();
        let parity = tempfile::tempdir().unwrap();
        let parity_files = write_fixture(parity.path(), "data.bin", b"ABCDEFGH", false);
        let partial = b"ABCD\0\0\0\0";
        fs::write(dir.path().join("data.bin.part"), partial).unwrap();

        let error = verify_or_repair(&repair_request(dir.path(), parity_files)).unwrap_err();

        assert!(matches!(error, Par2Error::InsufficientRecovery { .. }));
        assert_eq!(fs::read(dir.path().join("data.bin.part")).unwrap(), partial);
    }

    #[test]
    fn two_sets_are_both_verified() {
        let dir = tempfile::tempdir().unwrap();
        let parity = tempfile::tempdir().unwrap();
        let mut request = two_set_request(dir.path(), parity.path(), true);
        request.required_incomplete_names.clear();
        fs::write(dir.path().join("a.bin.part"), b"ABCDEFGH").unwrap();
        fs::write(dir.path().join("b.bin.part"), b"IJKLMNOP").unwrap();

        let result = verify_or_repair(&request).unwrap();

        assert_eq!(result.report.outcome, Par2Outcome::Verified);
        assert!(result.promoted_outputs.contains(&dir.path().join("a.bin")));
        assert!(result.promoted_outputs.contains(&dir.path().join("b.bin")));
        assert_eq!(fs::read(dir.path().join("a.bin")).unwrap(), b"ABCDEFGH");
        assert_eq!(fs::read(dir.path().join("b.bin")).unwrap(), b"IJKLMNOP");
    }

    #[test]
    fn incomplete_files_in_different_sets_are_both_repaired() {
        let dir = tempfile::tempdir().unwrap();
        let parity = tempfile::tempdir().unwrap();
        let request = two_set_request(dir.path(), parity.path(), true);
        fs::write(dir.path().join("a.bin.part"), b"ABCD\0\0\0\0").unwrap();
        fs::write(dir.path().join("b.bin.part"), b"IJKL\0\0\0\0").unwrap();

        let result = verify_or_repair(&request).unwrap();

        assert_eq!(result.report.outcome, Par2Outcome::Repaired);
        assert_eq!(fs::read(dir.path().join("a.bin")).unwrap(), b"ABCDEFGH");
        assert_eq!(fs::read(dir.path().join("b.bin")).unwrap(), b"IJKLMNOP");
    }

    #[test]
    fn one_set_short_of_recovery_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let parity = tempfile::tempdir().unwrap();
        let mut request = two_set_request(dir.path(), parity.path(), false);
        request.parity_files.reverse();
        fs::write(dir.path().join("a.bin.part"), b"ABCD\0\0\0\0").unwrap();
        fs::write(dir.path().join("b.bin.part"), b"IJKL\0\0\0\0").unwrap();

        let error = verify_or_repair(&request).unwrap_err();

        assert!(
            matches!(
                error,
                Par2Error::InsufficientRecovery {
                    needed: 1,
                    available: 0
                }
            ),
            "{error}"
        );
        assert!(!dir.path().join("a.bin").exists());
        assert!(!dir.path().join("b.bin").exists());
        assert_eq!(
            fs::read(dir.path().join("a.bin.part")).unwrap(),
            b"ABCD\0\0\0\0"
        );
        assert_eq!(
            fs::read(dir.path().join("b.bin.part")).unwrap(),
            b"IJKL\0\0\0\0"
        );
    }

    #[test]
    fn a_file_no_set_covers_is_still_refused() {
        let dir = tempfile::tempdir().unwrap();
        let parity = tempfile::tempdir().unwrap();
        let mut request = two_set_request(dir.path(), parity.path(), true);
        fs::write(dir.path().join("a.bin.part"), b"ABCD\0\0\0\0").unwrap();
        fs::write(dir.path().join("b.bin.part"), b"IJKL\0\0\0\0").unwrap();
        fs::write(dir.path().join("c.bin.part"), b"\0\0\0\0").unwrap();
        request.data_files.push(Par2InputFile {
            manifest_name: "c.bin".into(),
            source_path: dir.path().join("c.bin.part"),
            output_path: dir.path().join("c.bin"),
            expected_size: Some(4),
            listed_bytes: u64::MAX,
        });
        request
            .required_incomplete_names
            .insert("c.bin".to_string());

        let error = verify_or_repair(&request).unwrap_err();

        assert!(matches!(error, Par2Error::Repair(_)), "{error}");
        assert!(error.to_string().contains("covers incomplete files c.bin"));
        assert!(!dir.path().join("a.bin").exists());
        assert!(!dir.path().join("b.bin").exists());
    }

    #[test]
    fn a_single_set_request_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let parity = tempfile::tempdir().unwrap();
        let complete = b"ABCDEFGH";
        let parity_files = write_set_fixture(
            parity.path(),
            [0x7c; 16],
            [0x33; 16],
            "data.bin",
            "single",
            complete,
            true,
        );
        let partial = b"ABCD\0\0\0\0";
        fs::write(dir.path().join("data.bin.part"), partial).unwrap();

        let result = verify_or_repair(&repair_request(dir.path(), parity_files)).unwrap();

        assert_eq!(result.report.outcome, Par2Outcome::Repaired);
        assert_eq!(fs::read(dir.path().join("data.bin")).unwrap(), complete);
        assert_eq!(fs::read(dir.path().join("data.bin.part")).unwrap(), partial);
    }

    #[test]
    fn the_set_scan_does_not_parse_unvalidated_files() {
        let dir = tempfile::tempdir().unwrap();
        let parity = tempfile::tempdir().unwrap();
        let mut request = two_set_request(dir.path(), parity.path(), true);
        fs::write(dir.path().join("a.bin.part"), b"ABCD\0\0\0\0").unwrap();
        fs::write(dir.path().join("b.bin.part"), b"IJKL\0\0\0\0").unwrap();
        let excess = parity.path().join("excess.par2");
        let mut bytes = Vec::new();
        for exponent in 0..=MAX_PAR2_RECOVERY_BLOCKS {
            bytes.extend_from_slice(&build_packet(
                [0x7c; 16],
                TYPE_RECOVERY,
                &exponent.to_le_bytes(),
            ));
        }
        fs::write(&excess, bytes).unwrap();
        request.parity_files.push(excess);

        let error = verify_or_repair(&request).unwrap_err();

        assert!(matches!(error, Par2Error::Limits(_)), "{error}");
        assert!(!dir.path().join("a.bin").exists());
        assert!(!dir.path().join("b.bin").exists());
    }

    #[test]
    fn an_unusable_set_is_skipped_when_nothing_needs_it() {
        let dir = tempfile::tempdir().unwrap();
        let parity = tempfile::tempdir().unwrap();
        let request = unusable_set_request(dir.path(), parity.path());

        let result = verify_or_repair(&request).unwrap();

        assert_eq!(result.report.outcome, Par2Outcome::Verified);
        assert!(result.promoted_outputs.contains(&dir.path().join("b.bin")));
        assert!(result.promoted_outputs.contains(&dir.path().join("c.bin")));
        assert!(!dir.path().join("a.bin").exists());
    }

    #[test]
    fn an_unusable_set_that_covers_an_incomplete_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let parity = tempfile::tempdir().unwrap();
        let mut request = unusable_set_request(dir.path(), parity.path());
        fs::write(dir.path().join("a.bin.part"), b"ABCD\0\0\0\0").unwrap();
        request
            .required_incomplete_names
            .insert("a.bin".to_string());

        let error = verify_or_repair(&request).unwrap_err();

        assert!(matches!(error, Par2Error::Repair(_)), "{error}");
        assert!(error.to_string().contains("covers incomplete files a.bin"));
        assert!(!dir.path().join("a.bin").exists());
        assert!(!dir.path().join("b.bin").exists());
        assert!(!dir.path().join("c.bin").exists());
    }

    #[test]
    fn cancellation_stops_the_buffered_link_fallback_before_creating_output() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.bin");
        let destination = dir.path().join("staged.bin");
        fs::write(&source, vec![1u8; SPARSE_COPY_BUFFER_BYTES * 2]).unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();

        let error = copy_file_with_cancel(&source, &destination, Some(&cancel)).unwrap_err();

        assert!(matches!(error, Par2Error::Cancelled));
        assert!(!destination.exists());
    }

    #[test]
    fn cancellation_after_a_buffer_write_removes_the_partial_output() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.bin");
        let destination = dir.path().join("staged.bin");
        fs::write(&source, vec![1u8; SPARSE_COPY_BUFFER_BYTES * 2]).unwrap();
        let cancel = CancellationToken::new();
        let cancel_after_first_write = || cancel.cancel();
        let error = copy_file_with_cancel_inner(
            &source,
            &destination,
            Some(&cancel),
            Some(&cancel_after_first_write),
        )
        .unwrap_err();

        assert!(matches!(error, Par2Error::Cancelled));
        assert!(!destination.exists());
    }

    #[test]
    fn subset_verification_skips_files_outside_the_subset() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("data.bin"), [7u8]).unwrap();
        let file_id = [1u8; 16];
        let file_set = rust_par2::Par2FileSet {
            recovery_set_id: [2u8; 16],
            slice_size: 1,
            file_order: vec![file_id],
            files: HashMap::from([(
                file_id,
                rust_par2::Par2File {
                    file_id,
                    hash: [0u8; 16],
                    hash_16k: [0u8; 16],
                    size: 1,
                    filename: "data.bin".into(),
                    slices: Vec::new(),
                },
            )]),
            recovery_block_count: 0,
            creator: None,
        };
        let full = verify_with_cancel(&file_set, dir.path(), None).unwrap();
        assert_eq!(full.damaged.len(), 1);
        let inputs = VerifyInputs::default();
        let none = HashSet::new();
        let subset =
            verify_with_cancel_inner(&file_set, dir.path(), &inputs, None, Some(&none), None)
                .unwrap();
        assert!(subset.all_correct());
        let named = HashSet::from(["data.bin".to_string()]);
        let subset =
            verify_with_cancel_inner(&file_set, dir.path(), &inputs, None, Some(&named), None)
                .unwrap();
        assert_eq!(subset.damaged.len(), 1);
    }

    #[test]
    fn pre_cancelled_par2_verification_returns_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        let size = 1;
        fs::write(&path, vec![7u8; size]).unwrap();
        let file_id = [1u8; 16];
        let file_set = rust_par2::Par2FileSet {
            recovery_set_id: [2u8; 16],
            slice_size: size as u64,
            file_order: vec![file_id],
            files: HashMap::from([(
                file_id,
                rust_par2::Par2File {
                    file_id,
                    hash: [0u8; 16],
                    hash_16k: [0u8; 16],
                    size: size as u64,
                    filename: "data.bin".into(),
                    slices: Vec::new(),
                },
            )]),
            recovery_block_count: 0,
            creator: None,
        };
        let cancel = CancellationToken::new();
        cancel.cancel();

        let error = verify_with_cancel(&file_set, dir.path(), Some(&cancel)).unwrap_err();

        assert!(matches!(error, Par2Error::Cancelled));
    }

    #[test]
    fn cancellation_during_par2_hashing_is_observed_between_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        let size = VERIFY_HASH_BUFFER_BYTES * 2;
        fs::write(&path, vec![7u8; size as usize]).unwrap();
        let file_id = [1u8; 16];
        let file_set = rust_par2::Par2FileSet {
            recovery_set_id: [2u8; 16],
            slice_size: size,
            file_order: vec![file_id],
            files: HashMap::from([(
                file_id,
                rust_par2::Par2File {
                    file_id,
                    hash: [0u8; 16],
                    hash_16k: [0u8; 16],
                    size,
                    filename: "data.bin".into(),
                    slices: Vec::new(),
                },
            )]),
            recovery_block_count: 0,
            creator: None,
        };
        let cancel = CancellationToken::new();
        let cancel_for_hook = cancel.clone();
        let mut hook = move || cancel_for_hook.cancel();
        let error =
            verify_with_cancel_hook(&file_set, dir.path(), Some(&cancel), &mut hook).unwrap_err();

        assert!(matches!(error, Par2Error::Cancelled));
    }

    #[test]
    fn skips_an_index_that_references_a_missing_nzb_output() {
        let input_dir = tempfile::tempdir().unwrap();
        let bad_dir = tempfile::tempdir().unwrap();
        let good_dir = tempfile::tempdir().unwrap();
        let data = b"ABCDEFGH";
        let source = input_dir.path().join("data.bin.part");
        fs::write(&source, data).unwrap();
        let bad = write_fixture(bad_dir.path(), "missing.bin", data, false);
        let good = write_fixture(good_dir.path(), "data.bin", data, false);
        let inputs = vec![Par2InputFile {
            manifest_name: "data.bin".into(),
            source_path: source,
            output_path: input_dir.path().join("data.bin"),
            expected_size: Some(data.len() as u64),
            listed_bytes: u64::MAX,
        }];
        let data_by_name = validate_input_files(&inputs, platform_limits()).unwrap();
        let parity = validate_parity_files(&[bad[0].clone(), good[0].clone()]).unwrap();

        let (file_set, _) = parse_index(
            &parity.files,
            &data_by_name,
            &BTreeSet::new(),
            platform_limits(),
        )
        .unwrap();

        assert_eq!(file_set.files.len(), 1);
        assert_eq!(file_set.files.values().next().unwrap().filename, "data.bin");
    }

    #[test]
    fn rejects_unsafe_par2_filenames_before_staging() {
        let dir = tempfile::tempdir().unwrap();
        let parity = tempfile::tempdir().unwrap();
        let parity_files = write_fixture(parity.path(), "../escape.bin", b"ABCDEFGH", true);
        fs::write(dir.path().join("data.bin.part"), b"ABCD\0\0\0\0").unwrap();

        let error = verify_or_repair(&repair_request(dir.path(), parity_files)).unwrap_err();

        assert!(matches!(error, Par2Error::UnsafePath(_)));
    }

    #[test]
    fn rejects_malformed_par2_before_calling_the_library() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.par2");
        fs::write(&bad, b"not a parity file").unwrap();
        fs::write(dir.path().join("data.bin.part"), b"ABCD\0\0\0\0").unwrap();

        let error = verify_or_repair(&repair_request(dir.path(), vec![bad])).unwrap_err();

        assert!(matches!(error, Par2Error::Malformed(_)));
    }

    #[test]
    fn rejects_par2_packet_with_a_bad_checksum() {
        let dir = tempfile::tempdir().unwrap();
        let parity = tempfile::tempdir().unwrap();
        let parity_files = write_fixture(parity.path(), "data.bin", b"ABCDEFGH", true);
        let index = &parity_files[0];
        let mut bytes = fs::read(index).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        fs::write(index, bytes).unwrap();
        fs::write(dir.path().join("data.bin.part"), b"ABCD\0\0\0\0").unwrap();

        let error = verify_or_repair(&repair_request(dir.path(), parity_files)).unwrap_err();

        assert!(matches!(error, Par2Error::Malformed(_)));
    }

    #[test]
    fn counts_parity_and_source_data_in_one_task_budget() {
        let request = Par2RepairRequest {
            destination: PathBuf::from("unused-destination"),
            data_files: vec![Par2InputFile {
                manifest_name: "data.bin".into(),
                source_path: PathBuf::from("unused.part"),
                output_path: PathBuf::from("unused"),
                expected_size: Some(8),
                listed_bytes: u64::MAX,
            }],
            parity_files: vec![PathBuf::from("sample.par2")],
            required_incomplete_names: BTreeSet::new(),
            limits: test_limits(10),
            active_started_at: None,
            active_elapsed_before_repair: None,
        };

        let error = validate_task_budget(
            &request,
            SourceStats { bytes: 8 },
            ParityStats {
                bytes: 3,
                packets: 1,
                recovery_blocks: 0,
            },
        )
        .unwrap_err();

        assert!(matches!(error, Par2Error::Limits(_)));
    }

    #[test]
    fn rejects_repair_sets_that_would_create_an_unbounded_matrix() {
        let verification = rust_par2::VerifyResult {
            intact: Vec::new(),
            damaged: vec![rust_par2::DamagedFile {
                filename: "data.bin".into(),
                size: 2_050,
                damaged_block_count: MAX_PAR2_REPAIR_BLOCKS + 1,
                total_block_count: MAX_PAR2_REPAIR_BLOCKS + 1,
                damaged_block_indices: (0..=MAX_PAR2_REPAIR_BLOCKS).collect(),
            }],
            missing: Vec::new(),
            recovery_blocks_available: MAX_PAR2_REPAIR_BLOCKS + 1,
            repair_possible: true,
        };
        let file_set = rust_par2::Par2FileSet {
            recovery_set_id: [0; 16],
            slice_size: 2,
            file_order: Vec::new(),
            files: HashMap::new(),
            recovery_block_count: 0,
            creator: None,
        };

        let error = validate_repair_resources(&verification, &file_set).unwrap_err();

        assert!(matches!(error, Par2Error::Limits(_)));
    }

    #[test]
    fn rejects_excess_recovery_packets_before_parsing_with_rust_par2() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("too-many-recovery.par2");
        let mut bytes = Vec::new();
        for exponent in 0..=MAX_PAR2_RECOVERY_BLOCKS {
            bytes.extend_from_slice(&build_packet(
                [0x5a; 16],
                TYPE_RECOVERY,
                &exponent.to_le_bytes(),
            ));
        }
        fs::write(&path, bytes).unwrap();

        let error = validate_parity_files(&[path]).unwrap_err();

        assert!(matches!(error, Par2Error::Limits(_)));
    }

    #[test]
    fn rejects_oversized_verification_buffers_before_verifying_files() {
        let file_set = rust_par2::Par2FileSet {
            recovery_set_id: [0; 16],
            slice_size: repair_memory_limit(),
            file_order: Vec::new(),
            files: HashMap::new(),
            recovery_block_count: 0,
            creator: None,
        };

        let error = validate_verification_resources(&file_set).unwrap_err();

        assert!(matches!(error, Par2Error::Limits(_)));
    }

    #[test]
    fn rejects_source_sizes_that_rust_par2_cannot_address_on_32_bit_targets() {
        let error =
            validate_rust_par2_addressability(u64::from(u32::MAX) + 1, 4, u64::from(u32::MAX))
                .unwrap_err();

        assert!(matches!(error, Par2Error::Limits(_)));
    }

    #[test]
    fn rejects_case_insensitive_nzb_input_collisions_before_staging() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.part");
        fs::write(&source, b"data").unwrap();
        let inputs = vec![
            Par2InputFile {
                manifest_name: "Data.bin".into(),
                source_path: source.clone(),
                output_path: dir.path().join("Data.bin"),
                expected_size: Some(4),
                listed_bytes: u64::MAX,
            },
            Par2InputFile {
                manifest_name: "data.bin".into(),
                source_path: source,
                output_path: dir.path().join("data.bin"),
                expected_size: Some(4),
                listed_bytes: u64::MAX,
            },
        ];

        let error = validate_input_files(&inputs, test_limits(10)).unwrap_err();

        assert!(matches!(error, Par2Error::UnusableNames(_)));
    }

    #[test]
    fn rolls_back_previous_outputs_when_a_later_promotion_fails() {
        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path().join("stage");
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join("a.bin"), b"a").unwrap();

        let input_a = Par2InputFile {
            manifest_name: "a.bin".into(),
            source_path: dir.path().join("a.bin.part"),
            output_path: dir.path().join("a.bin"),
            expected_size: Some(1),
            listed_bytes: u64::MAX,
        };
        let input_b = Par2InputFile {
            manifest_name: "b.bin".into(),
            source_path: dir.path().join("b.bin.part"),
            output_path: dir.path().join("b.bin"),
            expected_size: Some(1),
            listed_bytes: u64::MAX,
        };
        let inputs = HashMap::from([
            (input_a.manifest_name.clone(), &input_a),
            (input_b.manifest_name.clone(), &input_b),
        ]);
        let names = BTreeSet::from(["a.bin".to_string(), "b.bin".to_string()]);

        assert!(promote_outputs(&stage, &names, &inputs, None).is_err());
        assert!(!dir.path().join("a.bin").exists());
        assert_eq!(fs::read(stage.join("a.bin")).unwrap(), b"a");
    }

    #[test]
    fn a_replaced_file_is_flushed_before_its_backup_goes() {
        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path().join("stage");
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join("a.bin"), b"new").unwrap();
        fs::write(dir.path().join("a.bin"), b"old").unwrap();
        let promotion = promote_one(&stage.join("a.bin"), &dir.path().join("a.bin")).unwrap();
        let backup = promotion.backup.clone().unwrap();
        let synced = std::cell::Cell::new(false);

        remove_backups(&[promotion], |folder| {
            assert_eq!(folder, dir.path());
            assert!(backup.exists());
            synced.set(true);
            Ok(())
        });

        assert!(synced.get());
        assert!(!backup.exists());
        assert_eq!(fs::read(dir.path().join("a.bin")).unwrap(), b"new");
    }

    #[test]
    fn staging_space_with_hard_links_is_the_same_as_before() {
        assert_eq!(staging_write_bytes(true, 300, 0).unwrap(), 0);
        assert_eq!(staging_write_bytes(true, 200, 100).unwrap(), 100);
    }

    #[test]
    fn staging_space_without_hard_links_counts_the_linked_files_as_copies() {
        assert_eq!(staging_write_bytes(false, 300, 0).unwrap(), 300);
        assert_eq!(staging_write_bytes(false, 200, 100).unwrap(), 300);
        assert!(matches!(
            staging_write_bytes(false, u64::MAX, 1),
            Err(Par2Error::Limits(_))
        ));
    }

    #[test]
    fn hard_links_work_in_a_temp_folder_and_the_probe_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();

        assert!(hard_links_work(dir.path()));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        assert!(!hard_links_work(&dir.path().join("missing")));
    }

    #[test]
    fn staging_without_hard_links_is_refused_before_anything_is_staged() {
        let dir = tempfile::tempdir().unwrap();
        let parity_dir = tempfile::tempdir().unwrap();
        let complete = b"ABCDEFGH";
        let parity_files = write_fixture(parity_dir.path(), "data.bin", complete, true);
        fs::write(dir.path().join("data.bin.part"), complete).unwrap();
        let mut request = repair_request(dir.path(), parity_files);
        request.required_incomplete_names.clear();
        let data_by_name = validate_input_files(&request.data_files, request.limits).unwrap();
        let parity = validate_parity_files(&request.parity_files).unwrap();
        let parity_bytes = parity.total.bytes;
        let available_space = |_: &Path| Ok(parity_bytes);

        let error = verify_or_repair_one_set_with(
            &request,
            &data_by_name,
            &parity,
            &VerifyMemo::default(),
            None,
            SetMode::Apply,
            false,
            &available_space,
        )
        .unwrap_err();

        assert!(matches!(
            error,
            Par2Error::Limits(ref message)
                if message == "insufficient free space for PAR2 staging and reserve"
        ));
        let entries = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(entries, vec![std::ffi::OsString::from("data.bin.part")]);

        let result = verify_or_repair_one_set_with(
            &request,
            &data_by_name,
            &parity,
            &VerifyMemo::default(),
            None,
            SetMode::Apply,
            true,
            &available_space,
        )
        .unwrap();

        assert_eq!(result.report.outcome, Par2Outcome::Verified);
        assert_eq!(fs::read(dir.path().join("data.bin")).unwrap(), complete);
    }

    #[test]
    fn gf16_kernel_matches_rust_par2() {
        use rand::RngExt;
        let mut rng = rand::rng();
        for len in (0..200).chain([4095, 4096, 4097, 65_538]) {
            let coeff = match len % 4 {
                0 => 2,
                1 => u16::MAX,
                _ => rng.random::<u16>(),
            };
            let src = (0..len + 1).map(|_| rng.random::<u8>()).collect::<Vec<_>>();
            let mut expected = (0..len + 1).map(|_| rng.random::<u8>()).collect::<Vec<_>>();
            let mut actual = expected.clone();
            rust_par2::gf_simd_public::mul_add_buffer(&mut expected[1..], &src[1..], coeff);
            risuko_util::gf16::mul_add(&mut actual[1..], &src[1..], &gf_tables(coeff));
            assert_eq!(actual, expected, "len {len} coeff {coeff}");
        }
    }

    #[test]
    fn inverted_matrix_multiplies_back_to_identity() {
        use rand::{rngs::StdRng, RngExt, SeedableRng};
        let mut rng = StdRng::seed_from_u64(1);
        for size in (1..=20).chain([64, 101]) {
            let mut matrix = rust_par2::matrix::GfMatrix::zeros(size, size);
            for value in &mut matrix.data {
                *value = rng.random();
            }
            if size > 1 {
                matrix.set(0, 0, 0);
            }
            let inverse = invert_matrix_with_cancel(&matrix, None).unwrap();
            for row in 0..size {
                for column in 0..size {
                    let product = (0..size).fold(0, |sum, index| {
                        sum ^ rust_par2::gf::mul(matrix.get(row, index), inverse.get(index, column))
                    });
                    assert_eq!(product, u16::from(row == column), "size {size}");
                }
            }
        }
        let singular = rust_par2::matrix::GfMatrix::zeros(3, 3);
        assert!(invert_matrix_with_cancel(&singular, None).is_err());
    }

    #[test]
    fn sparse_copy_handles_128k_zero_subranges_and_trailing_zeros() {
        let dir = tempfile::tempdir().unwrap();
        let mut mixed = Vec::with_capacity(SPARSE_COPY_BUFFER_BYTES * 2 + 17);
        mixed.extend(std::iter::repeat_n(0xABu8, SPARSE_COPY_ZERO_CHUNK_BYTES));
        mixed.extend(std::iter::repeat_n(0u8, SPARSE_COPY_ZERO_CHUNK_BYTES * 2));
        mixed.extend(std::iter::repeat_n(0xCDu8, SPARSE_COPY_ZERO_CHUNK_BYTES));
        mixed.extend(std::iter::repeat_n(0u8, 17));

        let mixed_src = dir.path().join("mixed.src");
        let mixed_dst = dir.path().join("mixed.dst");
        fs::write(&mixed_src, &mixed).unwrap();
        sparse_copy(&mixed_src, &mixed_dst, None, false).unwrap();
        assert_eq!(fs::read(&mixed_dst).unwrap(), mixed);

        let leading_zero = [
            vec![0u8; SPARSE_COPY_ZERO_CHUNK_BYTES],
            vec![0x5Eu8; SPARSE_COPY_ZERO_CHUNK_BYTES],
        ]
        .concat();
        let leading_src = dir.path().join("leading.src");
        let leading_dst = dir.path().join("leading.dst");
        fs::write(&leading_src, &leading_zero).unwrap();
        sparse_copy(&leading_src, &leading_dst, None, false).unwrap();
        assert_eq!(fs::read(&leading_dst).unwrap(), leading_zero);

        let all_zero = vec![0u8; SPARSE_COPY_BUFFER_BYTES + 4096];
        let zero_src = dir.path().join("zero.src");
        let zero_dst = dir.path().join("zero.dst");
        fs::write(&zero_src, &all_zero).unwrap();
        sparse_copy(&zero_src, &zero_dst, None, false).unwrap();
        assert_eq!(fs::read(&zero_dst).unwrap(), all_zero);
    }

    #[test]
    fn repairs_multiple_damaged_files_in_one_recovery_set() {
        let dir = tempfile::tempdir().unwrap();
        let parity = tempfile::tempdir().unwrap();
        let set_id = [0x9a; 16];
        let data_a = b"ABCDEFGH";
        let data_b = b"IJKLMNOP";
        let index = index_packets(
            set_id,
            &[
                ([0x11; 16], "a.bin", data_a.as_slice()),
                ([0x22; 16], "b.bin", data_b.as_slice()),
            ],
        );
        let index_path = parity.path().join("multi.par2");
        fs::write(&index_path, &index).unwrap();

        let all_blocks: Vec<&[u8]> = data_a
            .chunks(FIXTURE_SLICE_BYTES)
            .chain(data_b.chunks(FIXTURE_SLICE_BYTES))
            .collect();
        let constants = rust_par2::matrix::par2_input_constants(all_blocks.len());
        let mut volume = index;
        for exponent in 0..3u32 {
            let mut rec = vec![0u8; FIXTURE_SLICE_BYTES];
            for (idx, block) in all_blocks.iter().enumerate() {
                let coeff = rust_par2::gf::pow(constants[idx], exponent);
                rust_par2::gf_simd_public::mul_add_buffer(&mut rec, block, coeff);
            }
            let mut body = exponent.to_le_bytes().to_vec();
            body.extend_from_slice(&rec);
            volume.extend_from_slice(&build_packet(set_id, TYPE_RECOVERY, &body));
        }
        let volume_path = parity.path().join("multi.vol00+3.par2");
        fs::write(&volume_path, volume).unwrap();

        fs::write(dir.path().join("a.bin.part"), b"\0\0\0\0\0\0\0\0").unwrap();
        fs::write(dir.path().join("b.bin.part"), b"IJKL\0\0\0\0").unwrap();

        let mut request = repair_request(dir.path(), vec![index_path, volume_path]);
        request.data_files = ["a.bin", "b.bin"]
            .into_iter()
            .map(|name| Par2InputFile {
                manifest_name: name.into(),
                source_path: dir.path().join(format!("{name}.part")),
                output_path: dir.path().join(name),
                expected_size: Some(8),
                listed_bytes: u64::MAX,
            })
            .collect();
        request.required_incomplete_names =
            BTreeSet::from(["a.bin".to_string(), "b.bin".to_string()]);

        let result = verify_or_repair(&request).unwrap();

        assert_eq!(result.report.outcome, Par2Outcome::Repaired);
        assert_eq!(fs::read(dir.path().join("a.bin")).unwrap(), data_a);
        assert_eq!(fs::read(dir.path().join("b.bin")).unwrap(), data_b);
    }

    fn mixed_set_request(dir: &Path, parity: &Path) -> Par2RepairRequest {
        let set_id = [0x9a; 16];
        let data_a = b"ABCDEFGH";
        let data_b = b"IJKLMNOP";
        let index = index_packets(
            set_id,
            &[
                ([0x11; 16], "a.bin", data_a.as_slice()),
                ([0x22; 16], "b.bin", data_b.as_slice()),
            ],
        );
        let index_path = parity.join("mixed.par2");
        fs::write(&index_path, &index).unwrap();
        let blocks: Vec<&[u8]> = data_a
            .chunks(FIXTURE_SLICE_BYTES)
            .chain(data_b.chunks(FIXTURE_SLICE_BYTES))
            .collect();
        let constants = rust_par2::matrix::par2_input_constants(blocks.len());
        let mut volume = index;
        for exponent in 0..2u32 {
            let mut recovery = vec![0u8; FIXTURE_SLICE_BYTES];
            for (block, constant) in blocks.iter().zip(constants.iter()) {
                let coeff = rust_par2::gf::pow(*constant, exponent);
                rust_par2::gf_simd_public::mul_add_buffer(&mut recovery, block, coeff);
            }
            let mut body = exponent.to_le_bytes().to_vec();
            body.extend_from_slice(&recovery);
            volume.extend_from_slice(&build_packet(set_id, TYPE_RECOVERY, &body));
        }
        let volume_path = parity.join("mixed.vol00+2.par2");
        fs::write(&volume_path, volume).unwrap();

        let mut request = repair_request(dir, vec![index_path, volume_path]);
        request.data_files = ["a.bin", "b.bin"]
            .into_iter()
            .map(|name| Par2InputFile {
                manifest_name: name.into(),
                source_path: dir.join(format!("{name}.part")),
                output_path: dir.join(name),
                expected_size: Some(8),
                listed_bytes: u64::MAX,
            })
            .collect();
        request.required_incomplete_names =
            BTreeSet::from(["a.bin".to_string(), "b.bin".to_string()]);
        request
    }

    fn verify_without_links(
        request: &Par2RepairRequest,
        spare_bytes: u64,
    ) -> Result<Par2RepairResult, Par2Error> {
        let data_by_name = validate_input_files(&request.data_files, request.limits).unwrap();
        let parity = validate_parity_files(&request.parity_files).unwrap();
        let available = parity.total.bytes + spare_bytes;
        verify_or_repair_one_set_with(
            request,
            &data_by_name,
            &parity,
            &VerifyMemo::default(),
            None,
            SetMode::Apply,
            false,
            &|_| Ok(available),
        )
    }

    #[test]
    fn complete_files_are_verified_without_staging_copies() {
        let dir = tempfile::tempdir().unwrap();
        let parity = tempfile::tempdir().unwrap();
        let parity_files = write_fixture(parity.path(), "data.bin", b"ABCDEFGH", true);
        let output = dir.path().join("data.bin");
        fs::write(&output, b"ABCDEFGH").unwrap();
        let mut request = repair_request(dir.path(), parity_files);
        request.data_files[0].source_path = output.clone();
        request.required_incomplete_names.clear();

        let result = verify_without_links(&request, 0).unwrap();

        assert_eq!(result.report.outcome, Par2Outcome::Verified);
        assert_eq!(result.promoted_outputs, vec![output]);
    }

    #[test]
    fn repair_needs_room_only_for_the_damaged_files() {
        let dir = tempfile::tempdir().unwrap();
        let parity = tempfile::tempdir().unwrap();
        let mut request = mixed_set_request(dir.path(), parity.path());
        request.data_files[0].source_path = dir.path().join("a.bin");
        request.required_incomplete_names.remove("a.bin");
        fs::write(dir.path().join("a.bin"), b"ABCDEFGH").unwrap();
        fs::write(dir.path().join("b.bin.part"), b"IJKL\0\0\0\0").unwrap();

        let result = verify_without_links(&request, 8).unwrap();

        assert_eq!(result.report.outcome, Par2Outcome::Repaired);
        assert_eq!(result.promoted_outputs, vec![dir.path().join("b.bin")]);
        assert_eq!(fs::read(dir.path().join("b.bin")).unwrap(), b"IJKLMNOP");
        assert_eq!(fs::read(dir.path().join("a.bin")).unwrap(), b"ABCDEFGH");
    }

    #[test]
    fn a_repair_also_promotes_an_intact_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let parity = tempfile::tempdir().unwrap();
        let request = mixed_set_request(dir.path(), parity.path());
        fs::write(dir.path().join("a.bin.part"), b"ABCDEFGH").unwrap();
        fs::write(dir.path().join("b.bin.part"), b"IJKL\0\0\0\0").unwrap();

        let result = verify_or_repair(&request).unwrap();

        assert_eq!(result.report.outcome, Par2Outcome::Repaired);
        assert!(result.promoted_outputs.contains(&dir.path().join("a.bin")));
        assert_eq!(fs::read(dir.path().join("a.bin")).unwrap(), b"ABCDEFGH");
        assert_eq!(fs::read(dir.path().join("b.bin")).unwrap(), b"IJKLMNOP");
    }

    fn single_file(data: &[u8]) -> rust_par2::Par2File {
        rust_par2::Par2File {
            file_id: [1u8; 16],
            hash: md5(data),
            hash_16k: md5(data),
            size: data.len() as u64,
            filename: "data.bin".into(),
            slices: data
                .chunks(FIXTURE_SLICE_BYTES)
                .map(|chunk| rust_par2::SliceChecksum {
                    md5: md5(chunk),
                    crc32: 0,
                })
                .collect(),
        }
    }

    #[test]
    fn an_unchanged_file_is_not_hashed_twice_in_one_task() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        fs::write(&path, b"ABCDEFGH").unwrap();
        let file = single_file(b"ABCDEFGH");
        let memo = VerifyMemo::default();
        let inputs = VerifyInputs {
            memo: Some(&memo),
            ..Default::default()
        };
        let intact = || {
            matches!(
                verify_one_file(&path, &inputs, 4, &file, None, None).unwrap(),
                FileVerifyOutcome::Intact(_)
            )
        };
        assert!(intact());
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let writer = fs::OpenOptions::new().write(true).open(&path).unwrap();

        (&writer).write_all(b"XXXX").unwrap();
        writer.set_modified(modified).unwrap();
        assert!(intact());

        writer
            .set_modified(modified + Duration::from_secs(10))
            .unwrap();
        assert!(!intact());
    }

    #[test]
    fn an_incomplete_file_with_a_bad_slice_skips_the_whole_file_hash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        fs::write(&path, b"ABCD\0\0\0\0").unwrap();
        let file = single_file(b"ABCDEFGH");
        let names = BTreeSet::from(["data.bin".to_string()]);
        let inputs = VerifyInputs {
            incomplete: Some(&names),
            ..Default::default()
        };
        let mut hashed_chunks = 0;
        let mut hook = || hashed_chunks += 1;

        let outcome = verify_one_file(&path, &inputs, 4, &file, None, Some(&mut hook)).unwrap();

        assert!(matches!(
            outcome,
            FileVerifyOutcome::Damaged(damaged) if damaged.damaged_block_indices == [1]
        ));
        assert_eq!(hashed_chunks, 0);
    }

    #[test]
    fn index_recovery_packets_scans_large_slices_and_unaligned_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let set_id = [0x4c; 16];
        let slice_size = 16 * 1024usize;
        let mut bytes = vec![0xFFu8; 12];
        let mut main_body = (slice_size as u64).to_le_bytes().to_vec();
        main_body.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&build_packet(set_id, TYPE_MAIN, &main_body));

        let first_payload_offset = (bytes.len() as u64) + PAR2_HEADER_BYTES + 4;
        let mut first_body = 7u32.to_le_bytes().to_vec();
        first_body.extend(std::iter::repeat_n(0x11u8, slice_size));
        bytes.extend_from_slice(&build_packet(set_id, TYPE_RECOVERY, &first_body));

        let second_payload_offset = (bytes.len() as u64) + PAR2_HEADER_BYTES + 4;
        let mut second_body = 2u32.to_le_bytes().to_vec();
        second_body.extend(std::iter::repeat_n(0x22u8, slice_size));
        bytes.extend_from_slice(&build_packet(set_id, TYPE_RECOVERY, &second_body));

        fs::write(dir.path().join("vol.par2"), &bytes).unwrap();

        let (paths, index) =
            index_recovery_packets(dir.path(), &set_id, slice_size as u64, None).unwrap();

        assert_eq!(paths.len(), 1);
        assert_eq!(index.len(), 2);
        assert_eq!(index.get(&7), Some(&(0, first_payload_offset)));
        assert_eq!(index.get(&2), Some(&(0, second_payload_offset)));
    }

    #[test]
    fn gf_mul_add_tiled_parallel_returns_cancelled_when_token_is_cancelled() {
        let cancel = CancellationToken::new();
        cancel.cancel();
        let mut destinations = vec![vec![0u8; 64]];
        let src = vec![0x5Au8; 64];
        let sources = [src.as_slice()];
        let coeffs = vec![vec![1u16]];

        let error = gf_mul_add_tiled_parallel(&mut destinations, &sources, &coeffs, Some(&cancel))
            .unwrap_err();

        assert!(matches!(error, Par2Error::Cancelled));
    }

    #[cfg(unix)]
    fn bench_env_u64(name: &str, default: u64) -> u64 {
        std::env::var(name)
            .ok()
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(default)
    }

    #[cfg(unix)]
    fn write_bench_data(path: &Path, seed: u64, bytes: u64) {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut chunk = vec![0u8; 1024 * 1024];
        for word in chunk.as_chunks_mut::<8>().0 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *word = state.to_le_bytes();
        }
        let mut file = fs::File::create(path).unwrap();
        let mut written = 0u64;
        let mut counter = 0u64;
        while written < bytes {
            chunk[..8].copy_from_slice(&counter.to_le_bytes());
            let take = (bytes - written).min(chunk.len() as u64) as usize;
            file.write_all(&chunk[..take]).unwrap();
            written += take as u64;
            counter += 1;
        }
        file.sync_all().unwrap();
    }

    #[cfg(unix)]
    fn bench_index(
        set_id: [u8; 16],
        slice_bytes: usize,
        files: &[([u8; 16], String, PathBuf)],
    ) -> Vec<u8> {
        let mut index = Vec::new();
        let mut main = Vec::new();
        main.extend_from_slice(&(slice_bytes as u64).to_le_bytes());
        main.extend_from_slice(&(files.len() as u32).to_le_bytes());
        for (file_id, _, _) in files {
            main.extend_from_slice(file_id);
        }
        index.extend_from_slice(&build_packet(set_id, TYPE_MAIN, &main));
        for (file_id, name, path) in files {
            let data = fs::read(path).unwrap();
            let mut desc = Vec::new();
            desc.extend_from_slice(file_id);
            desc.extend_from_slice(&md5(&data));
            desc.extend_from_slice(&md5(&data[..data.len().min(16_384)]));
            desc.extend_from_slice(&(data.len() as u64).to_le_bytes());
            desc.extend_from_slice(name.as_bytes());
            desc.push(0);
            while desc.len() % 4 != 0 {
                desc.push(0);
            }
            index.extend_from_slice(&build_packet(set_id, TYPE_FILE_DESC, &desc));
            let mut ifsc = Vec::new();
            ifsc.extend_from_slice(file_id);
            for chunk in data.chunks(slice_bytes) {
                let mut block = chunk.to_vec();
                block.resize(slice_bytes, 0);
                ifsc.extend_from_slice(&md5(&block));
                ifsc.extend_from_slice(
                    &crate::engine::usenet_pipeline::crc32(&block).to_le_bytes(),
                );
            }
            index.extend_from_slice(&build_packet(set_id, TYPE_IFSC, &ifsc));
        }
        index
    }

    #[cfg(unix)]
    fn staged_copy_bytes(dir: &Path) -> u64 {
        use std::os::unix::fs::MetadataExt;
        let mut total = 0u64;
        let mut pending = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".risuko-par2-")
            })
            .map(|entry| entry.path())
            .collect::<Vec<_>>();
        while let Some(path) = pending.pop() {
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                pending.extend(
                    fs::read_dir(&path)
                        .into_iter()
                        .flatten()
                        .filter_map(Result::ok)
                        .map(|entry| entry.path()),
                );
            } else if metadata.nlink() == 1 {
                total += metadata.blocks() * 512;
            }
        }
        total
    }

    #[cfg(unix)]
    fn sample_staging(
        dir: PathBuf,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> std::thread::JoinHandle<(u64, u64)> {
        std::thread::spawn(move || {
            let mut lowest = u64::MAX;
            let mut peak_copies = 0u64;
            loop {
                if let Ok(available) = risuko_util::available_space(&dir) {
                    lowest = lowest.min(available);
                }
                peak_copies = peak_copies.max(staged_copy_bytes(&dir));
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    break (lowest, peak_copies);
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        })
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "benchmark"]
    fn benchmark_verification_staging() {
        let base = std::env::var_os("RISUKO_PAR2_BENCH_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let file_count = bench_env_u64("RISUKO_PAR2_BENCH_FILES", 6) as usize;
        let file_bytes = bench_env_u64("RISUKO_PAR2_BENCH_FILE_MIB", 50) * 1024 * 1024;
        let slice_bytes = 1024 * 1024;
        let mib = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
        let workdir = tempfile::tempdir_in(&base).unwrap();
        let dir = workdir.path();

        let probe = dir.join("link-probe");
        fs::write(&probe, b"probe").unwrap();
        let links_work = fs::hard_link(&probe, dir.join("link-probe-2")).is_ok();
        let _ = fs::remove_file(dir.join("link-probe-2"));
        fs::remove_file(&probe).unwrap();

        let names = (0..file_count)
            .map(|index| format!("data.{index:02}.bin"))
            .collect::<Vec<_>>();
        for (index, name) in names.iter().enumerate() {
            write_bench_data(&dir.join(name), index as u64 + 1, file_bytes);
        }
        let entries = names
            .iter()
            .enumerate()
            .map(|(index, name)| ([index as u8 + 1; 16], name.clone(), dir.join(name)))
            .collect::<Vec<_>>();
        let half = file_count / 2;
        let one = dir.join("one.par2");
        fs::write(&one, bench_index([0x5a; 16], slice_bytes, &entries)).unwrap();
        let first = dir.join("first.par2");
        fs::write(
            &first,
            bench_index([0x6b; 16], slice_bytes, &entries[..half]),
        )
        .unwrap();
        let second = dir.join("second.par2");
        fs::write(
            &second,
            bench_index([0x7c; 16], slice_bytes, &entries[half..]),
        )
        .unwrap();

        let mut limits = platform_limits();
        let default_reserve = limits.free_space_reserve_bytes;
        limits.free_space_reserve_bytes = 0;
        let data_bytes = file_count as u64 * file_bytes;
        println!(
            "base={} hard_links={links_work} files={file_count} file_MiB={:.0} data_MiB={:.0} default_reserve_MiB={:.0}",
            base.display(),
            mib(file_bytes),
            mib(data_bytes),
            mib(default_reserve),
        );
        println!(
            "layout | verify_ms | free_space_drop_MiB | peak_staged_copies_MiB | parity_bytes_counted_by_check | data_bytes_counted_by_check | required_with_default_reserve_MiB | available_before_MiB"
        );
        for (label, parity_files) in [
            ("one set", vec![one.clone()]),
            ("two sets", vec![first.clone(), second.clone()]),
        ] {
            let request = Par2RepairRequest {
                destination: dir.to_path_buf(),
                data_files: names
                    .iter()
                    .map(|name| Par2InputFile {
                        manifest_name: name.clone(),
                        source_path: dir.join(name),
                        output_path: dir.join(name),
                        expected_size: Some(file_bytes),
                        listed_bytes: u64::MAX,
                    })
                    .collect(),
                parity_files: parity_files.clone(),
                required_incomplete_names: BTreeSet::new(),
                limits,
                active_started_at: None,
                active_elapsed_before_repair: None,
            };
            let parity_bytes = validate_parity_files(&parity_files).unwrap().total.bytes;
            let available_before = risuko_util::available_space(dir).unwrap();
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let sampler = sample_staging(dir.to_path_buf(), stop.clone());
            let started = Instant::now();
            let result = verify_or_repair(&request);
            let elapsed = started.elapsed();
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let (lowest, peak_copies) = sampler.join().unwrap();
            let result = result.unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(result.report.outcome, Par2Outcome::Verified);
            let leftovers = fs::read_dir(dir)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".risuko-par2-")
                })
                .count();
            assert_eq!(leftovers, 0);
            println!(
                "{label} | {:.0} | {:.1} | {:.1} | {parity_bytes} | 0 | {:.1} | {:.0}",
                elapsed.as_secs_f64() * 1000.0,
                mib(available_before.saturating_sub(lowest)),
                mib(peak_copies),
                mib(parity_bytes + default_reserve),
                mib(available_before),
            );
        }

        let stage_root = dir.join("stage-only");
        fs::create_dir(&stage_root).unwrap();
        let started = Instant::now();
        for name in &names {
            link_or_copy(&dir.join(name), &stage_root.join(name), None).unwrap();
        }
        let staging = started.elapsed();
        fs::remove_dir_all(&stage_root).unwrap();
        let started = Instant::now();
        for name in &names {
            md5_file_with_cancel(&dir.join(name), None, None).unwrap();
        }
        let hashing = started.elapsed();
        println!(
            "staging alone (link_or_copy of all data files): {:.0} ms; one MD5 pass over the data: {:.0} ms",
            staging.as_secs_f64() * 1000.0,
            hashing.as_secs_f64() * 1000.0,
        );
    }
}
