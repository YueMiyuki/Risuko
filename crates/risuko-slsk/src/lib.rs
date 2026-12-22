mod error;
mod handle;
mod peers;
pub mod session;
pub mod shares;
mod transfer;
pub mod types;
mod uploads;
mod wire;

pub use error::SlskError;
pub use peers::BrowseStage;
pub use session::{flatten, SearchStream, Session, SessionConfig, UploadInfo, UploadState};
pub use shares::{validate_root, ShareCounts, SharedIndex};
pub use transfer::{DownloadJob, DownloadPhase};
pub use types::{
    cap_length, is_slsk_uri, parse_slsk_uri, sanitize_component, RemoteDir, RemoteFile,
    SearchResponse, SlskTarget, SCHEME,
};
