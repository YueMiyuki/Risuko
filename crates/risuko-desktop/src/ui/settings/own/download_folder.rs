use gpui_kit::{AppContext as _, Context, Entity, IntoElement, Render, Subscription, Window};
use risuko_core::settings::Setting;

use crate::ui::folder::{FolderChosen, FolderField};
use crate::ui::kit::Row;
use crate::ui::settings::change_one;
use crate::ui::shared::{prefs, tr};

pub struct DownloadFolder {
    setting: &'static Setting,
    field: Entity<FolderField>,
    _chosen: Subscription,
}

impl DownloadFolder {
    pub fn new(setting: &'static Setting, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let folder = prefs(cx).text(setting.key).to_string();
        let field = cx.new(|cx| FolderField::new("pref-dir", &folder, window, cx));
        let chosen = cx.subscribe(&field, |view, field, _: &FolderChosen, cx| {
            let folder = field.read(cx).path(cx);
            if !folder.is_empty() {
                change_one(view.setting.key, folder, cx);
            }
        });
        Self {
            setting,
            field,
            _chosen: chosen,
        }
    }
}

impl Render for DownloadFolder {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Row::new(tr(self.setting.label, cx)).below(self.field.clone())
    }
}
