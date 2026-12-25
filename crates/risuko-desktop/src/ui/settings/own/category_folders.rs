use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::{
    div, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::ltr_value;
use risuko_core::settings::Setting;
use serde_json::{Map, Value};

use crate::ui::kit::{Btn, Group, Row, TextStyle as _};
use crate::ui::settings::change_one;
use crate::ui::shared::{i18n, prefs, tr};
use crate::ui::spacing::gap;
use crate::ui::system::{pick, Pick};
use crate::ui::theme::Palette;

const CATEGORIES: [&str; 6] = [
    "music",
    "video",
    "image",
    "document",
    "compressed",
    "program",
];

pub struct CategoryFolders {
    setting: &'static Setting,
}

impl CategoryFolders {
    pub fn new(setting: &'static Setting, _: &mut Window, _: &mut Context<Self>) -> Self {
        Self { setting }
    }

    fn folders(&self, cx: &Context<Self>) -> Map<String, Value> {
        let stored = prefs(cx)
            .get(self.setting.key)
            .and_then(Value::as_object)
            .cloned();
        stored.unwrap_or_default()
    }

    // No folder leaves the category in the default one
    fn set(&mut self, category: &str, folder: Option<PathBuf>, cx: &mut Context<Self>) {
        let mut folders = self.folders(cx);
        match folder {
            Some(folder) => {
                let folder = folder.to_string_lossy().into_owned();
                folders.insert(category.to_string(), folder.into())
            }
            None => folders.remove(category),
        };
        let key = self.setting.key;
        cx.defer(move |cx| change_one(key, folders, cx));
        cx.notify();
    }

    fn row(&self, category: &'static str, cx: &mut Context<Self>) -> Row {
        let p = Palette::current(cx);
        let folders = self.folders(cx);
        let folder = folders.get(category).and_then(Value::as_str);
        let folder = folder.filter(|folder| !folder.trim().is_empty());
        let shown = match folder {
            Some(folder) => ltr_value(i18n(cx).locale(), folder),
            None => "\u{2014}".to_string(),
        };
        let id = |part: &str| SharedString::from(format!("category-{category}-{part}"));
        let path = div()
            .id(id("path"))
            .flex_1()
            .min_w_0()
            // The end of a path names the folder
            .truncate()
            .text_ellipsis_start()
            .text_end(cx)
            .note(&p)
            .child(shown)
            .test_support();
        let browse = Btn::icon(id("browse"), IconName::FolderOpen, tr("app.browse", cx)).on_click(
            cx.listener(move |_, _, window, cx| {
                let view = cx.weak_entity();
                pick(Pick::Folder, window, cx, move |paths, _, cx| {
                    let folder = paths.into_iter().next();
                    let _ = view.update(cx, |view, cx| view.set(category, folder, cx));
                });
            }),
        );
        // Hidden and still in place, so that the browse buttons line up
        let clear = Btn::icon(id("clear"), IconName::X, tr("app.reset", cx))
            .on_click(cx.listener(move |view, _, _, cx| view.set(category, None, cx)));
        let clear = div().child(clear);
        let clear = if folder.is_some() {
            clear
        } else {
            clear.invisible()
        };
        let control = h_flex()
            .flex_row_dir(cx)
            .flex_1()
            .min_w_0()
            .justify_flex_end()
            .gap(gap::BOUND)
            .child(path)
            .child(browse)
            .child(clear);
        let label = tr(&format!("preferences.file-category-{category}"), cx);
        Row::new(label).control(control)
    }
}

impl Render for CategoryFolders {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = Row::new(tr(self.setting.label, cx)).hint(tr(self.setting.hint, cx));
        let rows = CATEGORIES.map(|category| self.row(category, cx));
        Group::new().child(header).children(rows)
    }
}
