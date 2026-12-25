use gpui_kit::{div, Context, IntoElement, Render, Window};

use crate::ui::frame::Page;

pub struct SettingsPage {}

impl SettingsPage {
    pub fn new(_: &mut Window, _: &mut Context<Self>) -> Self {
        Self {}
    }
}

impl Page for SettingsPage {}

impl Render for SettingsPage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
