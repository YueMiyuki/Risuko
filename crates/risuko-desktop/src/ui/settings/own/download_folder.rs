use gpui_kit::{AppContext as _, Context, Entity, IntoElement, Render, Subscription, Window};
use risuko_core::settings::Setting;

use crate::ui::folder::{FolderChosen, FolderField};
use crate::ui::kit::Row;
use crate::ui::settings::change_one;
use crate::ui::shared::{prefs, tr, AskCore as _};

pub struct DownloadFolder {
    setting: &'static Setting,
    field: Entity<FolderField>,
    _chosen: Subscription,
}

impl DownloadFolder {
    pub fn new(setting: &'static Setting, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let folder = prefs(cx).text(setting.key).to_string();
        let field = cx.new(|cx| FolderField::new("pref-dir", &folder, window, cx));
        let chosen = cx.subscribe_in(
            &field,
            window,
            |view, field, _: &FolderChosen, window, cx| {
                let folder = field.read(cx).path(cx);
                let saved = prefs(cx).text(view.setting.key).to_string();
                if folder.is_empty() {
                    field.update(cx, |field, cx| field.set(&saved, window, cx));
                } else if folder != saved {
                    change_one(view.setting.key, folder.clone(), cx);
                    let work = |core: std::sync::Arc<risuko_core::RisukoCore>| async move {
                        core.record_history_directory(&folder).await
                    };
                    cx.try_ask(window, work, |_, (), _, _| {});
                }
            },
        );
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
