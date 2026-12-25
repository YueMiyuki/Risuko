use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, img, px, App, AppContext as _, Context, DismissEvent, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
    Window,
};
use risuko_core::i18n::ltr_value;
use risuko_core::utils::format::current_year;

use crate::shell::{os_services, update};
use crate::ui::kit::modal::{self, Dialog, Leave};
use crate::ui::kit::{Btn, Sheet, TextStyle as _};
use crate::ui::shared::{core, i18n, tr};
use crate::ui::spacing::gap;
use crate::ui::system::{copy, open_url};
use crate::ui::theme::Palette;

const SITE: &str = "https://risuko.app";
const SOURCE: &str = "https://github.com/YueMiyuki/Risuko";
const PLATFORM: &str = if cfg!(target_os = "macos") {
    "macOS"
} else if cfg!(target_os = "windows") {
    "Windows"
} else {
    "Linux"
};

struct About {
    engine: String,
    features: Vec<String>,
    focus: FocusHandle,
}

impl EventEmitter<DismissEvent> for About {}

pub fn open(window: &mut Window, cx: &mut App) {
    if modal::raise::<About>(window, cx).is_some() {
        return;
    }
    let info = core(cx).engine_version();
    let text = |value: &serde_json::Value| value.as_str().map(str::to_string);
    let features = info["enabledFeatures"].as_array();
    let dialog = cx.new(|cx| About {
        engine: text(&info["version"]).unwrap_or_default(),
        features: features.into_iter().flatten().filter_map(text).collect(),
        focus: cx.focus_handle(),
    });
    modal::open(&dialog, window, cx);
}

impl Focusable for About {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Dialog for About {
    fn leave(&mut self, _: Leave, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

fn link(id: &'static str, label: String, url: &str) -> Btn {
    let url = url.to_string();
    Btn::new(id, label)
        .quiet()
        .small()
        .on_click(move |_, window, cx| open_url(&url, window, cx))
}

impl Render for About {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let t = i18n(cx);
        let version = env!("CARGO_PKG_VERSION");
        let engine = format!("{} {}", t.t("about.engine-version"), self.engine);
        let features = ltr_value(t.locale(), &self.features.join(" · "));
        let info = format!("Risuko {version}\nEngine {}\n{PLATFORM}", self.engine);
        let facts = v_flex()
            .items_center()
            .gap(gap::BOUND)
            .text_center()
            .note(&p)
            .child(engine)
            .child(div().max_w_full().child(features));
        let brand = link(
            "about-brand-link",
            format!("© {} Risuko", current_year()),
            SITE,
        );
        let links = h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .justify_center()
            .child(link("about-gh", "GitHub".to_string(), SOURCE))
            .child(link(
                "about-rel",
                t.t("about.release"),
                &format!("{SOURCE}/releases"),
            ))
            .child(link(
                "about-sup",
                t.t("about.support"),
                &format!("{SOURCE}/issues"),
            ))
            .child(link(
                "about-lic",
                t.t("about.license"),
                &format!("{SOURCE}/blob/main/LICENSE"),
            ));
        let links = v_flex().items_center().child(links).child(brand);
        let copy_info = Btn::new("about-copy-info", tr("about.copy-info", cx))
            .on_click(move |_, window, cx| copy(info.clone(), "about.copied", window, cx));
        let check = (!os_services::updates_via_package_manager()).then(|| {
            Btn::new("about-updates", tr("about.check-updates", cx))
                .primary()
                .busy(update::is_busy(cx))
                .on_click(|_, window, cx| update::check(window, cx))
        });
        let mut sheet = Sheet::new("about-dialog", "Risuko")
            .mark(img("logo.svg").size(px(56.)))
            .text(format!("v{version} · {}", t.t("about.tagline")))
            .width(440.)
            .child(facts)
            .child(links)
            .action(copy_info);
        if let Some(check) = check {
            sheet = sheet.action(check);
        }
        div().track_focus(&self.focus).child(sheet)
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use serde_json::json;

    use crate::shell::Command;
    use crate::ui::kit::toast::Kind;
    use crate::ui::stage::Stage;

    #[gpui_kit::test]
    fn about_copies_the_versions_and_closes(cx: &mut TestAppContext) {
        let mut stage = Stage::new(&json!({}), 1000., cx);
        stage.app(|cx| Command::About.send(cx));
        stage.click("about-copy-info");
        assert_eq!(stage.last_toast().map(|toast| toast.0), Some(Kind::Success));
        let copied = stage.app(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert!(copied.is_some_and(|text| text.starts_with("Risuko ")));
        stage.press("escape");
        assert!(stage.find("about-dialog").is_none());
    }
}
