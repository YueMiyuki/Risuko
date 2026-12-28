use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex, Disableable as _};
use gpui_kit::{
    div, px, Context, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Window,
};
use risuko_core::config_keys::EFFECTIVE_SYNC_CATEGORIES;
use risuko_core::policies::CoreEvent;
use risuko_core::settings::Setting;

use crate::ui::kit::{check, Btn, TextStyle as _};
use crate::ui::settings::change_one;
use crate::ui::shared::{core, core_events, i18n, prefs, tr};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::Palette;

fn offered() -> Vec<&'static str> {
    let synced = EFFECTIVE_SYNC_CATEGORIES.iter();
    let synced = synced.filter(|category| !category.keys.is_empty() || category.id == "stats");
    synced.map(|category| category.id.as_str()).collect()
}

pub struct SyncCategories {
    setting: &'static Setting,
    _events: Subscription,
}

impl SyncCategories {
    pub fn new(setting: &'static Setting, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let events = core_events(cx);
        let events = cx.subscribe(&events, |_, _, event, cx| {
            if matches!(event, CoreEvent::AuthChanged) {
                cx.notify();
            }
        });
        Self {
            setting,
            _events: events,
        }
    }
}

impl Render for SyncCategories {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let is_signed_in = core(cx).auth_snapshot().is_logged_in;
        let key = self.setting.key;
        let chosen = prefs(cx).list(key);
        let count = chosen.len().to_string();
        let count = i18n(cx).t_args("sync.cloud-sync-categories-selected", &[("count", &count)]);
        let button = |id: &'static str, label: &str, wanted: Vec<&'static str>| {
            Btn::new(id, tr(label, cx))
                .small()
                .quiet()
                .disabled(!is_signed_in)
                .on_click(move |_, _, cx| change_one(key, wanted.clone(), cx))
        };
        let all = button("sync-select-all", "sync.cloud-sync-select-all", offered());
        let none = button(
            "sync-deselect-all",
            "sync.cloud-sync-deselect-all",
            Vec::new(),
        )
        .last();
        let head = h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .justify_between()
            .items_center()
            .gap(gap::PEER)
            .child(div().note(&p).child(count))
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .gap(gap::BOUND)
                    .child(all)
                    .child(none),
            );
        let boxes = offered().into_iter().map(|category| {
            let name_key = format!("sync.category-{category}");
            let name = match tr(&name_key, cx) {
                name if name == name_key => category.to_string(),
                name => name,
            };
            let is_on = chosen.iter().any(|id| id == category);
            let id = SharedString::from(format!("sync-cat-{category}"));
            let tick = check(id, is_on, name, move |on, _, cx| {
                let mut next = prefs(cx).list(key);
                next.retain(|id| id != category);
                if on {
                    next.push(category.to_string());
                }
                change_one(key, next, cx);
            });
            div().w(px(180.)).child(tick.disabled(!is_signed_in))
        });
        let grid = h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .gap(gap::PEER)
            .children(boxes);
        v_flex()
            .w_full()
            .px(inset::WELL)
            .py(inset::CONTROL)
            .gap(gap::GROUP)
            .child(head)
            .child(grid)
    }
}
