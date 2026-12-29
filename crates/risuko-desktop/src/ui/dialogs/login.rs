use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::{InputContentType, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, App, AppContext as _, Axis, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, Task, Window,
};
use risuko_core::cloud_auth::{ServerAuthConfig, SyncUser};
use risuko_core::policies::CoreEvent;
use risuko_core::RisukoCore;

use crate::shell::os_services;
use crate::ui::kit::modal::{self, Dialog, Leave};
use crate::ui::kit::motion::page_slot;
use crate::ui::kit::{labelled, problem, text_field, toast, Btn, Sheet};
use crate::ui::shared::{ask_core, core, core_events, i18n, tr, AskCore as _};
use crate::ui::spacing::gap;
use crate::ui::theme::{sp, tabular_nums};

const DIGITS: usize = 6;
const RESEND_AFTER: u32 = 30;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd)]
enum Step {
    Email,
    Github,
    Code,
    // Too many emails were asked for, only the link in the last one works
    Link,
}

pub struct Login {
    email: Entity<InputState>,
    code: Entity<InputState>,
    step: Step,
    server: Option<ServerAuthConfig>,
    is_busy: bool,
    problem: Option<String>,
    tried: String,
    wait: u32,
    countdown: Option<Task<()>>,
    // Holds the keys when the step on screen has no field
    focus: FocusHandle,
    _events: [Subscription; 2],
}

impl EventEmitter<DismissEvent> for Login {}

pub fn name_of(user: &SyncUser) -> &str {
    let known = user.email.as_deref().or(user.github_username.as_deref());
    known.unwrap_or(&user.id)
}

pub fn open(window: &mut Window, cx: &mut App) {
    if modal::raise::<Login>(window, cx).is_some() {
        return;
    }
    let auth = core(cx).auth_snapshot();
    if auth.is_logged_in {
        let name = auth.user.as_ref().map_or("", name_of);
        let told = format!("{} {name}", tr("sync.login-logged-in-as", cx));
        return toast::info(told, window, cx);
    }
    let dialog = cx.new(|cx| Login::new(auth.server_config, window, cx));
    modal::open(&dialog, window, cx);
}

pub fn stop_waiting(window: &mut Window, cx: &mut App) {
    if let Some(dialog) = modal::raise::<Login>(window, cx) {
        dialog.update(cx, |dialog, cx| {
            if dialog.step == Step::Github {
                dialog.step = Step::Email;
                cx.notify();
            }
        });
    }
}

fn is_email(text: &str) -> bool {
    let Some((local, domain)) = text.split_once('@') else {
        return false;
    };
    let dotted = domain
        .rsplit_once('.')
        .is_some_and(|(host, end)| !host.is_empty() && !end.is_empty());
    !local.is_empty() && dotted && !domain.contains('@') && !text.contains(char::is_whitespace)
}

fn digits(text: &str) -> String {
    text.chars().filter(char::is_ascii_digit).collect()
}

