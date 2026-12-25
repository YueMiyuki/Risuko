mod gf;
mod packets;
mod plan;
mod scan;
mod set;
mod solve;
#[cfg(test)]
pub(crate) mod tests;
mod write;

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use crate::engine::usenet::limits::ArchiveLimits;
use plan::Plan;
pub use scan::VerifyMemo;
use set::{Inputs, RecoverySet};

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
    pub promoted_outputs: Vec<PathBuf>,
}

#[derive(Debug, thiserror::Error)]
pub enum Par2Error {
    #[error("PAR2 repair requires a complete index and recovery volume")]
    MissingParity,
    #[error("malformed PAR2: {0}")]
    Malformed(String),
    #[error("{0}")]
    UnusableNames(String),
    #[error("unsafe PAR2 filename: {0}")]
    UnsafePath(String),
    #[error("PAR2 safety limit: {0}")]
    Limits(String),
    #[error("PAR2 recovery is insufficient: need {needed} blocks, have {available}")]
    InsufficientRecovery { needed: u32, available: u32 },
    #[error("Download cancelled")]
    Cancelled,
    #[error("PAR2 repair failed: {0}")]
    Repair(String),
    #[error("PAR2 I/O: {0}")]
    Io(#[from] io::Error),
}

fn limit(message: impl Into<String>) -> Par2Error {
    Par2Error::Limits(message.into())
}

fn memory_limit() -> u64 {
    if cfg!(target_os = "android") {
        128 * 1024 * 1024
    } else {
        512 * 1024 * 1024
    }
}

struct Watch<'a> {
    cancel: Option<&'a CancellationToken>,
    started: Instant,
    elapsed_before: Duration,
    max_seconds: u64,
}

impl Watch<'_> {
    fn check(&self) -> Result<(), Par2Error> {
        if self.cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(Par2Error::Cancelled);
        }
        let active = self.elapsed_before.saturating_add(self.started.elapsed());
        if active.as_secs() > self.max_seconds {
            return Err(limit("PAR2 repair exceeded the active-time limit"));
        }
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn worker_count(items: usize) -> usize {
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    cores.min(8).min(items).max(1)
}

// The calling thread works too, so a thread that cannot be started only slows this down
fn parallel<T: Send, R: Send>(
    items: Vec<T>,
    workers: usize,
    work: impl Fn(T) -> Result<R, Par2Error> + Sync,
) -> Result<Vec<R>, Par2Error> {
    let queue = Mutex::new(items.into_iter().enumerate());
    let done = Mutex::new(Vec::new());
    let failed = Mutex::new(None);
    let run = || {
        while lock(&failed).is_none() {
            let Some((index, item)) = lock(&queue).next() else {
                break;
            };
            match work(item) {
                Ok(result) => lock(&done).push((index, result)),
                Err(error) => {
                    lock(&failed).get_or_insert(error);
                }
            }
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..workers {
            let _ = std::thread::Builder::new().spawn_scoped(scope, run);
        }
        run();
    });
    if let Some(error) = failed.into_inner().unwrap_or_else(PoisonError::into_inner) {
        return Err(error);
    }
    let mut done = done.into_inner().unwrap_or_else(PoisonError::into_inner);
    done.sort_unstable_by_key(|(index, _)| *index);
    Ok(done.into_iter().map(|(_, result)| result).collect())
}

fn ensure_regular_file(path: &Path) -> Result<(), Par2Error> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Err(Par2Error::UnsafePath(path.display().to_string()));
    }
    Ok(())
}

pub fn verify_or_repair_with_cancel(
    request: &Par2RepairRequest,
    memo: &VerifyMemo,
    cancel: Option<&CancellationToken>,
) -> Result<Par2RepairResult, Par2Error> {
    let watch = Watch {
        cancel,
        started: request.active_started_at.unwrap_or_else(Instant::now),
        elapsed_before: request.active_elapsed_before_repair.unwrap_or_default(),
        max_seconds: request.limits.max_active_seconds,
    };
    watch.check()?;
    if request.parity_files.is_empty() {
        return Err(Par2Error::MissingParity);
    }
    fs::create_dir_all(&request.destination)?;
    let inputs = Inputs::new(&request.data_files, request.limits)?;
    let parity = packets::read(&request.parity_files, &watch)?;
    let parity_bytes = parity.bytes;
    let sets = usable_sets(parity, &inputs, request)?;
    check_budget(request, &sets, parity_bytes)?;

    let mut plans = Vec::with_capacity(sets.len());
    let mut short: Option<(u32, u32)> = None;
    for set in sets {
        match Plan::assess(set, &request.required_incomplete_names, memo, &watch) {
            Ok(plan) => plans.push(plan),
            Err(Par2Error::InsufficientRecovery { needed, available }) => {
                let total = short.get_or_insert_default();
                total.0 = total.0.saturating_add(needed);
                total.1 = total.1.saturating_add(available);
            }
            Err(error) => return Err(error),
        }
    }
    // Nothing is written unless every set can be completed
    if let Some((needed, available)) = short {
        return Err(Par2Error::InsufficientRecovery { needed, available });
    }
    let mut promoted_outputs = Vec::new();
    for plan in plans {
        let outputs = plan.apply(request, &watch)?;
        lock(&memo.promoted).extend_from_slice(&outputs);
        promoted_outputs.extend(outputs);
    }
    Ok(Par2RepairResult { promoted_outputs })
}

// A set that cannot be used is skipped when other sets cover everything that is missing
fn usable_sets<'a>(
    parity: packets::Parity,
    inputs: &Inputs<'a>,
    request: &Par2RepairRequest,
) -> Result<Vec<RecoverySet<'a>>, Par2Error> {
    let is_only_set = parity.sets.len() == 1;
    let mut claimed = HashSet::new();
    let mut sets = Vec::new();
    let mut skipped = Vec::new();
    for raw in parity.sets {
        if raw.is_within(&claimed) {
            continue;
        }
        match RecoverySet::new(raw, inputs, &claimed, request.limits) {
            Ok(set) => {
                claimed.extend(set.files.iter().map(|file| file.name().to_string()));
                sets.push(set);
            }
            Err(Par2Error::Malformed(message)) if !is_only_set => {
                tracing::warn!(%message, "skipping a PAR2 recovery set that cannot be used");
                skipped.push(message);
            }
            Err(error) => return Err(error),
        }
    }
    if sets.is_empty() && skipped.is_empty() {
        return Err(Par2Error::Malformed("no PAR2 index file was found".into()));
    }
    let uncovered: Vec<&str> = (request.required_incomplete_names.iter())
        .map(String::as_str)
        .filter(|name| !claimed.contains(*name))
        .collect();
    if !uncovered.is_empty() {
        return Err(Par2Error::Repair(format!(
            "no complete PAR2 recovery set covers incomplete files {}",
            uncovered.join(", ")
        )));
    }
    if sets.is_empty() {
        return Err(Par2Error::Malformed(skipped.join("; ")));
    }
    Ok(sets)
}

fn check_budget(
    request: &Par2RepairRequest,
    sets: &[RecoverySet],
    parity_bytes: u64,
) -> Result<(), Par2Error> {
    let entries = request.data_files.len() + request.parity_files.len();
    if entries as u64 > request.limits.max_entries {
        return Err(limit("too many data and PAR2 files"));
    }
    let total = (sets.iter().flat_map(|set| &set.files))
        .fold(parity_bytes, |total, file| total.saturating_add(file.size));
    if total > request.limits.max_expanded_bytes {
        return Err(limit("data and PAR2 files exceed the task-wide limit"));
    }
    Ok(())
}
