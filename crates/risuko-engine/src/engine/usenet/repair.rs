use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::download::{Session, UsenetDownloadError, UsenetEvent};
use super::volumes::pick_recovery_volumes;
use crate::engine::task::UsenetRepairFailure;
use crate::engine::usenet::par2::{
    verify_or_repair_with_cancel, Par2Error, Par2InputFile, Par2RepairRequest, Par2RepairResult,
    VerifyMemo,
};

const WARNING_PAR2_UNVERIFIED: &str = "par2-unverified";
const TIME_LIMIT: &str = "archive limit: Usenet task exceeded the active-time limit";
// The list goes into the task's error and into the session file
const LISTED_UNAVAILABLE: usize = 10;

#[derive(Default)]
pub(super) struct Checked {
    pub(super) repaired: Vec<PathBuf>,
    pub(super) unverified_warning: Option<&'static str>,
}

impl Session<'_> {
    pub(super) async fn verify_and_repair(
        &mut self,
        mut deferred: Vec<usize>,
    ) -> Result<Checked, UsenetDownloadError> {
        let started = Instant::now();
        let memo = Arc::new(VerifyMemo::default());
        loop {
            let needs_repair = (self.files.iter())
                .any(|(&index, file)| !self.is_parity(index) && !file.is_complete);
            let request = self.par2_request(started);
            let unavailable = self.unavailable();
            if request.parity_files.is_empty() {
                if !needs_repair {
                    return Ok(Checked::default());
                }
                if self.fetch_volumes(&mut deferred, 1).await? {
                    continue;
                }
                return Err(self.cannot_repair(&unavailable));
            }
            if request.data_files.is_empty() {
                return Ok(Checked::default());
            }
            self.notify(UsenetEvent::Stage(if needs_repair {
                "repairing"
            } else {
                "verifying"
            }));
            let outcome = self.run_par2(request, &memo, started).await;
            // Also the sets that went well before a later one failed
            let persisted = self.keep_repaired(&memo.take_promoted()).await;
            let error = match outcome {
                Ok(Ok(result)) => {
                    persisted?;
                    self.check_coverage(&result, &unavailable)?;
                    return Ok(Checked {
                        repaired: result.promoted_outputs,
                        unverified_warning: None,
                    });
                }
                Ok(Err(Par2Error::InsufficientRecovery { needed, available })) => {
                    if !deferred.is_empty() {
                        persisted?;
                        let short = needed.saturating_sub(available);
                        if self.fetch_volumes(&mut deferred, short).await? {
                            continue;
                        }
                    }
                    return Err(UsenetDownloadError {
                        repair_failure: Some(UsenetRepairFailure {
                            needed_blocks: needed,
                            available_blocks: available,
                            partials_retained: true,
                        }),
                        ..with_unavailable(
                            Par2Error::InsufficientRecovery { needed, available }.to_string(),
                            &unavailable,
                        )
                    });
                }
                Ok(Err(Par2Error::UnusableNames(reason))) if !needs_repair => {
                    persisted?;
                    tracing::warn!("PAR2 verification skipped: {reason}");
                    return Ok(Checked {
                        repaired: Vec::new(),
                        unverified_warning: Some(WARNING_PAR2_UNVERIFIED),
                    });
                }
                Ok(Err(error)) => with_unavailable(error.to_string(), &unavailable),
                Err(error) => error.into(),
            };
            if let Err(persist_error) = persisted {
                tracing::warn!(%persist_error, "failed to persist partial PAR2 repair state");
            }
            return Err(error);
        }
    }

    fn par2_request(&self, started: Instant) -> Par2RepairRequest {
        let mut data_files = Vec::new();
        let mut parity_files = Vec::new();
        let mut required_incomplete_names = BTreeSet::new();
        for (&index, file) in &self.files {
            if self.is_parity(index) {
                if file.is_complete {
                    parity_files.push(file.output.clone());
                }
                continue;
            }
            if !file.is_complete {
                required_incomplete_names.insert(self.names[index].clone());
            }
            data_files.push(Par2InputFile {
                manifest_name: self.names[index].clone(),
                source_path: file.source_path(),
                output_path: file.output.clone(),
                expected_size: file.expected_size,
                listed_bytes: self.listed_bytes(index),
            });
        }
        Par2RepairRequest {
            destination: self.destination.clone(),
            data_files,
            parity_files,
            required_incomplete_names,
            limits: self.limits,
            active_started_at: Some(Instant::now()),
            active_elapsed_before_repair: Some(started.elapsed()),
        }
    }

    fn unavailable(&self) -> String {
        let lost = (self.files.iter()).filter(|(_, file)| !file.unavailable.is_empty());
        let mut listed: Vec<String> = (lost.clone().take(LISTED_UNAVAILABLE))
            .map(|(&index, file)| {
                let shown = file.unavailable.len().min(LISTED_UNAVAILABLE);
                let numbers = &file.unavailable[..shown];
                match file.unavailable.len() - shown {
                    0 => format!("{}:{numbers:?}", self.names[index]),
                    more => format!("{}:{numbers:?} and {more} more", self.names[index]),
                }
            })
            .collect();
        let more = lost.count().saturating_sub(LISTED_UNAVAILABLE);
        if more > 0 {
            listed.push(format!("{more} more files"));
        }
        listed.join(", ")
    }

    fn cannot_repair(&self, unavailable: &str) -> UsenetDownloadError {
        let has_parity = (0..self.names.len()).any(|index| self.is_parity(index));
        let reason = if has_parity {
            "PAR2 repair failed: no complete parity files are available"
        } else {
            "Articles are missing from all providers and the NZB has no PAR2 recovery data"
        };
        with_unavailable(reason.to_string(), unavailable)
    }

    async fn fetch_volumes(
        &mut self,
        deferred: &mut Vec<usize>,
        blocks_needed: u32,
    ) -> Result<bool, String> {
        let picks = pick_recovery_volumes(deferred, &self.names, blocks_needed);
        if picks.is_empty() {
            return Ok(false);
        }
        deferred.retain(|index| !picks.contains(index));
        let bytes = picks.iter().fold(0u64, |sum, &index| {
            sum.saturating_add(self.listed_bytes(index))
        });
        self.job.progress.total.fetch_add(bytes, Ordering::Relaxed);
        self.fetch_files(&picks).await?;
        Ok(true)
    }

    // The outer error is the task's own: it was cancelled or ran out of time
    async fn run_par2(
        &self,
        request: Par2RepairRequest,
        memo: &Arc<VerifyMemo>,
        started: Instant,
    ) -> Result<Result<Par2RepairResult, Par2Error>, String> {
        let cancel = self.job.cancel.child_token();
        let limit = Duration::from_secs(self.limits.max_active_seconds);
        let remaining = limit.saturating_sub(started.elapsed());
        let (worker_cancel, memo) = (cancel.clone(), memo.clone());
        let mut worker = tokio::task::spawn_blocking(move || {
            verify_or_repair_with_cancel(&request, &memo, Some(&worker_cancel))
        });
        let stopped = tokio::select! {
            _ = self.job.cancel.cancelled() => "Download cancelled",
            joined = tokio::time::timeout(remaining, &mut worker) => match joined {
                Ok(joined) => {
                    return joined.map_err(|error| format!("PAR2 repair worker failed: {error}"));
                }
                Err(_) => TIME_LIMIT,
            },
        };
        // It may be writing, the task does not end before it has stopped
        cancel.cancel();
        let _ = worker.await;
        Err(stopped.to_string())
    }

    async fn keep_repaired(&mut self, promoted: &[PathBuf]) -> Result<(), String> {
        for (position, output) in promoted.iter().enumerate() {
            let Some((&index, file)) = self.files.iter().find(|(_, f)| &f.output == output) else {
                continue;
            };
            if let Err(error) = file.mark_repaired().await {
                // Without the record a new run could not resume beside these outputs
                for output in &promoted[position..] {
                    let unmarked = self.files.values().find(|f| &f.output == output);
                    if unmarked.is_some_and(|file| !file.is_complete) {
                        let _ = tokio::fs::remove_file(output).await;
                    }
                }
                return Err(format!("persist PAR2 repair resume metadata: {error}"));
            }
            if !file.is_complete {
                if let Err(error) = tokio::fs::remove_file(file.part_path()).await {
                    if error.kind() != std::io::ErrorKind::NotFound {
                        tracing::warn!(%error, "repaired Usenet part retained because cleanup failed");
                    }
                }
            }
            self.tell(index, output, true);
        }
        Ok(())
    }

    fn check_coverage(
        &self,
        result: &Par2RepairResult,
        unavailable: &str,
    ) -> Result<(), UsenetDownloadError> {
        let unrepaired: Vec<&str> = (self.files.iter())
            .filter(|(&index, file)| {
                !self.is_parity(index)
                    && !file.is_complete
                    && !result.promoted_outputs.contains(&file.output)
            })
            .map(|(&index, _)| self.names[index].as_str())
            .collect();
        if unrepaired.is_empty() {
            return Ok(());
        }
        let message = format!(
            "PAR2 repair failed: no recovery set covers incomplete files {}",
            unrepaired.join(", ")
        );
        Err(with_unavailable(message, unavailable))
    }
}

fn with_unavailable(reason: String, unavailable: &str) -> UsenetDownloadError {
    format!("{reason}; unavailable segments: {unavailable}").into()
}
