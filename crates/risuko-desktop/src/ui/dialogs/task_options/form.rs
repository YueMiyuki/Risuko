use std::collections::BTreeMap;

use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::radio::Radio;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, AppContext as _, Context, Div, ElementId, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, Styled as _, Subscription, TestSupportExt as _,
    Window,
};
use risuko_core::cookie_ops::{BrowserInfo, APP_BOUND_COOKIES_ERROR};
use risuko_core::utils::seeding_rule::{global_seeding_summary, GlobalSeedingKind};
use serde_json::Value;

use super::values::{Field, Seeding, Values};
use crate::ui::kit::{labelled, problem, text_field, toast, Btn, TextStyle as _};
use crate::ui::shared::{core, i18n, tr, AskCore as _};
use crate::ui::spacing::gap;
use crate::ui::system;
use crate::ui::theme::Palette;

const PROXY_GUIDE: &str = "https://risuko.app/docs/guides/proxy";

#[derive(Default)]
enum CookieImport {
    #[default]
    Closed,
    Loading,
    Choosing(Vec<BrowserInfo>),
    Importing,
}

// The options New Task and Edit Task share; each dialog lays out the parts it needs
pub struct OptionsForm {
    prefix: &'static str,
    values: Values,
    inputs: BTreeMap<Field, Entity<InputState>>,
    import: CookieImport,
    cookie_url: Option<String>,
    _typed: Vec<Subscription>,
}

fn label_of(field: Field) -> &'static str {
    match field {
        Field::Connections => "task.task-split",
        Field::DownloadLimit => "preferences.transfer-speed-download",
        Field::UploadLimit => "preferences.transfer-speed-upload",
        Field::Proxy => "task.task-proxy",
        Field::UserAgent => "task.task-user-agent",
        Field::Referer => "task.task-referer",
        Field::Cookie => "task.task-cookie",
        Field::Authorization => "task.task-authorization",
        Field::Checksum => "task.task-checksum",
        Field::SeedRatio => "preferences.seed-ratio",
        Field::SeedMinutes => "preferences.seed-time",
    }
}

fn hint_of(field: Field) -> Option<&'static str> {
    match field {
        Field::DownloadLimit | Field::UploadLimit => Some("task.speed-limit-placeholder"),
        Field::Proxy => Some("task.task-proxy-placeholder"),
        Field::Checksum => Some("task.task-checksum-placeholder"),
        Field::Connections
        | Field::UserAgent
        | Field::Referer
        | Field::Cookie
        | Field::Authorization
        | Field::SeedRatio
        | Field::SeedMinutes => None,
    }
}

fn complaint_of(field: Field) -> &'static str {
    match field {
        Field::DownloadLimit | Field::UploadLimit => "task.speed-limit-unreadable",
        Field::Checksum => "task.checksum-unreadable",
        Field::Connections
        | Field::Proxy
        | Field::UserAgent
        | Field::Referer
        | Field::Cookie
        | Field::Authorization
        | Field::SeedRatio
        | Field::SeedMinutes => "task.number-unreadable",
    }
}

fn slug(field: Field) -> &'static str {
    match field {
        Field::Connections => "split",
        Field::DownloadLimit
        | Field::UploadLimit
        | Field::Proxy
        | Field::UserAgent
        | Field::Referer
        | Field::Cookie
        | Field::Authorization
        | Field::Checksum
        | Field::SeedRatio
        | Field::SeedMinutes => field.option(),
    }
}

fn global_text(config: &Value, cx: &gpui_kit::App) -> String {
    let global = global_seeding_summary(config);
    let key = match global.kind {
        GlobalSeedingKind::Off => "task.seeding-global-off",
        GlobalSeedingKind::Forever => "task.seeding-global-forever",
        GlobalSeedingKind::Ratio => "task.seeding-global-ratio",
        GlobalSeedingKind::Minutes => "task.seeding-global-minutes",
        GlobalSeedingKind::Both => "task.seeding-global-both",
    };
    let ratio = global.ratio.to_string();
    let minutes = global.minutes.to_string();
    i18n(cx).t_args(key, &[("ratio", &ratio), ("minutes", &minutes)])
}

// A longer hint is cut below this width, so the second field moves to its own line
const PAIRED: f32 = 190.;

pub fn pair(start: impl IntoElement, end: impl IntoElement, cx: &gpui_kit::App) -> Div {
    h_flex()
        .flex_row_dir(cx)
        .flex_wrap()
        .items_start()
        .gap(gap::GROUP)
        .child(div().flex_1().min_w(px(PAIRED)).child(start))
        .child(div().flex_1().min_w(px(PAIRED)).child(end))
}

