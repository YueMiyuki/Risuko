#[cfg(not(target_os = "android"))]
pub mod cli;
pub mod cloud_auth;
pub mod cloud_sync;
pub mod completion_script;
pub mod config_keys;
pub mod cookie_ops;
pub mod facade;
pub mod health;
pub mod i18n;
pub mod logging;
pub mod parsers;
pub mod paths;
pub mod preferences;
pub mod runtime_policies;
pub mod search_index;
pub mod share_service;
pub mod slsk_ops;
pub mod slsk_view;
pub mod stats_timeline;
pub mod storage;
pub mod theme;
pub mod torrent_ops;
pub mod upload_ops;
pub mod usenet_ops;
pub mod utils;
pub mod vault;

pub use facade::{
    BatchAddResult, RisukoCore, TaskCounts, TaskDetailSnapshot, TaskListSnapshot, TaskSortBy,
    TaskViewFilter,
};
pub use risuko_engine::engine;

// The engine is one per process, so tests that start it or read its state take turns
#[cfg(test)]
pub(crate) static ENGINE_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
