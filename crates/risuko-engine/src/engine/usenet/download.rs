use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde_json::{Map, Value};

use super::assembly::Assembled;
use super::budget::{article_bytes, SizeBudget};
use super::capacity::ProviderConnectionCapacityRegistry;
use super::cleanup::CleanupMode;
use super::credentials::UsenetCredentialResolver;
use super::limits::{validate_limits_override_value, ArchiveLimits};
use super::profile::profiles_from_options;
use super::providers::Providers;
use super::sidecar::{partial_path, resume_sidecar_path};
use super::volumes::{deferred_par2_volumes, file_role, FileRole};
use crate::engine::job::Job;
use crate::engine::task::{UsenetRepairFailure, UsenetTaskData};
use crate::traits::cleanup_stale_atomic_write_files;

const WARNING_CLEANUP_INCOMPLETE: &str = "cleanup-incomplete";

pub(crate) struct UsenetDownloadOutput {
    pub(crate) path: PathBuf,
    pub(crate) outputs: Vec<(usize, PathBuf)>,
    pub(crate) warning: Option<&'static str>,
}

#[derive(Debug)]
pub(crate) struct UsenetDownloadError {
    pub(super) message: String,
    pub(super) repair_failure: Option<UsenetRepairFailure>,
}

impl UsenetDownloadError {
    pub(crate) fn repair_failure(&self) -> Option<&UsenetRepairFailure> {
        self.repair_failure.as_ref()
    }
}

impl From<String> for UsenetDownloadError {
    fn from(message: String) -> Self {
        Self {
            message,
            repair_failure: None,
        }
    }
}

impl fmt::Display for UsenetDownloadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum UsenetEvent {
    Stage(&'static str),
    Output {
        index: usize,
        path: PathBuf,
        is_finished: bool,
    },
}

type EventSender = tokio::sync::mpsc::UnboundedSender<UsenetEvent>;

pub(super) struct Session<'a> {
    pub(super) job: &'a Job,
    pub(super) metadata: &'a UsenetTaskData,
    // The safe file name of every file of the post
    pub(super) names: Vec<String>,
    pub(super) destination: PathBuf,
    pub(super) limits: ArchiveLimits,
    pub(super) budget: SizeBudget,
    pub(super) providers: Arc<Providers>,
    pub(super) proxy: Option<risuko_http::ProxyConnector>,
    pub(super) resolver: Arc<dyn UsenetCredentialResolver>,
    pub(super) capacity: Arc<ProviderConnectionCapacityRegistry>,
    pub(super) received: Arc<AtomicU64>,
    events: Option<EventSender>,
    pub(super) files: BTreeMap<usize, Assembled>,
}

