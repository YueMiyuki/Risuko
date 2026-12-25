use gpui_kit::{div, Context, IntoElement, Render, Window};
use risuko_core::settings::Setting;

pub struct Account {}

impl Account {
    pub fn new(_: &'static Setting, _: &mut Window, _: &mut Context<Self>) -> Self {
        Self {}
    }
}

impl Render for Account {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
