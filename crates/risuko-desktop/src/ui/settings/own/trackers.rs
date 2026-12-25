use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, TestSupportExt as _,
    Window,
};
use risuko_core::i18n::ltr_value;
use risuko_core::preferences::{reduce_tracker_string, TRACKER_SOURCE_OPTIONS};
use risuko_core::settings::Setting;
use risuko_core::utils::format::format_local_datetime_with_secs;
use risuko_http::Url;

use super::parts::{link, Synced};
use crate::ui::kit::{
    check, code_area, problem, switch, text_field, toast, Btn, Row, TextStyle as _,
};
use crate::ui::settings::change_one;
use crate::ui::shared::{ask_core, i18n, prefs, tr};
use crate::ui::spacing::gap;
use crate::ui::theme::Palette;

const LIST: &str = "bt-tracker";
const SOURCES: &str = "tracker-source";

fn one_per_line(list: &str) -> String {
    list.replace(',', "\n")
}

fn source_name(url: &str) -> String {
    let known = TRACKER_SOURCE_OPTIONS
        .iter()
        .find(|option| option.url == url);
    match known {
        Some(option) if option.cdn => format!("{} (CDN)", option.label),
        Some(option) => option.label.to_string(),
        None => url.to_string(),
    }
}

fn is_source_url(text: &str) -> bool {
    let url = Url::parse(text);
    url.is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sources {
    Closed,
    Open { is_url_refused: bool },
}

pub struct Trackers {
    list: Synced<TextareaState>,
    own: Entity<InputState>,
    sources: Sources,
    is_syncing: bool,
    _entered: Subscription,
}

impl Trackers {
    pub fn new(_: &'static Setting, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let list = one_per_line(prefs(cx).text(LIST));
        let area = cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 10));
        let list = Synced::new(area, list, window, cx, |view, _, cx| view.commit(cx));
        // Another tab drops the field before it can lose the focus
        cx.on_release(Self::commit).detach();
        let own = cx.new(|cx| InputState::new(window, cx).placeholder("https://"));
        let entered = cx.subscribe_in(&own, window, |view, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                view.add_own(window, cx);
            }
        });
        Self {
            list,
            own,
            sources: Sources::Closed,
            is_syncing: false,
            _entered: entered,
        }
    }

    fn commit(&mut self, cx: &mut App) {
        let Some(typed) = self.list.edited(cx) else {
            return;
        };
        let list = reduce_tracker_string(&typed);
        if list != prefs(cx).text(LIST) {
            cx.defer(move |cx| change_one(LIST, list, cx));
        }
    }

    fn choose(url: String, is_on: bool, cx: &mut Context<Self>) {
        let mut sources = prefs(cx).list(SOURCES);
        sources.retain(|source| *source != url);
        if is_on {
            sources.push(url);
        }
        cx.defer(move |cx| change_one(SOURCES, sources, cx));
        cx.notify();
    }

    fn add_own(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.own.read(cx).value().trim().to_string();
        let is_refused = !url.is_empty() && !is_source_url(&url);
        self.sources = Sources::Open {
            is_url_refused: is_refused,
        };
        if !url.is_empty() && !is_refused {
            self.own.update(cx, |own, cx| own.set_value("", window, cx));
            Self::choose(url, true, cx);
        }
        cx.notify();
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_syncing {
            return;
        }
        let sources = prefs(cx).list(SOURCES);
        if sources.is_empty() {
            let text = tr("preferences.bt-tracker-source-placeholder", cx);
            return toast::warning(text, window, cx);
        }
        self.is_syncing = true;
        let view = cx.weak_entity();
        let work = async move |core: std::sync::Arc<risuko_core::RisukoCore>| {
            core.sync_trackers(sources).await.map(|_| ())
        };
        ask_core(work, window, cx, move |answer, window, cx| {
            let _ = view.update(cx, |view, cx| {
                view.is_syncing = false;
                cx.notify();
            });
            match answer {
                Ok(()) => toast::success(tr("preferences.save-success-message", cx), window, cx),
                Err(error) => toast::error(error, window, cx),
            }
        });
        cx.notify();
    }

    fn source_row(&self, chosen: &[String], cx: &mut Context<Self>) -> Row {
        let is_open = self.sources != Sources::Closed;
        let toggle = Btn::new(
            "trackers-sources",
            tr("preferences.bt-tracker-source-placeholder", cx),
        )
        .with_icon(if is_open {
            IconName::ChevronUp
        } else {
            IconName::ChevronDown
        })
        .on_click(cx.listener(|view, _, _, cx| {
            view.sources = match view.sources {
                Sources::Closed => Sources::Open {
                    is_url_refused: false,
                },
                Sources::Open { .. } => Sources::Closed,
            };
            cx.notify();
        }));
        let sync = Btn::new("trackers-sync", tr("preferences.sync-tracker-tips", cx))
            .with_icon(IconName::RefreshCw)
            .busy(self.is_syncing)
            .on_click(cx.listener(|view, _, window, cx| view.sync(window, cx)));
        let both = h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(toggle)
            .child(sync);
        let row = Row::new(tr("preferences.bt-tracker-sources", cx));
        let locale = i18n(cx);
        let names: Vec<_> = chosen
            .iter()
            .map(|url| ltr_value(locale.locale(), &source_name(url)))
            .collect();
        let row = if names.is_empty() {
            row
        } else {
            row.hint(names.join(" · "))
        };
        row.control(both)
    }

    fn choices(
        &self,
        chosen: &[String],
        is_refused: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = Palette::current(cx);
        let locale = i18n(cx);
        let own = chosen
            .iter()
            .filter(|url| TRACKER_SOURCE_OPTIONS.iter().all(|o| o.url != *url))
            .map(|url| ("", url.clone()));
        let known = TRACKER_SOURCE_OPTIONS
            .iter()
            .map(|option| (option.group, option.url.to_string()));
        let mut list = v_flex().gap(gap::BOUND);
        let mut group = "";
        for (index, (of, url)) in known.chain(own).enumerate() {
            if of != group && !of.is_empty() {
                list = list.child(div().note(&p).child(of));
            }
            group = of;
            let is_on = chosen.contains(&url);
            let label = ltr_value(locale.locale(), &source_name(&url));
            let view = cx.weak_entity();
            let id = SharedString::from(format!("trackers-source-{index}"));
            list = list.child(check(id, is_on, label, move |on, _, cx| {
                let _ = view.update(cx, |_, cx| Self::choose(url.clone(), on, cx));
            }));
        }
        let add = Btn::icon(
            "trackers-add",
            IconName::Plus,
            tr("preferences.bt-tracker-add-source", cx),
        )
        .on_click(cx.listener(|view, _, window, cx| view.add_own(window, cx)));
        let field = text_field(&self.own, cx)
            .id("trackers-url")
            .aria_label(tr("preferences.bt-tracker-add-source", cx));
        list.child(
            h_flex()
                .flex_row_dir(cx)
                .gap(gap::BOUND)
                .child(div().flex_1().min_w_0().child(field))
                .child(add),
        )
        .when(is_refused, |list| {
            list.child(problem(tr("preferences.bt-tracker-source-invalid", cx), cx))
        })
    }
}

