use gpui_kit::{div, Context, IntoElement, Render, Window};

use crate::ui::frame::Page;

pub struct HealthPage {}

impl HealthPage {
    pub fn new(_: &mut Window, _: &mut Context<Self>) -> Self {
        Self {}
    }
}

impl Page for HealthPage {}

impl Render for HealthPage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
