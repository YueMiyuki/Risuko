use gpui_kit::{div, Context, IntoElement, Render, Window};
use risuko_core::settings::Setting;

pub struct UserAgent {}

impl UserAgent {
    pub fn new(_: &'static Setting, _: &mut Window, _: &mut Context<Self>) -> Self {
        Self {}
    }
}

impl Render for UserAgent {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
