use gpui_kit::{Context, IntoElement, ParentElement as _, Render, Window};
use risuko_core::settings::Setting;
use risuko_core::utils::format::format_local_datetime;

use crate::shell::{os_services, update};
use crate::ui::kit::{switch, Btn, Group, Row};
use crate::ui::settings::change_one;
use crate::ui::shared::{prefs, tr};

const LAST_CHECK: &str = "last-check-update-time";

pub struct Updates {
    setting: &'static Setting,
}

impl Updates {
    pub fn new(setting: &'static Setting, _: &mut Window, _: &mut Context<Self>) -> Self {
        Self { setting }
    }
}

impl Render for Updates {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let version = Row::new(concat!("Risuko ", env!("CARGO_PKG_VERSION")));
        if os_services::updates_via_package_manager() {
            return Group::new().child(version);
        }
        let prefs = prefs(cx);
        let last = prefs
            .number(LAST_CHECK)
            .and_then(|ms| u64::try_from(ms).ok());
        let version = match last.filter(|ms| *ms > 0) {
            Some(ms) => version.hint(format!(
                "{}: {}",
                tr("preferences.last-check-update-time", cx),
                format_local_datetime(ms / 1000)
            )),
            None => version,
        };
        let check = Btn::new("pref-check-update", tr("app.check-updates-now", cx))
            .busy(update::is_busy(cx))
            .on_click(|_, window, cx| update::check(window, cx));
        let key = self.setting.key;
        let label = tr(self.setting.label, cx);
        let automatic = switch(
            "pref-auto-check-update",
            prefs.on(key),
            label.clone(),
            move |on, _, cx| change_one(key, on, cx),
        );
        Group::new()
            .child(version.control(check))
            .child(Row::new(label).control(automatic))
    }
}
