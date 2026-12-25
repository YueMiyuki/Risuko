use gpui_kit::{Context, IntoElement, Render, Window};

use crate::ui::frame::Page;
use crate::ui::kit::Header;
use crate::ui::shared::tr;

pub struct SharePage {}

impl SharePage {
    pub fn new(_: &mut Window, _: &mut Context<Self>) -> Self {
        Self {}
    }

    pub fn open_link(&mut self, _link: &str, _: &mut Window, _: &mut Context<Self>) {}
}

impl Page for SharePage {}

impl Render for SharePage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Header::new(tr("app.nav-share", cx))
    }
}
