use gpui_kit::{App, Window};
use risuko_core::policies::MissedTask;

pub fn open(_gid: String, _name: String, _start_at: Option<u64>, _: &mut Window, _: &mut App) {}

pub fn open_missed(_tasks: Vec<MissedTask>, _: &mut Window, _: &mut App) {}
