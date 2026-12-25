use gpui_kit::{div, Context, IntoElement, Render, Window};
use risuko_core::settings::Setting;

pub struct Sinks {}

impl Sinks {
    pub fn new(_: &'static Setting, _: &mut Window, _: &mut Context<Self>) -> Self {
        Self {}
    }
}

impl Render for Sinks {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