impl OptionsForm {
    pub fn new(
        prefix: &'static str,
        values: Values,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut inputs = BTreeMap::new();
        let mut typed = Vec::new();
        for field in Field::ALL {
            let hint = match field {
                Field::Connections => {
                    let config = core(cx).get_config().unwrap_or_default();
                    let split = config.get("split").map(Value::to_string);
                    split.unwrap_or_default().trim_matches('"').to_string()
                }
                Field::DownloadLimit
                | Field::UploadLimit
                | Field::Proxy
                | Field::UserAgent
                | Field::Referer
                | Field::Cookie
                | Field::Authorization
                | Field::Checksum
                | Field::SeedRatio
                | Field::SeedMinutes => hint_of(field).map(|key| tr(key, cx)).unwrap_or_default(),
            };
            let value = values.get(field).to_string();
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(hint)
                    .default_value(value)
            });
            typed.push(cx.subscribe(&input, move |form, input, event, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = input.read(cx).value();
                    form.values.set(field, &text);
                    cx.notify();
                }
            }));
            inputs.insert(field, input);
        }
        Self {
            prefix,
            values,
            inputs,
            import: CookieImport::Closed,
            cookie_url: None,
            _typed: typed,
        }
    }

    pub fn values(&self) -> &Values {
        &self.values
    }

    // The page whose cookies a browser import takes
    pub fn set_cookie_url(&mut self, url: Option<String>, cx: &mut Context<Self>) {
        if self.cookie_url != url {
            self.cookie_url = url;
            cx.notify();
        }
    }

    fn id(&self, name: &str) -> ElementId {
        ElementId::from(SharedString::from(format!("{}-{name}", self.prefix)))
    }

    pub fn field(&self, field: Field, cx: &mut Context<Self>) -> AnyElement {
        let Some(input) = self.inputs.get(&field) else {
            return div().into_any_element();
        };
        let complaint = self.values.is_unreadable(field);
        let complaint = complaint.then(|| problem(tr(complaint_of(field), cx), cx));
        let control = div()
            .id(self.id(slug(field)))
            .child(text_field(input, cx))
            .test_support();
        let mut label = tr(label_of(field), cx);
        if field == Field::SeedMinutes {
            label = format!("{label} ({})", tr("preferences.seed-time-unit", cx));
        }
        labelled(label, control, cx)
            .children(complaint)
            .into_any_element()
    }

    pub fn network(&self, cx: &mut Context<Self>) -> Div {
        let guide = Btn::new(self.id("proxy-docs"), tr("preferences.proxy-tips", cx))
            .quiet()
            .small()
            .first()
            .on_click(|_, window, cx| system::open_url(PROXY_GUIDE, window, cx));
        let proxy = v_flex()
            .gap(gap::BOUND)
            .child(self.field(Field::Proxy, cx))
            .child(h_flex().flex_row_dir(cx).child(guide));
        v_flex()
            .gap(gap::GROUP)
            .child(proxy)
            .child(self.field(Field::UserAgent, cx))
            .child(self.field(Field::Referer, cx))
            .child(self.field(Field::Cookie, cx))
            .child(self.cookie_row(cx))
            .child(self.field(Field::Authorization, cx))
    }

    fn cookie_row(&self, cx: &mut Context<Self>) -> Div {
        let is_busy = matches!(self.import, CookieImport::Loading | CookieImport::Importing);
        let ask = Btn::new(
            self.id("cookie-picker-btn"),
            tr("task.task-cookie-import", cx),
        )
        .quiet()
        .small()
        .first()
        .busy(is_busy)
        .disabled(self.cookie_url.is_none())
        .on_click(cx.listener(|form, _, window, cx| form.list_browsers(window, cx)));
        let mut row = h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .gap(gap::PEER)
            .mt(-gap::PEER)
            .child(ask);
        let CookieImport::Choosing(browsers) = &self.import else {
            return row;
        };
        if browsers.is_empty() {
            let p = Palette::current(cx);
            return row.child(
                div()
                    .note(&p)
                    .child(tr("task.task-cookie-import-no-browsers", cx)),
            );
        }
        for browser in browsers {
            let id = browser.id.clone();
            let label = if browser.available {
                browser.name.clone()
            } else {
                format!("{} (n/a)", browser.name)
            };
            let name = browser.name.clone();
            let button = Btn::new(self.id(&format!("ck-b-{id}")), label)
                .small()
                .disabled(!browser.available)
                .on_click(cx.listener(move |form, _, window, cx| {
                    form.import_cookies(id.clone(), name.clone(), window, cx);
                }));
            row = row.child(button);
        }
        row
    }

    fn list_browsers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.import = CookieImport::Loading;
        cx.ask(
            window,
            |core| async move { core.list_browsers().await },
            |form, browsers, _, cx| {
                form.import = CookieImport::Choosing(browsers);
                cx.notify();
            },
        );
        cx.notify();
    }

    fn import_cookies(
        &mut self,
        browser: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(url) = self.cookie_url.clone() else {
            return;
        };
        self.import = CookieImport::Importing;
        cx.ask(
            window,
            |core| async move {
                core.import_browser_cookies(&browser, &url, true, None)
                    .await
            },
            move |form, answer, window, cx| {
                form.import = CookieImport::Closed;
                match answer {
                    Ok(imported) => {
                        if form.values.get(Field::UserAgent).is_empty() {
                            form.set(Field::UserAgent, &imported.user_agent, window, cx);
                        }
                        let count = imported.count.to_string();
                        let mut told = i18n(cx).t_args(
                            "task.task-cookie-import-success",
                            &[("count", &count), ("browser", &name)],
                        );
                        if !imported.cookie_names.is_empty() {
                            told.push('\n');
                            told.push_str(&imported.cookie_names.join(", "));
                        }
                        toast::success(told, window, cx);
                    }
                    Err(error) => {
                        let key = if error.contains(APP_BOUND_COOKIES_ERROR) {
                            "task.task-cookie-app-bound"
                        } else {
                            "task.task-cookie-import-failed"
                        };
                        let told = i18n(cx).t_args(key, &[("error", &error)]);
                        toast::error(told, window, cx);
                    }
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    pub fn set(&mut self, field: Field, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.values.set(field, text);
        if let Some(input) = self.inputs.get(&field) {
            let text = self.values.get(field).to_string();
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        cx.notify();
    }

    fn choose(
        &mut self,
        seeding: Seeding,
        config: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.values.seeding = seeding;
        if seeding == Seeding::Limits && self.values.lacks_limits() {
            let global = |key: &str| {
                let value = config.get(key);
                value
                    .and_then(|v| v.as_f64().or_else(|| v.as_str()?.parse().ok()))
                    .filter(|n| *n > 0.0)
            };
            let (ratio, minutes) = (global("seed-ratio"), global("seed-time"));
            let ratio = ratio.or_else(|| minutes.is_none().then_some(1.0));
            let minutes = minutes.unwrap_or(0.0);
            self.set(
                Field::SeedRatio,
                &ratio.unwrap_or(0.0).to_string(),
                window,
                cx,
            );
            self.set(Field::SeedMinutes, &minutes.to_string(), window, cx);
        }
        cx.notify();
    }

    // The four rules, with the global one spelt out and the limits under theirs
    pub fn seeding(&self, config: &Value, cx: &mut Context<Self>) -> Div {
        let global = global_text(config, cx);
        let p = Palette::current(cx);
        let rules = [
            (Seeding::Global, "global", "task.seeding-rule-global"),
            (Seeding::Forever, "forever", "task.seeding-rule-forever"),
            (Seeding::Limits, "limits", "task.seeding-rule-limits"),
            (Seeding::Never, "none", "task.seeding-rule-none"),
        ];
        let mut list = v_flex().gap(gap::PEER);
        for (rule, name, label) in rules {
            let config = config.clone();
            let choose = cx.listener(move |form, _, window, cx| {
                form.choose(rule, &config, window, cx);
            });
            let radio = Radio::new(self.id(&format!("seeding-{name}")))
                .label(tr(label, cx))
                .checked(self.values.seeding == rule)
                .on_click(move |on, window, cx| choose(on, window, cx));
            list = list.child(radio);
            let is_chosen = self.values.seeding == rule;
            list = list.when(is_chosen && rule == Seeding::Global, |list| {
                list.child(div().note(&p).child(global.clone()))
            });
            if is_chosen && rule == Seeding::Limits {
                let ratio = self.field(Field::SeedRatio, cx);
                let minutes = self.field(Field::SeedMinutes, cx);
                let hint = if self.values.lacks_limits() {
                    problem(tr("task.seeding-limits-required", cx), cx)
                } else {
                    div().note(&p).child(tr("task.seeding-limits-hint", cx))
                };
                list = list.child(pair(ratio, minutes, cx)).child(hint);
            }
        }
        list
    }
}
