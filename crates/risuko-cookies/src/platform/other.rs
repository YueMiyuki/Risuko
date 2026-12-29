use std::path::Path;

use super::Key;
use crate::chromium::Browser;

pub(crate) fn load_key(_browser: &Browser, _local_state: Option<&Path>) -> Key {
    Err("unsupported platform".to_string())
}

pub(crate) fn decrypt<'a>(
    _encrypted: &[u8],
    key: &dyn Fn() -> Result<&'a [u8], String>,
) -> Result<Vec<u8>, String> {
    key().map(<[u8]>::to_vec)
}
