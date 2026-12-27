use std::sync::Arc;

use gpui_kit::{App, Window};
use risuko_core::policies::{CoreEvent, ScriptPair};
use risuko_core::tasks::TaskError;
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use crate::ui::dialogs::cloudflare::{self, Challenge};
use crate::ui::dialogs::confirm::{Answer, Confirm};
use crate::ui::dialogs::schedule;
use crate::ui::kit::toast::{Kind, Toast};
use crate::ui::shared::{ask_core, i18n, ltr_run, tell_error, tr};
use crate::ui::system::open_url;
use crate::ui::tasks::error_text;

const ERROR_CODES: &str = "https://risuko.app/docs/reference/error-codes";

pub fn show(event: &CoreEvent, window: &mut Window, cx: &mut App) {
    let t = i18n(cx);
    let about = |key: &str, name: &str| t.t_args(key, &[("taskName", name)]);
    // News about the queue replaces the last news, results stay
    let is_passing = matches!(
        event,
        CoreEvent::DownloadStarted { .. }
            | CoreEvent::DownloadStopped { .. }
            | CoreEvent::DownloadPaused { .. }
    );
    let (kind, text) = match event {
        CoreEvent::DownloadStarted { name, .. } => {
            (Kind::Info, about("task.download-start-message", name))
        }
        CoreEvent::DownloadStopped { name, .. } => {
            (Kind::Info, about("task.download-stop-message", name))
        }
        CoreEvent::DownloadPaused {
            name,
            user_initiated: false,
            count,
            ..
        } => {
            let count = count.to_string();
            let text = match count.as_str() {
                "1" => about("task.download-pause-message", name),
                _ => t.t_args("task.download-pause-count-message", &[("count", &count)]),
            };
            (Kind::Info, text)
        }
        CoreEvent::DownloadComplete {
            name,
            seeding: true,
            ..
        } => {
            let done = about("task.bt-download-complete-message", name);
            let hint = t.t("task.bt-download-complete-tips");
            let toast = Toast::new(Kind::Success, done).detail(hint);
            return toast.show(window, cx);
        }
        CoreEvent::DownloadComplete {
            name,
            missing_parts: true,
            ..
        } => (Kind::Warning, about("task.missing-parts-message", name)),
        CoreEvent::DownloadComplete { name, .. } => {
            (Kind::Success, about("task.download-complete-message", name))
        }
        CoreEvent::FilesChecked {
            name,
            missing,
            paused,
            ..
        } => {
            let (kind, key) = match missing {
                0 => (Kind::Success, "task.check-files-complete"),
                _ if *paused => (Kind::Info, "task.check-files-missing"),
                _ => (Kind::Warning, "task.check-files-damaged"),
            };
            let size = bytes_to_size(*missing);
            (kind, t.t_args(key, &[("taskName", name), ("size", &size)]))
        }
        CoreEvent::DownloadFailed {
            name,
            error,
            will_retry: false,
            ..
        } => return show_failure(name, error, window, cx),
        CoreEvent::MissedSchedules { tasks } => {
            return schedule::open_missed(tasks.clone(), window, cx);
        }
        CoreEvent::CloudflareChallenge {
            gid,
            name,
            host,
            url,
            retried,
        } => {
            let challenge = Challenge {
                gid: gid.clone(),
                name: name.clone(),
                host: host.clone(),
                url: url.clone(),
                was_retried: *retried,
            };
            return cloudflare::open(challenge, window, cx);
        }
        CoreEvent::ScriptNeedsApproval { command, args } => {
            return ask_about_script(command.clone(), args.clone(), window, cx);
        }
        CoreEvent::DownloadPaused { .. }
        | CoreEvent::DownloadFailed { .. }
        | CoreEvent::TaskListChanged
        | CoreEvent::StatUpdated(_)
        | CoreEvent::UploadsChanged
        | CoreEvent::ShareUpdated
        | CoreEvent::AuthChanged
        | CoreEvent::PreferencesChanged
        | CoreEvent::ShutdownCountdown { .. }
        | CoreEvent::ShutdownTriggered
        | CoreEvent::KeepAwake { .. } => return,
    };
    let toast = Toast::new(kind, text);
    let toast = if is_passing {
        toast.replacing("queue")
    } else {
        toast
    };
    toast.show(window, cx);
}

fn missing_tool(error: &TaskError) -> Option<&'static str> {
    let message = error.message.to_ascii_lowercase();
    if message.contains("needs ffmpeg") {
        return Some("ffmpeg");
    }
    let lacks_ytdlp = error.code == "540"
        || message.contains("yt-dlp is not available")
        || message.contains("yt-dlp") && message.contains("command not found");
    lacks_ytdlp.then_some("yt-dlp")
}

fn show_failure(name: &str, error: &TaskError, window: &Window, cx: &mut App) {
    let t = i18n(cx);
    let tool = missing_tool(error);
    let key = match error.code.as_str() {
        _ if tool.is_some() => "task.media-tool-required",
        "541" => "task.media-auth-required",
        "542" => "task.media-format-unavailable",
        _ => "task.download-error-message",
    };
    let args = [("taskName", name), ("tool", tool.unwrap_or_default())];
    let text = t.t_args(key, &args);
    let reason = error_text(error, &t).filter(|_| key == "task.download-error-message");
    let is_long = tool.is_some() || error.repair.is_some();
    let toast = Toast::new(Kind::Error, text)
        .detail(reason.unwrap_or_default())
        .lasting(if is_long { 9 } else { 5 });
    let toast = match reference_of(&error.code) {
        Some(page) => toast.action(t.t("task.open-error-code-reference"), move |window, cx| {
            open_url(&page, window, cx);
        }),
        None => toast,
    };
    toast.show(window, cx);
}

pub fn reference_of(code: &str) -> Option<String> {
    let is_known = code.len() == 3 && code != "000" && code.bytes().all(|b| b.is_ascii_digit());
    is_known.then(|| format!("{ERROR_CODES}#{code}"))
}

// What the user approves, with hidden characters written out
pub fn script_summary(pair: &ScriptPair, cx: &App) -> String {
    let (program, given) = pair.visible_summary();
    let locale = i18n(cx).locale();
    let (program, given) = (ltr_run(locale, &program), ltr_run(locale, &given));
    let mut code = format!(
        "{}: {program}",
        tr("preferences.completion-script-command", cx)
    );
    if !pair.args.trim().is_empty() {
        code += &format!(
            "\n{}: {given}",
            tr("preferences.completion-script-args", cx)
        );
    }
    code
}

fn ask_about_script(command: String, args: String, window: &mut Window, cx: &mut App) {
    let code = script_summary(&ScriptPair::new(&command, &args), cx);
    Confirm::ask("script", tr("preferences.completion-script", cx), cx)
        .text(tr("preferences.script-approval-text", cx))
        .code(code)
        .yes(tr("preferences.script-approval-allow", cx))
        .no(tr("preferences.script-approval-deny", cx))
        .careful()
        .then(window, cx, move |answer, window, cx| {
            let answered = |core: Arc<RisukoCore>| async move {
                let pair = ScriptPair::new(&command, &args);
                if answer == Answer::No {
                    core.policies.scripts.decline(&pair);
                    return Ok(());
                }
                core.policies.scripts.approve_and_run(&pair).await
            };
            ask_core(answered, window, cx, tell_error);
        });
}
