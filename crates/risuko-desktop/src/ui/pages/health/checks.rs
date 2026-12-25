use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::{AnyElement, Context, IntoElement as _, ScrollHandle, Subscription, Task, Window};
use risuko_core::health::{HealthPlatformContext, HealthStatus};
use risuko_core::policies::CoreEvent;
use risuko_core::utils::format::format_local_datetime_with_secs;

use super::report::{status_label, Answer, Fix, Group, Run};
use crate::shell::{os_services, Command};
use crate::ui::kit::{toast, Btn};
use crate::ui::shared::{core, core_events, i18n, tr, AskCore as _};
use crate::ui::system;
use crate::ui::tasks::may_follow;

const REFRESH_EVERY: Duration = Duration::from_secs(15);

#[derive(Debug)]
pub(super) struct Section {
    pub group: Group,
    pub answer: Answer,
    pub running: Option<Run>,
    // None until the first answer says whether something is wrong
    pub is_open: Option<bool>,
    asked: u32,
    answered_ms: u64,
}

impl Section {
    fn new(group: Group) -> Self {
        Self {
            group,
            answer: Answer::default(),
            running: None,
            is_open: None,
            asked: 0,
            answered_ms: 0,
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(self.running, Some(Run::Quick | Run::Deep))
            || self.running.is_some() && self.answered_ms == 0
    }
}

pub(super) struct Checks {
    pub(super) sections: Vec<Section>,
    pub(super) error: Option<String>,
    pub(super) is_restarting: bool,
    pub(super) scroll: ScrollHandle,
    timer: Option<Task<()>>,
    _watched: [Subscription; 2],
}

impl Checks {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let events = core_events(cx);
        let watched = [
            cx.subscribe(&events, |checks, _, event, _| {
                if matches!(event, CoreEvent::PreferencesChanged) {
                    let sections = checks.sections.iter_mut();
                    sections.for_each(|section| section.answer.has_probes = false);
                }
            }),
            cx.observe_window_activation(window, |checks, window, cx| {
                if checks.timer.is_some() && window.is_window_active() {
                    checks.run_all(Run::Quiet, window, cx);
                }
            }),
        ];
        Self {
            sections: Group::ALL.map(Section::new).into(),
            error: None,
            is_restarting: false,
            scroll: ScrollHandle::new(),
            timer: None,
            _watched: watched,
        }
    }

    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.timer.is_some() {
            return;
        }
        self.run_all(Run::Quiet, window, cx);
        self.timer = Some(cx.spawn_in(window, async move |checks, cx| loop {
            cx.background_executor().timer(REFRESH_EVERY).await;
            let alive = checks.update_in(cx, |checks, window, cx| {
                if may_follow(window, cx) {
                    checks.run_all(Run::Quiet, window, cx);
                }
            });
            if alive.is_err() {
                break;
            }
        }));
    }

    pub fn stop(&mut self) {
        self.timer = None;
    }

    fn run_all(&mut self, run: Run, window: &mut Window, cx: &mut Context<Self>) {
        for index in 0..self.sections.len() {
            // The timer overtakes no run, and waits while the engine restarts
            let is_taken = self.is_restarting || self.sections[index].running.is_some();
            if run != Run::Quiet || !is_taken {
                self.run(index, run, window, cx);
            }
        }
    }

    // One request for each group, so a slow one holds no other back
    pub(super) fn run(
        &mut self,
        index: usize,
        run: Run,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(section) = self.sections.get_mut(index) else {
            return;
        };
        section.asked += 1;
        section.running = Some(run);
        let (asked, group) = (section.asked, section.group);
        let sleep_inhibit_active = os_services::sleep_inhibit_active();
        cx.notify();
        cx.ask(
            window,
            move |core| async move {
                let autostart_enabled = if group == Group::System {
                    tokio::task::spawn_blocking(os_services::is_autostart_enabled)
                        .await
                        .ok()
                } else {
                    None
                };
                let platform = HealthPlatformContext {
                    autostart_enabled,
                    sleep_inhibit_active,
                    vault_enabled: false,
                };
                let wanted = [group.id().to_string()];
                core.run_health_checks(Some(&wanted), run == Run::Deep, platform)
                    .await
            },
            move |checks, report, _, cx| {
                let Some(section) = checks.sections.get_mut(index) else {
                    return;
                };
                if section.asked != asked {
                    return;
                }
                section.running = None;
                match report {
                    Ok(report) => {
                        let found = report.categories.into_iter().flat_map(|c| c.checks);
                        section.answer.take(found.collect(), run);
                        section.answered_ms = report.generated_at_ms;
                        let is_wrong = section.answer.status() != HealthStatus::Ok;
                        section.is_open.get_or_insert(is_wrong);
                        checks.error = None;
                    }
                    Err(error) => checks.error = Some(error),
                }
                cx.notify();
            },
        );
    }

    pub(super) fn toggle(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(section) = self.sections.get_mut(index) {
            section.is_open = Some(section.is_open != Some(true));
            cx.notify();
        }
    }

    pub(super) fn apply(&mut self, fix: Fix, window: &mut Window, cx: &mut Context<Self>) {
        match fix {
            Fix::Setting(key) => {
                if let Some(setting) = risuko_core::settings::Setting::find(key) {
                    Command::FindSetting(tr(setting.label, cx)).send(cx);
                }
            }
            Fix::OpenLogFolder => {
                let folder = core(cx).log_dir.clone();
                system::in_background(move || os_services::open_path(&folder), window, cx);
            }
            Fix::RestartEngine => {
                self.is_restarting = true;
                cx.notify();
                cx.ask(
                    window,
                    |core| async move { core.restart_engine().await },
                    |checks, done, window, cx| {
                        checks.is_restarting = false;
                        if let Err(error) = done {
                            toast::error(error, window, cx);
                        }
                        checks.run_all(Run::Quick, window, cx);
                    },
                );
            }
        }
    }

    pub fn caption(&self, cx: &gpui_kit::App) -> Option<String> {
        let at = self.sections.iter().map(|s| s.answered_ms).max()?;
        if at == 0 {
            return None;
        }
        let count = |status| -> usize {
            let sections = self.sections.iter();
            sections.map(|s| s.answer.count(status)).sum()
        };
        let mut parts: Vec<String> = [HealthStatus::Fail, HealthStatus::Warn]
            .into_iter()
            .filter_map(|status| {
                let count = count(status);
                (count > 0).then(|| format!("{count} {}", tr(status_label(status), cx)))
            })
            .collect();
        if parts.is_empty() {
            parts.push(tr(status_label(HealthStatus::Ok), cx));
        }
        let at = format_local_datetime_with_secs(at);
        let at = at.split_once(' ').map_or(at.as_str(), |(_, time)| time);
        parts.push(format!("{} {at}", tr("health.last-run", cx)));
        Some(parts.join(" · "))
    }

    // Statuses and messages only: the details of a check can name more than the screen shows
    fn report(&self, cx: &gpui_kit::App) -> String {
        let t = i18n(cx);
        let mut text = format!("Risuko {}", env!("CARGO_PKG_VERSION"));
        for section in &self.sections {
            let name = t.t(&format!("health.categories.{}", section.group.id()));
            text.push_str(&format!("\n\n{name}"));
            for check in &section.answer.checks {
                let status = t.t(status_label(check.status));
                text.push_str(&format!("\n[{status}] {}", check.message));
            }
        }
        text
    }

    pub fn actions(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let is_running = self.sections.iter().any(Section::is_busy);
        let has_none = self.sections.iter().all(|s| s.answered_ms == 0);
        let copy = Btn::icon("health-copy", IconName::Copy, tr("health.copy-report", cx))
            .disabled(has_none)
            .on_click(cx.listener(|checks, _, window, cx| {
                let report = checks.report(cx);
                system::copy(report, "share.copied", window, cx);
            }));
        let run = Btn::new("health-full", tr("health.run-all", cx))
            .with_icon(IconName::RefreshCw)
            .primary()
            .busy(is_running)
            .on_click(cx.listener(|checks, _, window, cx| {
                checks.run_all(Run::Deep, window, cx);
            }));
        vec![copy.into_any_element(), run.into_any_element()]
    }
}