impl Render for Trackers {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let prefs = prefs(cx);
        self.list
            .follow(&one_per_line(prefs.text(LIST)), window, cx);
        let chosen = prefs.list(SOURCES);

        let auto = switch(
            "pref-auto-sync-tracker",
            prefs.on("auto-sync-tracker"),
            tr("preferences.auto-sync-tracker", cx),
            |on, _, cx| change_one("auto-sync-tracker", on, cx),
        );
        let auto = Row::new(tr("preferences.auto-sync-tracker", cx)).control(auto);
        let last = prefs.number("last-sync-tracker-time").unwrap_or_default();
        let last = u64::try_from(last).ok().filter(|last| *last > 0);
        let auto = match last {
            Some(last) => auto.hint(format_local_datetime_with_secs(last)),
            None => auto,
        };

        let mut sources = self.source_row(&chosen, cx);
        if let Sources::Open { is_url_refused } = self.sources {
            sources = sources.below(self.choices(&chosen, is_url_refused, cx));
        }

        let links = h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .gap(gap::PEER)
            .child(link(
                "trackers-ngosang",
                "ngosang/trackerslist",
                "https://github.com/ngosang/trackerslist",
            ))
            .child(link(
                "trackers-xiu2",
                "XIU2/TrackersListCollection",
                "https://github.com/XIU2/TrackersListCollection",
            ));
        let area = code_area(&self.list.state, cx)
            .aria_label(tr("preferences.bt-tracker-input-tips", cx))
            .w_full();
        let list = Row::new(tr("preferences.bt-tracker-input-tips", cx))
            .below(div().id("pref-bt-tracker").child(area).test_support())
            .below(links);

        v_flex().w_full().child(auto).child(sources).child(list)
    }
}
