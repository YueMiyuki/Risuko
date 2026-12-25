use gpui_kit::{App, Window};

pub struct Challenge {
    pub gid: String,
    pub name: String,
    pub host: String,
    pub url: String,
    pub was_retried: bool,
}

pub fn open(_: Challenge, _: &mut Window, _: &mut App) {}
