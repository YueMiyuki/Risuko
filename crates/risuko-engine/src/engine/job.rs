use std::sync::atomic::{AtomicU32, AtomicU64};
use std::sync::Arc;

use risuko_util::limiter::Throttle;
use risuko_util::sync::Mutex;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::error_code::ErrorCode;
use super::options::EngineOptions;

#[derive(Clone, Default)]
pub struct Progress {
    pub total: Arc<AtomicU64>,
    pub completed: Arc<AtomicU64>,
    pub speed: Arc<AtomicU64>,
    pub connections: Arc<AtomicU32>,
}

impl Progress {
    pub fn resuming(total: u64, completed: u64) -> Self {
        Self {
            total: Arc::new(total.into()),
            completed: Arc::new(completed.into()),
            ..Self::default()
        }
    }
}

#[derive(Clone)]
pub struct Job {
    pub gid: String,
    pub uris: Vec<String>,
    pub dir: String,
    pub out: String,
    pub options: Arc<EngineOptions>,
    pub progress: Progress,
    pub cancel: CancellationToken,
    pub throttle: Throttle,
    pub taken_name: Arc<Mutex<Option<String>>>,
    pub reserved_parts: Vec<String>,
}

impl Job {
    pub fn new(uris: Vec<String>, dir: &str, options: Map<String, Value>) -> Self {
        Self {
            gid: String::new(),
            uris,
            dir: dir.to_string(),
            out: String::new(),
            options: Arc::new(EngineOptions { global: options }),
            progress: Progress::default(),
            cancel: CancellationToken::new(),
            throttle: Throttle::unlimited(),
            taken_name: Arc::default(),
            reserved_parts: Vec::new(),
        }
    }

    pub fn uri(&self) -> &str {
        self.uris.first().map_or("", String::as_str)
    }

    pub fn options(&self) -> &Map<String, Value> {
        &self.options.global
    }
}

#[derive(Debug)]
pub struct Failure {
    pub message: String,
    pub code: Option<ErrorCode>,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self {
            message,
            code: None,
        }
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}
