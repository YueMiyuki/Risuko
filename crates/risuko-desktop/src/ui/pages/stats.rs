use gpui_kit::{div, Context, IntoElement, Render, Window};

use crate::ui::frame::Page;

pub struct StatsPage {}

impl StatsPage {
    pub fn new(_: &mut Window, _: &mut Context<Self>) -> Self {
        Self {}
    }
}

impl Page for StatsPage {}

impl Render for StatsPage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
