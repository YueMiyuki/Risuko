use std::collections::BTreeMap;

use gpui_kit::App;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use gpui_kit::{Global, SystemNotification};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::ui::shared::{core, run_on_core};

// The folder that a click on the notification with this tag shows
#[cfg(any(target_os = "macos", target_os = "windows"))]
#[derive(Default)]
struct Clicks {
    sent: u64,
    folders: BTreeMap<String, String>,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl Global for Clicks {}

pub fn install_notification_handler(cx: &mut App) {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    cx.on_system_notification_response(|response, cx| {
        let tag = response.tag.to_string();
        if let Some(folder) = cx.default_global::<Clicks>().folders.remove(&tag) {
            cx.background_executor()
                .spawn(async move {
                    let _ = super::reveal_in_folder(folder.as_ref());
                })
                .detach();
        }
    });
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let _ = cx;
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn show_system(title: String, body: String, folder: Option<String>, cx: &mut App) {
    let clicks = cx.default_global::<Clicks>();
    clicks.sent += 1;
    let tag = format!("risuko-notify-{:020}", clicks.sent);
    if let Some(folder) = folder {
        clicks.folders.insert(tag.clone(), folder);
        // the oldest of those nobody clicked
        if clicks.folders.len() > 64 {
            clicks.folders.pop_first();
        }
    }
    cx.show_system_notification(SystemNotification {
        tag: tag.into(),
        title: title.into(),
        body: body.into(),
        actions: Vec::new(),
    });
}

// Without a bundle macOS refuses notifications of its own
#[cfg(target_os = "macos")]
fn show_with_script(title: String, body: String, cx: &App) {
    run_on_core(&core(cx), |_| async move {
        let _ = tokio::task::spawn_blocking(move || {
            std::process::Command::new("osascript")
                .args(["-e", "on run argv", "-e"])
                .arg("display notification (item 1 of argv) with title (item 2 of argv)")
                .args(["-e", "end run", "--", &body, &title])
                .status()
        })
        .await;
    });
}

pub fn show_os_notification(title: String, body: String, folder: Option<String>, cx: &mut App) {
    #[cfg(target_os = "linux")]
    run_on_core(&core(cx), |_| async move {
        if let Err(err) = linux::show(&title, &body, folder).await {
            tracing::warn!("Desktop notification failed: {err}");
        }
    });
    #[cfg(target_os = "macos")]
    {
        let is_bundled = std::env::current_exe()
            .is_ok_and(|exe| exe.to_string_lossy().contains(".app/Contents/MacOS/"));
        if is_bundled {
            show_system(title, body, folder, cx);
        } else {
            show_with_script(title, body, cx);
        }
    }
    #[cfg(target_os = "windows")]
    show_system(title, body, folder, cx);
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let _ = (title, body, folder, cx);
}

#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
struct ClickTargets {
    daemon: String,
    folders: BTreeMap<u32, String>,
}

#[cfg(any(target_os = "linux", test))]
impl ClickTargets {
    fn insert(&mut self, daemon: &str, id: u32, folder: String) {
        // a restarted daemon numbers its notifications from the start again
        if self.daemon != daemon {
            self.folders.clear();
            self.daemon = daemon.to_string();
        }
        self.folders.insert(id, folder);
        if self.folders.len() > 1024 {
            self.folders.pop_first();
        }
    }

    fn take(&mut self, daemon: &str, id: u32, action: Option<&str>) -> Option<String> {
        if daemon != self.daemon || action.is_some_and(|a| a != "default") {
            return None;
        }
        let folder = self.folders.remove(&id);
        action.and(folder)
    }
}

// one connection for every notification; GNOME sends the click signals to the sender only
#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    use ashpd::zbus::{self, message::Type, zvariant::Value};
    use futures_lite::StreamExt as _;

    use super::ClickTargets;

    const SERVICE: &str = "org.freedesktop.Notifications";
    const PATH: &str = "/org/freedesktop/Notifications";

    #[derive(Clone)]
    struct Notifier {
        connection: zbus::Connection,
        targets: Arc<Mutex<ClickTargets>>,
        listener: Option<tokio::task::AbortHandle>,
    }

    async fn notifier() -> zbus::Result<Notifier> {
        static NOTIFIER: tokio::sync::Mutex<Option<Notifier>> = tokio::sync::Mutex::const_new(None);
        let mut slot = NOTIFIER.lock().await;
        let alive = slot.take().filter(|n| {
            !n.connection.is_closed() && n.listener.as_ref().is_none_or(|l| !l.is_finished())
        });
        let notifier = match alive {
            Some(notifier) => notifier,
            None => connect().await?,
        };
        Ok(slot.insert(notifier).clone())
    }

    async fn connect() -> zbus::Result<Notifier> {
        let connection = zbus::Connection::session().await?;
        let targets = Arc::<Mutex<ClickTargets>>::default();
        let rule = zbus::MatchRule::builder()
            .msg_type(Type::Signal)
            .path(PATH)?
            .interface(SERVICE)?
            .build();
        // subscribes before the first Notify; without it notifications are still shown
        let listener = match zbus::MessageStream::for_match_rule(rule, &connection, None).await {
            Ok(signals) => Some(tokio::spawn(listen(signals, targets.clone())).abort_handle()),
            Err(err) => {
                tracing::warn!("Notification clicks unavailable: {err}");
                None
            }
        };
        Ok(Notifier {
            connection,
            targets,
            listener,
        })
    }

    async fn listen(mut signals: zbus::MessageStream, targets: Arc<Mutex<ClickTargets>>) {
        while let Some(Ok(message)) = signals.next().await {
            let header = message.header();
            let (Some(daemon), Some(member)) = (header.sender(), header.member()) else {
                continue;
            };
            let body = message.body();
            let (id, action) = match member.as_str() {
                "ActionInvoked" => match body.deserialize::<(u32, String)>() {
                    Ok((id, action)) => (id, Some(action)),
                    Err(_) => continue,
                },
                "NotificationClosed" => match body.deserialize::<(u32, u32)>() {
                    Ok((id, _)) => (id, None),
                    Err(_) => continue,
                },
                _ => continue,
            };
            let folder = targets
                .lock()
                .ok()
                .and_then(|mut t| t.take(daemon.as_str(), id, action.as_deref()));
            if let Some(folder) = folder {
                tokio::task::spawn_blocking(move || {
                    let _ = crate::shell::os_services::reveal_in_folder(Path::new(&folder));
                });
            }
        }
    }

    fn escape_markup(text: &str) -> String {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    }

    async fn show_in_sandbox(title: &str, body: &str) -> Result<(), ashpd::Error> {
        use ashpd::desktop::notification::{Notification, NotificationProxy};
        use ashpd::desktop::Icon;

        static SENT: AtomicU64 = AtomicU64::new(1);
        let proxy = NotificationProxy::new().await?;
        let number = SENT.fetch_add(1, Ordering::Relaxed);
        let id = format!("risuko-{}-{number}", std::process::id());
        let notification = Notification::new(title)
            .body(body)
            .icon(Icon::with_names(["app.risuko.Risuko"]));
        proxy.add_notification(&id, notification).await
    }

    pub(super) async fn show(
        title: &str,
        body: &str,
        folder: Option<String>,
    ) -> Result<(), String> {
        if ashpd::is_sandboxed() {
            return show_in_sandbox(title, body)
                .await
                .map_err(|e| e.to_string());
        }
        let body = escape_markup(body);
        send(title, &body, folder).await.map_err(|e| e.to_string())
    }

    async fn send(title: &str, body: &str, folder: Option<String>) -> zbus::Result<()> {
        let notifier = notifier().await?;
        let actions: &[&str] = if folder.is_some() {
            &["default", "Open"]
        } else {
            &[]
        };
        let reply = notifier
            .connection
            .call_method(
                Some(SERVICE),
                PATH,
                Some(SERVICE),
                "Notify",
                &(
                    "Risuko",
                    0_u32,
                    "app.risuko.Risuko",
                    title,
                    body,
                    actions,
                    HashMap::<&str, Value<'_>>::new(),
                    -1_i32,
                ),
            )
            .await?;
        let header = reply.header();
        if let (Some(folder), Some(daemon)) = (folder, header.sender()) {
            let id = reply.body().deserialize::<u32>()?;
            if let Ok(mut targets) = notifier.targets.lock() {
                targets.insert(daemon.as_str(), id, folder);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::ClickTargets;

    #[test]
    fn notification_clicks_open_only_their_own_folder() {
        let mut targets = ClickTargets::default();
        targets.insert(":1.5", 1, "/a".into());
        targets.insert(":1.5", 2, "/b".into());
        assert_eq!(targets.take(":1.9", 1, Some("default")), None);
        assert_eq!(targets.take(":1.5", 1, Some("other")), None);
        assert_eq!(
            targets.take(":1.5", 1, Some("default")).as_deref(),
            Some("/a")
        );
        assert_eq!(targets.take(":1.5", 2, None), None);
        assert!(targets.folders.is_empty());

        for id in 0..2000 {
            targets.insert(":1.5", id, "/c".into());
        }
        assert_eq!(targets.folders.len(), 1024);
        targets.insert(":1.7", 1, "/d".into());
        assert_eq!(targets.folders.len(), 1);
    }
}
