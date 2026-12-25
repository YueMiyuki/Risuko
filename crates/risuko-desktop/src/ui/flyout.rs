use gpui_kit::{div, Context, IntoElement, Render, Window};

pub struct Flyout {}

impl Flyout {
    pub fn new(_: &mut Window, _: &mut Context<Self>) -> Self {
        Self {}
    }
}

impl Render for Flyout {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
