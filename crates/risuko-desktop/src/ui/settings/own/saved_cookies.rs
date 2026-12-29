use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, uniform_list, AnyElement, Context, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::cookie_ops::CookieEntryView;
use risuko_core::i18n::ltr_value;
use risuko_core::settings::Setting;
use risuko_core::utils::format::format_local_datetime;

use crate::ui::dialogs::confirm::{Answer, Confirm};
use crate::ui::kit::{problem, Btn, Group, Row, TextStyle as _};
use crate::ui::shared::{i18n, ltr_run, tr, AskCore as _};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::Palette;

const ROW: f32 = 44.;
const ROWS_SHOWN: usize = 6;

enum Cookies {
    Asking,
    Known(Vec<CookieEntryView>),
    Failed(String),
}

pub struct SavedCookies {
    setting: &'static Setting,
    cookies: Cookies,
}

impl SavedCookies {
    pub fn new(setting: &'static Setting, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            setting,
            cookies: Cookies::Asking,
        };
        view.list(window, cx);
        view
    }

    fn list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let work =
            async |core: std::sync::Arc<risuko_core::RisukoCore>| core.list_cookie_entries().await;
        cx.ask(window, work, |view, answer, _, cx| {
            view.cookies = match answer {
                // The store lists them in no particular order
                Ok(mut entries) => {
                    entries.sort_by(|a, b| a.host.cmp(&b.host));
                    Cookies::Known(entries)
                }
                Err(err) => Cookies::Failed(err),
            };
            cx.notify();
        });
    }

    fn delete(&mut self, host: String, window: &mut Window, cx: &mut Context<Self>) {
        let work = async move |core: std::sync::Arc<risuko_core::RisukoCore>| {
            core.delete_cookie_entry(&host).await
        };
        cx.try_ask(window, work, |view, _, window, cx| view.list(window, cx));
    }

    fn ask_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        let title = tr("preferences.saved-cookies-clear", cx);
        Confirm::ask("cookie-clear", title.clone(), cx)
            .text(tr("preferences.saved-cookies-confirm-clear", cx))
            .yes(title)
            .danger()
            .then(window, cx, move |answer, window, cx| {
                if answer != Answer::No {
                    let _ = view.update(cx, |view, cx| view.clear(window, cx));
                }
            });
    }

    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let work =
            async |core: std::sync::Arc<risuko_core::RisukoCore>| core.clear_cookie_entries().await;
        cx.try_ask(window, work, |view, (), window, cx| view.list(window, cx));
    }

    fn rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Cookies::Known(entries) = &self.cookies else {
            return Vec::new();
        };
        let p = Palette::current(cx);
        let locale = i18n(cx);
        let count = tr("preferences.saved-cookies-count", cx);
        let delete = tr("preferences.saved-cookies-delete", cx);
        let rows = range.filter_map(|index| Some((index, entries.get(index)?)));
        rows.map(|(index, entry)| {
            let mut facts = vec![
                entry.browser_id.clone(),
                format!("{count}: {}", entry.cookie_count),
            ];
            if entry.imported_at > 0 {
                facts.push(ltr_run(
                    locale.locale(),
                    &format_local_datetime(entry.imported_at),
                ));
            }
            facts.retain(|fact| !fact.is_empty());
            let host = entry.host.clone();
            let id = SharedString::from(format!("cookie-{index}"));
            let remove = Btn::icon(
                SharedString::from(format!("cookie-{index}-delete")),
                IconName::Trash,
                delete.clone(),
            )
            .danger()
            .last()
            .on_click(cx.listener(move |view, _, window, cx| {
                view.delete(host.clone(), window, cx);
            }));
            let texts = v_flex()
                .flex_1()
                .min_w_0()
                .text_start(cx)
                .child(
                    div()
                        .truncate()
                        .body(&p)
                        .child(ltr_value(locale.locale(), &entry.host)),
                )
                .child(div().truncate().note(&p).child(locale.line(facts)));
            let divider = div().absolute().top_0().h(px(1.)).bg(p.border);
            h_flex()
                .id(id)
                .relative()
                .flex_row_dir(cx)
                .w_full()
                .h(px(ROW))
                .px(inset::WELL)
                .gap(gap::PEER)
                .when(index > 0, |el| {
                    el.child(divider.left(inset::WELL).right(inset::WELL))
                })
                .child(texts)
                .child(remove)
                .test_support()
                .into_any_element()
        })
        .collect()
    }
}

impl Render for SavedCookies {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let header = Row::new(tr(self.setting.label, cx));
        match &self.cookies {
            Cookies::Asking => Group::new().child(header),
            Cookies::Failed(err) => Group::new().child(header.below(problem(err.clone(), cx))),
            Cookies::Known(entries) if entries.is_empty() => {
                let none = div()
                    .note(&p)
                    .child(tr("preferences.saved-cookies-empty", cx));
                Group::new().child(header.below(none))
            }
            Cookies::Known(entries) => {
                let total = entries.len();
                let clear = Btn::new("cookie-clear", tr("preferences.saved-cookies-clear", cx))
                    .on_click(cx.listener(|view, _, window, cx| view.ask_clear(window, cx)));
                let list = uniform_list(
                    "cookie-list",
                    total,
                    cx.processor(|view, range, _, cx| view.rows(range, cx)),
                )
                .w_full()
                .h(px(ROW * total.min(ROWS_SHOWN) as f32));
                Group::new()
                    .child(header.control(clear))
                    .at_level(1, div().pb(inset::CHIP).child(list))
            }
        }
    }
}