impl Session<'_> {
    pub(super) fn notify(&self, event: UsenetEvent) {
        if let Some(events) = &self.events {
            let _ = events.send(event);
        }
    }

    pub(super) fn listed_bytes(&self, index: usize) -> u64 {
        (self.metadata.files[index].segments.iter())
            .fold(0, |sum, segment| sum.saturating_add(segment.bytes))
    }

    pub(super) fn is_parity(&self, index: usize) -> bool {
        file_role(&self.names[index]) != FileRole::Data
    }

    async fn has_local_state(&self, name: &str) -> bool {
        let output = self.destination.join(name);
        for path in [resume_sidecar_path(&output), partial_path(&output), output] {
            if tokio::fs::try_exists(&path).await.unwrap_or(false) {
                return true;
            }
        }
        false
    }

    // Recovery volumes wait, unless an earlier run already began with them
    async fn run(&mut self) -> Result<Option<&'static str>, UsenetDownloadError> {
        let waiting = deferred_par2_volumes(&self.names);
        let mut first = Vec::new();
        let mut deferred = Vec::new();
        for (index, name) in self.names.iter().enumerate() {
            if waiting.contains(&index) && !self.has_local_state(name).await {
                deferred.push(index);
            } else {
                first.push(index);
            }
        }
        let total = first.iter().fold(0u64, |sum, &index| {
            sum.saturating_add(self.listed_bytes(index))
        });
        self.job.progress.total.store(total, Ordering::Relaxed);
        self.notify(UsenetEvent::Stage("fetching"));
        self.fetch_files(&first).await?;
        let checked = self.verify_and_repair(deferred).await?;
        let progress = &self.job.progress;
        let total = progress.total.load(Ordering::Relaxed);
        progress.completed.store(total, Ordering::Relaxed);
        if checked.unverified_warning.is_some() {
            return Ok(checked.unverified_warning);
        }
        Ok(self.clean_up(&checked.repaired))
    }

    fn clean_up(&self, repaired: &[PathBuf]) -> Option<&'static str> {
        let configured =
            self.metadata.options.cleanup_mode.as_deref().or_else(|| {
                (self.job.options().get("usenet-cleanup-mode")).and_then(Value::as_str)
            });
        let is_only_parity = self.files.keys().all(|&index| self.is_parity(index));
        if is_only_parity || CleanupMode::from_setting(configured) == CleanupMode::KeepAll {
            return None;
        }
        let used_up = (self.files.iter())
            .filter(|(&index, file)| {
                self.is_parity(index) && (file.is_complete || repaired.contains(&file.output))
            })
            // The resume file goes too, or a new run would take the set for one already begun
            .flat_map(|(_, file)| {
                [
                    file.output.clone(),
                    file.part_path(),
                    file.sidecar_path.clone(),
                ]
            });
        let mut warning = None;
        for path in used_up {
            match std::fs::remove_file(&path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    tracing::warn!(path = %path.display(), %error, "Usenet cleanup was incomplete");
                    warning = Some(WARNING_CLEANUP_INCOMPLETE);
                }
                _ => {}
            }
        }
        warning
    }
}

fn limits_for(
    metadata: &UsenetTaskData,
    options: &Map<String, Value>,
) -> Result<ArchiveLimits, String> {
    let defaults = ArchiveLimits::platform_defaults();
    let value =
        (metadata.options.archive_limits.as_ref()).or_else(|| options.get("usenet-archive-limits"));
    let Some(value) = value else {
        return Ok(defaults);
    };
    validate_limits_override_value(defaults, value)
        .map_err(|error| format!("Invalid Usenet archive limits: {error:?}"))
}

pub(crate) async fn run_usenet_download(
    job: &Job,
    metadata: &UsenetTaskData,
    received: Arc<AtomicU64>,
    resolver: Arc<dyn UsenetCredentialResolver>,
    capacity: Arc<ProviderConnectionCapacityRegistry>,
    events: Option<EventSender>,
) -> Result<UsenetDownloadOutput, UsenetDownloadError> {
    let options = job.options();
    let mut profiles = profiles_from_options(options)?;
    if let Some(selected) = metadata.options.profile_id.as_deref() {
        profiles.retain(|profile| profile.id == selected);
        if profiles.is_empty() {
            return Err(format!("Usenet provider profile {selected:?} is unavailable").into());
        }
    }
    let providers = Arc::new(Providers::new(profiles)?);
    let limits = limits_for(metadata, options)?;
    let proxy = crate::engine::util::http_proxy_from_options(options)?;
    article_bytes(metadata.files.iter().flat_map(|file| &file.segments))?;
    let destination = PathBuf::from(&job.dir);
    tokio::fs::create_dir_all(&destination)
        .await
        .map_err(|error| format!("create Usenet destination: {error}"))?;
    let folder = destination.clone();
    let _ = tokio::task::spawn_blocking(move || cleanup_stale_atomic_write_files(&folder)).await;

    let mut session = Session {
        job,
        metadata,
        names: (metadata.files.iter())
            .map(|file| crate::engine::util::safe_filename(&file.name, "download"))
            .collect(),
        destination,
        limits,
        budget: SizeBudget::new(limits),
        providers,
        proxy,
        resolver,
        capacity,
        received,
        events,
        files: BTreeMap::new(),
    };
    let warning = session.run().await?;
    session.notify(UsenetEvent::Stage("complete"));
    Ok(UsenetDownloadOutput {
        path: (session.files.values().next())
            .map_or_else(|| session.destination.clone(), |file| file.output.clone()),
        outputs: (session.files.iter())
            .map(|(&index, file)| (index, file.output.clone()))
            .collect(),
        warning,
    })
}

#[cfg(test)]
mod tests;