impl Login {
    fn new(server: Option<ServerAuthConfig>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let email_hint = tr("sync.login-email-placeholder", cx);
        let email = cx.new(|cx| InputState::new(window, cx).placeholder(email_hint));
        let code_hint = tr("sync.login-verify-code-placeholder", cx);
        let code = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(code_hint)
                .validate(|text, _| {
                    text.chars()
                        .all(|c| c.is_ascii_digit() || c.is_whitespace())
                        && digits(text).len() <= DIGITS
                })
        });
        let typed = cx.subscribe_in(&code, window, |dialog, code, event, window, cx| {
            if !matches!(event, InputEvent::Change) {
                return;
            }
            let typed = digits(&code.read(cx).value());
            if typed.len() == DIGITS && typed != dialog.tried {
                dialog.verify(window, cx);
            }
        });
        let events = core_events(cx);
        let events = cx.subscribe(&events, |_, _, event, cx| {
            if matches!(event, CoreEvent::AuthChanged) && core(cx).auth_snapshot().is_logged_in {
                cx.emit(DismissEvent);
            }
        });
        if server.is_none() {
            let work = async move |core: Arc<RisukoCore>| core.fetch_server_config().await;
            cx.ask(window, work, |dialog, config, window, cx| {
                match config {
                    Ok(config) => {
                        if !config.email {
                            dialog.focus.focus(window, cx);
                        }
                        dialog.server = Some(config);
                    }
                    Err(_) => dialog.problem = Some(tr("sync.server-unreachable", cx)),
                }
                cx.notify();
            });
        }
        Self {
            email,
            code,
            step: Step::Email,
            server,
            is_busy: false,
            problem: None,
            tried: String::new(),
            wait: 0,
            countdown: None,
            focus: cx.focus_handle(),
            _events: [typed, events],
        }
    }

    fn has_email(&self) -> bool {
        self.server.as_ref().is_none_or(|server| server.email)
    }

    fn failed(&self, error: String, fallback: &str, cx: &App) -> String {
        if error.trim().is_empty() {
            tr(fallback, cx)
        } else if self.server.is_none() {
            format!("{}: {error}", tr("sync.server-unreachable", cx))
        } else {
            error
        }
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        let email = self.email.read(cx).value().trim().to_string();
        if !is_email(&email) {
            self.problem = Some(tr("sync.login-invalid-email", cx));
            self.email.focus_handle(cx).focus(window, cx);
            return cx.notify();
        }
        self.is_busy = true;
        self.problem = None;
        let work = async move |core: Arc<RisukoCore>| core.request_otp(&email).await;
        cx.ask(window, work, |dialog, answer, window, cx| {
            dialog.is_busy = false;
            match answer {
                Ok(is_link_only) => dialog.sent(is_link_only, window, cx),
                Err(error) => {
                    dialog.problem = Some(dialog.failed(error, "sync.login-otp-fail", cx));
                }
            }
            cx.notify();
        });
        cx.notify();
    }

    fn sent(&mut self, is_link_only: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.step = if is_link_only { Step::Link } else { Step::Code };
        self.tried.clear();
        self.code
            .update(cx, |code, cx| code.set_value("", window, cx));
        if is_link_only {
            self.focus.focus(window, cx);
        } else {
            self.code.focus_handle(cx).focus(window, cx);
        }
        self.wait = RESEND_AFTER;
        self.countdown = Some(cx.spawn(async move |dialog, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let is_counting = dialog.update(cx, |dialog, cx| {
                dialog.wait = dialog.wait.saturating_sub(1);
                cx.notify();
                dialog.wait > 0
            });
            if !is_counting.unwrap_or(false) {
                break;
            }
        }));
    }

    fn verify(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy || self.step != Step::Code {
            return;
        }
        let code = digits(&self.code.read(cx).value());
        if code.len() != DIGITS {
            self.problem = Some(tr("sync.login-invalid-code", cx));
            return cx.notify();
        }
        let email = self.email.read(cx).value().trim().to_string();
        self.tried = code.clone();
        self.is_busy = true;
        self.problem = None;
        let work = async move |core: Arc<RisukoCore>| core.verify_otp(&email, &code).await;
        let dialog = cx.weak_entity();
        // Signing in closes the dialog, so the answer belongs to the window
        ask_core(work, window, cx, move |answer, window, cx| {
            let failure = answer.err();
            if failure.is_none() {
                toast::success(tr("sync.login-verify-success", cx), window, cx);
            }
            let _ = dialog.update(cx, |dialog, cx| {
                dialog.is_busy = false;
                match failure {
                    Some(error) => {
                        let error = dialog.failed(error, "sync.login-verify-fail", cx);
                        dialog.problem = Some(error);
                    }
                    None => cx.emit(DismissEvent),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn open_github(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = core(cx).github_oauth_url();
        self.step = Step::Github;
        self.problem = None;
        let opened = cx
            .background_executor()
            .spawn(async move { os_services::open_url(&url) });
        cx.spawn_in(window, async move |dialog, cx| {
            if opened.await.is_ok() {
                return;
            }
            let _ = dialog.update(cx, |dialog, cx| {
                dialog.step = Step::Email;
                dialog.problem = Some(tr("app.open-url-failed", cx));
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.step = Step::Email;
        self.problem = None;
        self.countdown = None;
        self.email.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn cancel(cx: &mut Context<Self>) -> Btn {
        Btn::new("login-cancel", tr("app.cancel", cx))
            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
    }

    fn back_button(&self, cx: &mut Context<Self>) -> Btn {
        Btn::new("login-back", tr("sync.login-back", cx))
            .quiet()
            .disabled(self.is_busy)
            .on_click(cx.listener(|dialog, _, window, cx| dialog.back(window, cx)))
    }

    fn resend(&self, cx: &mut Context<Self>) -> Btn {
        let label = if self.wait > 0 {
            let seconds = self.wait.to_string();
            i18n(cx).t_args("sync.login-resend-wait", &[("seconds", &seconds)])
        } else {
            tr("sync.login-resend", cx)
        };
        Btn::new("login-resend", label)
            .quiet()
            .first()
            .disabled(self.wait > 0 || self.is_busy)
            .on_click(cx.listener(|dialog, _, window, cx| dialog.send(window, cx)))
    }

    fn email_step(&self, sheet: Sheet, cx: &mut Context<Self>) -> Sheet {
        let has_email = self.has_email();
        // Without the handoff a link sign-in cannot be finished
        let has_github = self
            .server
            .as_ref()
            .is_some_and(|server| server.github && server.login_handoff);
        let mut sheet = sheet;
        if has_email {
            let field = text_field(&self.email, cx)
                .content_type(InputContentType::EmailAddress)
                .id("login-email");
            sheet = sheet.child(labelled(tr("sync.login-email", cx), field, cx));
        } else if !has_github {
            sheet = sheet.child(problem(tr("sync.login-no-methods", cx), cx));
        }
        if has_github {
            let github = Btn::new("login-github", tr("sync.login-github", cx))
                .with_icon(IconName::Github)
                .busy(self.step == Step::Github)
                .on_click(cx.listener(|dialog, _, window, cx| dialog.open_github(window, cx)));
            let waiting = (self.step == Step::Github).then(|| {
                Btn::new("login-github-cancel", tr("sync.login-back", cx))
                    .quiet()
                    .on_click(cx.listener(|dialog, _, window, cx| dialog.back(window, cx)))
            });
            let line = h_flex()
                .flex_row_dir(cx)
                .gap(gap::PEER)
                .child(div().flex().flex_col().flex_1().child(github))
                .children(waiting);
            sheet = sheet.child(line);
        }
        sheet = sheet.action(Self::cancel(cx));
        if !has_email {
            return sheet;
        }
        let send = Btn::new("login-send", tr("sync.login-send-code", cx))
            .primary()
            .busy(self.is_busy)
            .on_click(cx.listener(|dialog, _, window, cx| dialog.send(window, cx)));
        sheet.action(send)
    }
}

impl Focusable for Login {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.has_email() {
            self.email.focus_handle(cx)
        } else {
            self.focus.clone()
        }
    }
}

impl Dialog for Login {
    fn leave(&mut self, how: Leave, _: &mut Window, cx: &mut Context<Self>) {
        if how == Leave::Escape {
            cx.emit(DismissEvent);
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.step {
            Step::Email | Step::Github => self.send(window, cx),
            Step::Code => self.verify(window, cx),
            Step::Link => {}
        }
    }
}

impl Render for Login {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The first page also waits for GitHub
        let next = match self.step {
            Step::Email | Step::Github => Step::Email,
            Step::Code | Step::Link => self.step,
        };
        let (step, slot) = page_slot("login-slot", next, Axis::Horizontal, window, cx);
        let mut sheet = Sheet::new("login", tr("sync.login-title", cx)).slot(slot);
        let wrong = self.problem.clone().map(|text| problem(text, cx));
        sheet = match step {
            Step::Email | Step::Github => self.email_step(sheet, cx).children(wrong),
            Step::Code => {
                let field = text_field(&self.code, cx)
                    .content_type(InputContentType::OneTimeCode)
                    .text_center()
                    .text_size(sp(18.))
                    .font_features(tabular_nums())
                    .id("login-code");
                let verify = Btn::new("login-verify", tr("sync.login-verify", cx))
                    .primary()
                    .busy(self.is_busy)
                    .on_click(cx.listener(|dialog, _, window, cx| dialog.verify(window, cx)));
                sheet
                    .text(tr("sync.login-code-sent", cx))
                    .child(labelled(tr("sync.login-verify-code", cx), field, cx))
                    .children(wrong)
                    .start(self.resend(cx))
                    .action(self.back_button(cx))
                    .action(verify)
            }
            Step::Link => sheet
                .text(tr("sync.login-link-only", cx))
                .children(wrong)
                .action(self.back_button(cx))
                .action(Self::cancel(cx)),
        };
        // A column so that the sheet can still shrink to the window
        v_flex().min_h_0().track_focus(&self.focus).child(sheet)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::net::TcpListener;

    use gpui_kit::TestAppContext;
    use serde_json::json;

    use super::is_email;
    use crate::shell::{Command, Place};
    use crate::ui::stage::Stage;

    // A sync server that accepts the code 123456
    fn server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listen");
        let address = listener.local_addr().expect("address");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let (mut first, mut length) = (String::new(), 0);
                reader.read_line(&mut first).expect("request");
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).expect("header");
                    let line = line.to_ascii_lowercase();
                    if let Some(value) = line.strip_prefix("content-length:") {
                        length = value.trim().parse().expect("length");
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).expect("body");
                let is_right = String::from_utf8_lossy(&body).contains("123456");
                let (status, answer) = if first.contains("/config") {
                    ("200 OK", json!({ "authMethods": { "email": true } }))
                } else if first.contains("/verify-otp") && is_right {
                    let user = json!({ "id": "1", "email": "me@example.com" });
                    ("200 OK", json!({ "token": "t", "user": user }))
                } else if first.contains("/verify-otp") {
                    ("401 Unauthorized", json!({ "error": "Wrong code" }))
                } else {
                    let is_throttled = String::from_utf8_lossy(&body).contains("often@");
                    ("200 OK", json!({ "linkOnly": is_throttled }))
                };
                let answer = answer.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
            }
        });
        format!("http://{address}")
    }

    #[gpui_kit::test]
    fn six_digits_sign_in_by_themselves(cx: &mut TestAppContext) {
        let mut stage = Stage::new(&json!({ "cloud-sync-server-url": server() }), 1024., cx);
        stage.app(|cx| Command::Go(Place::Settings).send(cx));
        stage.click("pref-tab-Sync");
        stage.click("account-login");
        stage.wait_for("login-email");
        stage.input("often@example.com");
        stage.press("enter");
        stage.wait_for("login-back");
        stage.press("escape");
        stage.until("the link step to close", |stage| {
            stage.find("login-back").is_none()
        });

        stage.click("account-login");
        stage.wait_for("login-email");
        stage.input("me@example.com");
        stage.press("enter");
        stage.wait_for("login-code");
        stage.input("123456");
        stage.wait_for("account-logout");
        stage.until("the dialog to close", |stage| {
            stage.find("login-code").is_none()
        });
        assert_eq!(stage.setting("cloud-sync-token"), "t");

        stage.click("sync-deselect-all");
        stage.until("an empty choice", |stage| {
            stage.setting("cloud-sync-categories") == json!([])
        });
        stage.click("sync-cat-logs");
        stage.until("one category", |stage| {
            stage.setting("cloud-sync-categories") == json!(["logs"])
        });
    }

    #[test]
    fn email_addresses() {
        for good in ["user@example.com", "a.b+c@sub.domain.org"] {
            assert!(is_email(good), "{good}");
        }
        for bad in [
            "",
            "not-an-email",
            "a@b",
            "a@b.",
            "a b@example.com",
            "a@@example.com",
        ] {
            assert!(!is_email(bad), "{bad}");
        }
    }
}
