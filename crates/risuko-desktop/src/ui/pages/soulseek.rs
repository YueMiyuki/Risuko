use gpui_kit::{div, Context, IntoElement, Render, Window};

use crate::ui::frame::Page;

pub struct SoulseekPage {}

impl SoulseekPage {
    pub fn new(_: &mut Window, _: &mut Context<Self>) -> Self {
        Self {}
    }
}

impl Page for SoulseekPage {}

impl Render for SoulseekPage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
