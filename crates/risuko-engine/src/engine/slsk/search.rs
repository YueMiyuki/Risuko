use std::sync::Arc;
use std::time::{Duration, Instant};

use risuko_slsk::SearchResponse;
use risuko_util::sync::Mutex;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::json::{compact_file, file_json, response_json};
use super::SlskRuntime;

const SEARCH_MAX_WAIT: Duration = Duration::from_secs(60);
const SEARCH_MAX_FILES: usize = 2000;
const SEARCH_RUN: Duration = Duration::from_secs(90);
const SEARCH_MAX_RESPONSES: usize = 6000;
const SEARCH_MAX_TOTAL_FILES: usize = 80_000;
const SEARCH_KEEP: usize = 6;
const POLL_BATCH: usize = 250;

#[derive(Clone, Copy)]
enum SearchState {
    Running,
    Finished,
    Stopped,
}

struct SearchRun {
    query: String,
    state: SearchState,
    responses: Vec<SearchResponse>,
    files: usize,
    started: Instant,
    cancel: CancellationToken,
}

#[derive(Default)]
pub(super) struct SearchBook {
    next: u64,
    runs: Vec<(u64, Arc<Mutex<SearchRun>>)>,
}

impl SearchBook {
    fn add(&mut self, query: &str, cancel: CancellationToken) -> (u64, Arc<Mutex<SearchRun>>) {
        let run = Arc::new(Mutex::new(SearchRun {
            query: query.trim().to_string(),
            state: SearchState::Running,
            responses: Vec::new(),
            files: 0,
            started: Instant::now(),
            cancel,
        }));
        self.next += 1;
        self.runs.push((self.next, run.clone()));
        while self.runs.len() > SEARCH_KEEP {
            let (_, old) = self.runs.remove(0);
            old.lock().cancel.cancel();
        }
        (self.next, run)
    }

    fn run(&self, id: u64) -> Option<Arc<Mutex<SearchRun>>> {
        self.runs
            .iter()
            .find(|(run_id, _)| *run_id == id)
            .map(|(_, run)| run.clone())
    }
}

impl SlskRuntime {
    pub async fn search(&self, query: &str, wait: Duration, limit: usize) -> Result<Value, String> {
        let session = self.session().await?;
        let mut stream = session.search(query).map_err(|error| error.to_string())?;
        let deadline = tokio::time::Instant::now() + wait.min(SEARCH_MAX_WAIT);
        let limit = limit.clamp(1, SEARCH_MAX_FILES);
        let mut results = Vec::new();
        let mut files = 0usize;
        while files < limit {
            let next = tokio::select! {
                biased;
                () = self.closed.cancelled() => break,
                res = tokio::time::timeout_at(deadline, stream.rx.recv()) => res,
            };
            let Ok(Some(mut response)) = next else {
                break;
            };
            response.files.truncate(limit - files);
            files += response.files.len();
            results.push(response_json(&response, |file| {
                file_json(&response.username, file)
            }));
        }
        Ok(json!({ "query": query, "results": results, "files": files }))
    }

    pub async fn start_search(&self, query: &str) -> Result<u64, String> {
        let session = self.session().await?;
        let mut stream = session.search(query).map_err(|error| error.to_string())?;
        let cancel = self.closed.child_token();
        let (id, run) = self.searches.lock().add(query, cancel.clone());
        tokio::spawn(async move {
            let deadline = tokio::time::sleep(SEARCH_RUN);
            tokio::pin!(deadline);
            let end = loop {
                tokio::select! {
                    () = &mut deadline => break SearchState::Finished,
                    () = cancel.cancelled() => break SearchState::Stopped,
                    response = stream.rx.recv() => {
                        let Some(response) = response else {
                            break SearchState::Finished;
                        };
                        if !run.lock().take(response) {
                            break SearchState::Finished;
                        }
                    }
                }
            };
            run.lock().state = end;
        });
        Ok(id)
    }

    pub fn poll_search(&self, id: u64, cursor: usize) -> Result<Value, String> {
        let run = self
            .searches
            .lock()
            .run(id)
            .ok_or_else(|| "That search is no longer available".to_string())?;
        let run = run.lock();
        let start = cursor.min(run.responses.len());
        let end = (start + POLL_BATCH).min(run.responses.len());
        let results: Vec<Value> = run.responses[start..end]
            .iter()
            .map(|response| response_json(response, compact_file))
            .collect();
        Ok(json!({
            "id": id,
            "query": run.query,
            "state": match run.state {
                SearchState::Running => "running",
                SearchState::Finished => "finished",
                SearchState::Stopped => "stopped",
            },
            "elapsed": run.started.elapsed().as_secs(),
            "responses": run.responses.len(),
            "files": run.files,
            "next": end,
            "results": results,
        }))
    }

    pub fn stop_search(&self, id: u64, remove: bool) -> bool {
        let mut book = self.searches.lock();
        let Some(run) = book.run(id) else {
            return false;
        };
        run.lock().cancel.cancel();
        if remove {
            book.runs.retain(|(run_id, _)| *run_id != id);
        }
        true
    }
}

impl SearchRun {
    fn take(&mut self, mut response: SearchResponse) -> bool {
        if self.files >= SEARCH_MAX_TOTAL_FILES || self.responses.len() >= SEARCH_MAX_RESPONSES {
            return false;
        }
        response.files.truncate(SEARCH_MAX_TOTAL_FILES - self.files);
        self.files += response.files.len();
        self.responses.push(response);
        true
    }
}
