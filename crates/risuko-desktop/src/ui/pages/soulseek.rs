use gpui_kit::{Context, IntoElement, Render, Window};

use crate::ui::frame::Page;
use crate::ui::kit::Header;
use crate::ui::shared::tr;

pub struct SoulseekPage {}

impl SoulseekPage {
    pub fn new(_: &mut Window, _: &mut Context<Self>) -> Self {
        Self {}
    }
}

impl Page for SoulseekPage {}

impl Render for SoulseekPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Header::new(tr("app.nav-soulseek", cx))
    }
}
