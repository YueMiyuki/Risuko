// One queue of articles over all the files of a round, so that the connections stay
// busy across file boundaries
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use futures_util::stream::{FuturesUnordered, StreamExt};
use tokio_util::sync::CancellationToken;

use super::assembly::FileAssembly;
use super::budget::segments_in_order;
use super::claim::claim_output;
use super::client::Client;
use super::download::{Session, UsenetEvent};
use super::error::NntpError;
use super::server::Wire;
use super::sidecar::{manifest_sha256, partial_path};
use crate::engine::task::UsenetTaskSegment;

// Each open file holds two descriptors, and a process may have no more than 256 at a time
const MAX_OPEN_FILES: usize = 16;

struct OpenFile<'a> {
    assembly: FileAssembly<'a>,
    outstanding: usize,
    was_finished: bool,
}

#[derive(Default)]
struct Round<'a> {
    queue: VecDeque<(usize, &'a UsenetTaskSegment)>,
    open: HashMap<usize, OpenFile<'a>>,
}

impl<'a> Session<'a> {
    fn client(&self) -> Client {
        Client::new(
            self.providers.clone(),
            Wire {
                capacity: self.capacity.clone(),
                resolver: self.resolver.clone(),
                proxy: self.proxy.clone(),
                throttle: self.job.throttle.clone(),
                received: self.received.clone(),
                connections: self.job.progress.connections.clone(),
                cancel: self.job.cancel.child_token(),
                workers: Default::default(),
            },
        )
    }

    pub(super) async fn fetch_files(&mut self, indices: &[usize]) -> Result<(), String> {
        let client = self.client();
        let mut round = Round::default();
        let result = self.run_round(&client, &mut round, indices).await;
        client.close().await;
        for (index, mut file) in round.open {
            if let Err(error) = file.assembly.checkpoint(false).await {
                tracing::warn!(%error, "Usenet progress was not saved");
            }
            if file.was_finished {
                self.tell(index, file.assembly.output(), false);
            }
        }
        result
    }

    async fn run_round(
        &mut self,
        client: &Client,
        round: &mut Round<'a>,
        indices: &[usize],
    ) -> Result<(), String> {
        let cancel: CancellationToken = self.job.cancel.clone();
        let completed = Arc::clone(&self.job.progress.completed);
        let cancelled = || "Download cancelled".to_string();
        let mut waiting = indices.iter().peekable();
        let mut fetching = FuturesUnordered::new();
        loop {
            // Asked for again each time, a backup may have taken over with more connections
            while fetching.len() < client.window() {
                if let Some((index, segment)) = round.queue.pop_front() {
                    fetching.push(async move {
                        let answer = client.article(&segment.message_id).await;
                        (index, segment, answer)
                    });
                    continue;
                }
                let has_room = round.open.len() < MAX_OPEN_FILES;
                let Some(&index) = waiting.next_if(|_| has_room) else {
                    break;
                };
                if cancel.is_cancelled() {
                    return Err(cancelled());
                }
                self.open_file(round, index).await?;
            }
            let next = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(cancelled()),
                next = fetching.next() => next,
            };
            let Some((index, segment, answer)) = next else {
                return Ok(());
            };
            let Some(file) = round.open.get_mut(&index) else {
                continue;
            };
            match answer {
                Ok(part) => {
                    file.assembly.write(segment, part, &mut self.budget).await?;
                    completed.fetch_add(segment.bytes, Ordering::Relaxed);
                }
                Err(NntpError::ArticleUnavailable { .. } | NntpError::ArticleCorrupt { .. }) => {
                    file.assembly.miss(segment);
                }
                Err(error) => return Err(error.to_string()),
            }
            file.outstanding -= 1;
            if file.outstanding == 0 {
                if let Some(file) = round.open.remove(&index) {
                    self.finish_file(index, file).await?;
                }
            }
        }
    }

    async fn open_file(&mut self, round: &mut Round<'a>, index: usize) -> Result<(), String> {
        let metadata = self.metadata;
        let segments = segments_in_order(&metadata.files[index].segments)?;
        let manifest = manifest_sha256(&segments);
        let name = &self.names[index];
        let mut claim = claim_output(&self.destination, name, &manifest).await?;
        let output = claim.output.clone();
        claim.was_finished = tokio::fs::metadata(&output).await.is_ok()
            && !tokio::fs::try_exists(partial_path(&output))
                .await
                .unwrap_or(true);
        let was_finished = claim.was_finished;
        if !was_finished {
            self.tell(index, &output, false);
        }
        let assembly = match FileAssembly::open(claim, segments, &mut self.budget).await {
            Ok(assembly) => assembly,
            Err(error) => {
                if was_finished {
                    self.tell(index, &output, false);
                }
                return Err(error);
            }
        };
        self.job
            .progress
            .completed
            .fetch_add(assembly.restored_bytes(), Ordering::Relaxed);
        let missing = assembly.missing();
        let file = OpenFile {
            assembly,
            outstanding: missing.len(),
            was_finished,
        };
        if missing.is_empty() {
            return self.finish_file(index, file).await;
        }
        round.open.insert(index, file);
        round
            .queue
            .extend(missing.into_iter().map(|segment| (index, segment)));
        Ok(())
    }

    async fn finish_file(&mut self, index: usize, file: OpenFile<'a>) -> Result<(), String> {
        let output = file.assembly.output().to_path_buf();
        let assembled = match file.assembly.finish().await {
            Ok(assembled) => assembled,
            Err(error) => {
                if file.was_finished {
                    self.tell(index, &output, false);
                }
                return Err(error);
            }
        };
        if assembled.is_complete {
            self.tell(index, &output, true);
        } else if file.was_finished {
            self.tell(index, &output, false);
        }
        self.files.insert(index, assembled);
        Ok(())
    }

    pub(super) fn tell(&self, index: usize, path: &std::path::Path, is_finished: bool) {
        self.notify(UsenetEvent::Output {
            index,
            path: path.to_path_buf(),
            is_finished,
        });
    }
}
