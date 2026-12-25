use gpui_kit::{div, Context, IntoElement, Render, Window};

use crate::ui::frame::Page;

pub struct SharePage {}

impl SharePage {
    pub fn new(_: &mut Window, _: &mut Context<Self>) -> Self {
        Self {}
    }

    pub fn open_link(&mut self, _link: &str, _: &mut Window, _: &mut Context<Self>) {}
}

impl Page for SharePage {}

impl Render for SharePage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
