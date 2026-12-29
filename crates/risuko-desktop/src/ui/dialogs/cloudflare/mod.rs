mod view;

use std::sync::Arc;

use gpui_kit::component::input::TextareaState;
use gpui_kit::component::select::{SelectEvent, SelectState};
use gpui_kit::component::IndexPath;
use gpui_kit::{
    App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    Subscription, Window,
};
use risuko_core::cookie_ops::{
    BrowserInfo, ImportedCookies, RetryWithCookiesPayload, APP_BOUND_COOKIES_ERROR,
};
use risuko_core::RisukoCore;
use serde_json::json;

use crate::ui::kit::modal::{self, Dialog, Leave};
use crate::ui::kit::{toast, Choice};
use crate::ui::shared::{i18n, prefs, tr, AskCore as _};

const TITLE: &str = "task.task-cloudflare-title";

pub struct Challenge {
    pub gid: String,
    pub name: String,
    pub host: String,
    pub url: String,
    pub was_retried: bool,
}

pub fn open(challenge: Challenge, window: &mut Window, cx: &mut App) {
    // One question at a time, the others stay in the list as failed
    if modal::holds::<Cloudflare>(window, cx) {
        let text = format!("{}\n{}", tr(TITLE, cx), challenge.name);
        return toast::warning(text, window, cx);
    }
    let dialog = cx.new(|cx| Cloudflare::new(challenge, window, cx));
    modal::open_when_free(&dialog, window, cx);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    Browser,
    Paste,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Busy {
    No,
    Previewing,
    Retrying,
}

#[derive(Clone, PartialEq)]
struct Browser {
    id: String,
    name: String,
}

type Browsers = SelectState<Vec<Choice<Browser>>>;

enum Found {
    Looking,
    Nothing,
    Some {
        picker: Entity<Browsers>,
        _chosen: Subscription,
    },
}

struct Cloudflare {
    challenge: Challenge,
    way: Way,
    browsers: Found,
    pasted: Entity<TextareaState>,
    agent: Entity<TextareaState>,
    preview: Option<ImportedCookies>,
    busy: Busy,
    is_detecting: bool,
    skips_host: bool,
    focus: FocusHandle,
}

impl EventEmitter<DismissEvent> for Cloudflare {}

// The user agent the user chose, the one Risuko ships with would not match any browser
fn own_agent(cx: &App) -> String {
    let saved = prefs(cx).text("user-agent").to_string();
    let shipped = risuko_engine::config::defaults::system_defaults();
    let is_shipped = shipped.get("user-agent").and_then(|v| v.as_str()) == Some(&saved);
    if is_shipped {
        String::new()
    } else {
        saved
    }
}

// Also takes the whole header line as a browser's tools show it
fn cookie_header(pasted: &str) -> String {
    let text = pasted.trim();
    let text = match text.split_once(':') {
        Some((name, value)) if name.trim().eq_ignore_ascii_case("cookie") => value,
        Some(_) | None => text,
    };
    let lines = text.lines().map(|line| line.trim().trim_end_matches(';'));
    let lines: Vec<_> = lines.filter(|line| !line.is_empty()).collect();
    lines.join("; ")
}

fn import_problem(error: &str, cx: &App) -> String {
    let key = if error.contains(APP_BOUND_COOKIES_ERROR) {
        "task.task-cookie-app-bound"
    } else {
        "task.task-cookie-import-failed"
    };
    i18n(cx).t_args(key, &[("error", error)])
}

impl Cloudflare {
    fn new(challenge: Challenge, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let agent_hint = tr("task.task-cloudflare-ua-placeholder", cx);
        let saved = own_agent(cx);
        let pasted = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .placeholder("cf_clearance=…; name=value")
        });
        cx.observe(&pasted, |_, _, cx| cx.notify()).detach();
        let dialog = Self {
            challenge,
            way: Way::Browser,
            browsers: Found::Looking,
            pasted,
            agent: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(2)
                    .placeholder(agent_hint)
                    .default_value(saved)
            }),
            preview: None,
            busy: Busy::No,
            is_detecting: false,
            skips_host: false,
            focus: cx.focus_handle(),
        };
        let work = async move |core: Arc<RisukoCore>| core.list_browsers().await;
        cx.ask(window, work, Self::found);
        dialog
    }

    fn found(&mut self, list: Vec<BrowserInfo>, window: &mut Window, cx: &mut Context<Self>) {
        let choices: Vec<_> = list
            .into_iter()
            .filter(|browser| browser.available)
            .map(|BrowserInfo { id, name, .. }| Choice(name.clone(), Browser { id, name }))
            .collect();
        if choices.is_empty() {
            self.browsers = Found::Nothing;
            self.way = Way::Paste;
        } else {
            let picker =
                cx.new(|cx| SelectState::new(choices, Some(IndexPath::default()), window, cx));
            let chosen = cx.subscribe_in(
                &picker,
                window,
                |this, _, _: &SelectEvent<Vec<Choice<Browser>>>, window, cx| {
                    this.preview = None;
                    let agent = own_agent(cx);
                    this.set_agent(agent, window, cx);
                },
            );
            self.browsers = Found::Some {
                picker,
                _chosen: chosen,
            };
        }
        cx.notify();
    }

    fn browser(&self, cx: &App) -> Option<Browser> {
        let Found::Some { picker, .. } = &self.browsers else {
            return None;
        };
        picker.read(cx).selected_value().cloned()
    }

    // A line break would make the header invalid and the engine would leave it out
    fn agent_text(&self, cx: &App) -> String {
        let text = self.agent.read(cx).value();
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn set_agent(&mut self, agent: String, window: &mut Window, cx: &mut Context<Self>) {
        self.agent
            .update(cx, |line, cx| line.set_value(agent, window, cx));
        cx.notify();
    }

    fn target(&self) -> String {
        if self.challenge.url.is_empty() {
            format!("https://{}", self.challenge.host)
        } else {
            self.challenge.url.clone()
        }
    }

    fn can_retry(&self, cx: &App) -> bool {
        match self.way {
            Way::Browser => self.browser(cx).is_some(),
            Way::Paste => !cookie_header(&self.pasted.read(cx).value()).is_empty(),
        }
    }

    fn preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(browser) = self.browser(cx).filter(|_| self.busy == Busy::No) else {
            return;
        };
        self.busy = Busy::Previewing;
        let (url, asked) = (self.target(), browser.clone());
        let work = async move |core: Arc<RisukoCore>| {
            core.import_browser_cookies(&browser.id, &url, false, None)
                .await
        };
        cx.ask(window, work, move |this, answer, window, cx| {
            this.busy = Busy::No;
            // Another browser was chosen meanwhile
            if this.browser(cx) != Some(asked) {
                return cx.notify();
            }
            match answer {
                Ok(cookies) => {
                    if this.agent_text(cx).is_empty() {
                        this.set_agent(cookies.user_agent.clone(), window, cx);
                    }
                    this.preview = Some(cookies);
                }
                Err(error) => toast::error(import_problem(&error, cx), window, cx),
            }
            cx.notify();
        });
        cx.notify();
    }

    fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy != Busy::No || !self.can_retry(cx) {
            return;
        }
        match self.way {
            Way::Browser => self.retry_from_browser(window, cx),
            Way::Paste => self.retry_pasted(window, cx),
        }
    }

    fn retry_from_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(browser) = self.browser(cx) else {
            return;
        };
        let agent = Some(self.agent_text(cx)).filter(|agent| !agent.is_empty());
        let (gid, url) = (self.challenge.gid.clone(), self.target());
        let work = async move |core: Arc<RisukoCore>| {
            let cookies = core
                .import_browser_cookies(&browser.id, &url, true, agent)
                .await?;
            let payload = RetryWithCookiesPayload {
                cookie: None,
                user_agent: Some(cookies.user_agent),
                keep_for: None,
            };
            core.retry_with_cookies(&gid, payload).await?;
            Ok::<_, String>((browser.name, cookies.count))
        };
        self.busy = Busy::Retrying;
        cx.ask(window, work, |this, answer, window, cx| {
            let done = answer.map(|(browser, count)| {
                i18n(cx).t_args(
                    "task.task-cookie-import-success",
                    &[("count", &count.to_string()), ("browser", &browser)],
                )
            });
            let done = done.map_err(|error| import_problem(&error, cx));
            this.retried(done, window, cx);
        });
        cx.notify();
    }

    fn retry_pasted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let agent = self.agent_text(cx);
        if agent.is_empty() {
            return toast::warning(tr("task.task-cloudflare-ua-required", cx), window, cx);
        }
        let payload = RetryWithCookiesPayload {
            cookie: Some(cookie_header(&self.pasted.read(cx).value())),
            user_agent: Some(agent),
            keep_for: None,
        };
        let gid = self.challenge.gid.clone();
        let work = async move |core: Arc<RisukoCore>| core.retry_with_cookies(&gid, payload).await;
        self.busy = Busy::Retrying;
        cx.ask(window, work, |this, answer, window, cx| {
            let done = answer.map(|()| tr("task.task-cloudflare-retrying", cx));
            this.retried(done, window, cx);
        });
        cx.notify();
    }

    fn retried(
        &mut self,
        outcome: Result<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy = Busy::No;
        match outcome {
            Ok(text) => {
                toast::success(text, window, cx);
                self.close(cx);
            }
            Err(error) => toast::error(error, window, cx),
        }
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if self.skips_host && !self.challenge.host.is_empty() {
            let core = crate::ui::shared::core(cx);
            core.policies.skip_cloudflare_host(&self.challenge.host);
        }
        cx.emit(DismissEvent);
    }

    fn detect_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_detecting {
            return;
        }
        self.is_detecting = true;
        toast::info(tr("task.task-cloudflare-ua-capturing-hint", cx), window, cx);
        // Saved by the core, so it is kept also when the dialog is closed meanwhile
        let work = async move |core: Arc<RisukoCore>| {
            let agent = core.capture_user_agent().await?;
            let is_saved = !agent.trim().is_empty()
                && core
                    .save_preference(json!({ "user-agent": agent }), false)
                    .await
                    .is_ok();
            Ok::<_, String>((agent, is_saved))
        };
        cx.ask(window, work, |this, answer, window, cx| {
            this.is_detecting = false;
            match answer {
                Ok((agent, is_saved)) if !agent.trim().is_empty() => {
                    this.set_agent(agent, window, cx);
                    let key = if is_saved {
                        "task.task-cloudflare-ua-captured-saved"
                    } else {
                        "task.task-cloudflare-ua-captured"
                    };
                    toast::success(tr(key, cx), window, cx);
                }
                Ok(_) => toast::warning(tr("task.task-cloudflare-ua-empty", cx), window, cx),
                Err(error) => {
                    let key = "task.task-cloudflare-ua-failed";
                    toast::error(i18n(cx).t_args(key, &[("error", &error)]), window, cx);
                }
            }
            cx.notify();
        });
        cx.notify();
    }
}

impl Focusable for Cloudflare {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Dialog for Cloudflare {
    fn leave(&mut self, how: Leave, _: &mut Window, cx: &mut Context<Self>) {
        let is_typed = how == Leave::Outside && !self.pasted.read(cx).value().is_empty();
        if self.busy == Busy::Retrying || is_typed {
            return;
        }
        let core = crate::ui::shared::core(cx);
        core.policies.forget_retry_with_cookies(&self.challenge.gid);
        self.close(cx);
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.retry(window, cx);
    }
}

#[cfg(test)]
mod tests;
