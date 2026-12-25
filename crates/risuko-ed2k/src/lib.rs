#![allow(clippy::too_many_arguments, clippy::type_complexity)]

pub(crate) mod chunks;
pub mod download;
pub mod kad;
pub mod parser;
pub mod partial;
pub(crate) mod peer;
pub mod protocol;
pub(crate) mod server;
pub mod server_list;
pub mod share;
pub mod types;
pub mod upload;

pub(crate) use risuko_util::md4;

pub use download::run_ed2k_download_with_proxy;
pub use parser::{is_ed2k_uri, parse_ed2k_link};
