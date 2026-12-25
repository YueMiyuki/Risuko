use std::path::PathBuf;

use gpui_kit::{App, Window};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Default)]
pub struct Seed {
    pub links: Vec<String>,
    pub files: Vec<PathBuf>,
    pub picks_files: bool,
    pub name: Option<String>,
    pub options: Map<String, Value>,
}

pub fn open(_: Seed, _: &mut Window, _: &mut App) {}
