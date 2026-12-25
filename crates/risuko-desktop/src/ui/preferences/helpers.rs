use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::base::{Disableable as _, LayoutDirection, LogicalStyledExt as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, App, ClickEvent, Div, ElementId, Hsla, IntoElement, ParentElement as _,
    SharedString, Styled as _, Window,
};
use risuko_core::engine::upload::{SinkConfig, UploadRule, UploadSinkRecord};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::bytes_to_size;
use serde_json::{json, Value};

use crate::ui::motion::rtl_icon;
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, RisukoPalette};
use crate::ui::widgets::{card_box, ModalFrame, UiBtn};

pub const DEFAULT_ED2K_SERVERS: &str =
    "176.123.5.89:4725,45.82.80.155:5687,85.239.33.123:4232,91.208.162.87:4232,145.239.2.134:4661";
pub const DEFAULT_CLIPBOARD_EXTENSIONS: &[&str] = &[
    "zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "xz", "zst", "iso", "img", "dmg", "pkg", "exe",
    "msi", "apk", "apks", "xapk", "deb", "rpm", "appimage", "bin", "mp4", "mkv", "avi", "mov",
    "webm", "flv", "wmv", "m4v", "mp3", "flac", "wav", "m4a", "aac", "ogg", "opus", "pdf", "epub",
    "mobi", "azw3", "docx", "xlsx", "pptx", "odt", "jar", "torrent", "meta4", "metalink",
];
pub const FILE_CATEGORIES: [&str; 6] = [
    "music",
    "video",
    "image",
    "document",
    "compressed",
    "program",
];
pub const TASK_KIND_OPTIONS: [&str; 6] = ["http", "torrent", "m3u8", "ftp", "ed2k", "slsk"];
pub const PROXY_SCOPES: [&str; 3] = ["download", "update-app", "update-trackers"];
pub const GIB: u64 = 1024 * 1024 * 1024;
pub const MIB: u64 = 1024 * 1024;
pub const TIB: u64 = 1024 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeedUnit {
    Kb,
    Mb,
}

impl SpeedUnit {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Kb => "K",
            Self::Mb => "M",
        }
    }

    pub fn from_code(code: &str) -> Self {
        if code.eq_ignore_ascii_case("M") {
            Self::Mb
        } else {
            Self::Kb
        }
    }
}

pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

pub fn cfg_str(cfg: &Value, key: &str, default: &str) -> String {
    match cfg.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => default.to_string(),
    }
}

pub fn cfg_bool(cfg: &Value, key: &str, default: bool) -> bool {
    match cfg.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => true,
            "false" | "0" | "no" | "off" => false,
            _ => default,
        },
        Some(Value::Number(n)) => n.as_i64().is_some_and(|v| v != 0),
        _ => default,
    }
}

pub fn cfg_u64(cfg: &Value, key: &str, default: u64) -> u64 {
    cfg.get(key)
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64))
                .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        })
        .unwrap_or(default)
}

pub fn cfg_str_list(cfg: &Value, key: &str) -> Vec<String> {
    cfg.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub fn proxy_field<'a>(cfg: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = cfg.get("proxy")?;
    for seg in path {
        cur = cur.get(*seg)?;
    }
    Some(cur)
}

pub fn proxy_str(cfg: &Value, path: &[&str], legacy_key: Option<&str>) -> String {
    if let Some(s) = proxy_field(cfg, path).and_then(Value::as_str) {
        return s.to_string();
    }
    legacy_key
        .and_then(|k| cfg.get(k).and_then(Value::as_str))
        .unwrap_or("")
        .to_string()
}

pub fn proxy_bool(cfg: &Value, path: &[&str], legacy_key: Option<&str>) -> bool {
    if let Some(b) = proxy_field(cfg, path).and_then(Value::as_bool) {
        return b;
    }
    legacy_key
        .and_then(|k| cfg.get(k).and_then(Value::as_bool))
        .unwrap_or(false)
}

pub fn split_speed_limit(raw: Option<&Value>) -> (u64, SpeedUnit) {
    let text = match raw {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    if text.is_empty() || text == "0" {
        return (0, SpeedUnit::Kb);
    }
    let upper = text.to_ascii_uppercase();
    if let Some(num) = upper.strip_suffix('M') {
        return (num.trim().parse::<u64>().unwrap_or(0), SpeedUnit::Mb);
    }
    if let Some(num) = upper.strip_suffix('K') {
        return (num.trim().parse::<u64>().unwrap_or(0), SpeedUnit::Kb);
    }
    let val = upper.parse::<u64>().unwrap_or(0);
    if val >= 1024 * 1024 && val.is_multiple_of(1024 * 1024) {
        (val / (1024 * 1024), SpeedUnit::Mb)
    } else if val >= 1024 && val.is_multiple_of(1024) {
        (val / 1024, SpeedUnit::Kb)
    } else {
        (val, SpeedUnit::Kb)
    }
}

pub fn format_speed_limit(amount: u64, unit: SpeedUnit) -> Value {
    let clamped = amount.min(65535);
    if clamped == 0 {
        json!(0)
    } else {
        json!(format!("{clamped}{}", unit.as_str()))
    }
}

pub fn comma_to_lines(raw: &str) -> String {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn lines_to_comma(raw: &str) -> String {
    raw.split([',', '\r', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(",")
}

pub fn parse_extensions(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(|c: char| c == ',' || c.is_whitespace()) {
        let cleaned = part.trim().trim_start_matches('.').to_ascii_lowercase();
        if !cleaned.is_empty() && !out.contains(&cleaned) {
            out.push(cleaned);
        }
    }
    out
}

pub fn format_binary_bytes(bytes: u64) -> String {
    let units = [(TIB, "TiB"), (GIB, "GiB"), (MIB, "MiB")];
    for (div, unit) in units {
        if bytes >= div {
            let amt = bytes as f64 / div as f64;
            if (amt.fract()).abs() < 0.005 {
                return format!("{} {unit}", amt as u64);
            }
            return format!("{amt:.1} {unit}");
        }
    }
    format!("{bytes} B")
}

pub fn effective_p2p_proxy(proxy: &Value) -> (String, String, String, String) {
    let p2p = proxy.get("p2p").unwrap_or(&Value::Null);
    if !p2p.get("enable").and_then(Value::as_bool).unwrap_or(false) {
        return (String::new(), String::new(), String::new(), String::new());
    }
    let server = p2p
        .get("server")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let bypass = if server.is_empty() {
        String::new()
    } else {
        p2p.get("bypass")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let udp = p2p.get("udp").unwrap_or(&Value::Null);
    let raw_udp_server = udp
        .get("server")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let udp_server = if raw_udp_server.is_empty() {
        server.clone()
    } else {
        raw_udp_server.clone()
    };
    let udp_bypass = if raw_udp_server.is_empty() {
        bypass.clone()
    } else {
        udp.get("bypass")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    (server, bypass, udp_server, udp_bypass)
}

pub fn p2p_proxy_profile_changed(before: &Value, after: &Value) -> bool {
    effective_p2p_proxy(before) != effective_p2p_proxy(after)
}

fn norm_endpoint(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_ascii_lowercase()
}

pub fn same_sink_server(a: &SinkConfig, b: &SinkConfig) -> bool {
    match (a, b) {
        (SinkConfig::Webdav(x), SinkConfig::Webdav(y)) => {
            norm_endpoint(&x.endpoint) == norm_endpoint(&y.endpoint)
        }
        (SinkConfig::S3(x), SinkConfig::S3(y)) => {
            norm_endpoint(&x.endpoint) == norm_endpoint(&y.endpoint)
                && x.bucket.trim() == y.bucket.trim()
        }
        (SinkConfig::Sftp(x), SinkConfig::Sftp(y)) => {
            x.host.trim().eq_ignore_ascii_case(y.host.trim()) && x.port == y.port
        }
        (SinkConfig::Ftp(x), SinkConfig::Ftp(y)) => {
            x.host.trim().eq_ignore_ascii_case(y.host.trim())
                && x.port == y.port
                && x.secure == y.secure
        }
        _ => false,
    }
}

pub fn secret_missing(config: &SinkConfig) -> bool {
    match config {
        SinkConfig::Webdav(c) => !c.username.trim().is_empty() && c.password.trim().is_empty(),
        SinkConfig::S3(c) => c.secret_access_key.trim().is_empty(),
        SinkConfig::Sftp(c) => c.password.trim().is_empty() && c.private_key.trim().is_empty(),
        SinkConfig::Ftp(c) => !c.username.trim().is_empty() && c.password.trim().is_empty(),
    }
}

fn join_url_path(head: &str, tail: &str) -> String {
    let t = tail.trim();
    if t.is_empty() {
        head.to_string()
    } else {
        format!(
            "{}/{}",
            head.trim_end_matches('/'),
            t.trim_start_matches('/')
        )
    }
}

pub fn sink_meta(sink: &UploadSinkRecord) -> String {
    match &sink.config {
        SinkConfig::Webdav(c) => join_url_path(&c.endpoint, &c.base_path),
        SinkConfig::S3(c) => join_url_path(&join_url_path(&c.endpoint, &c.bucket), &c.prefix),
        SinkConfig::Sftp(c) => join_url_path(
            &format!("sftp://{}@{}:{}", c.username, c.host, c.port),
            &c.base_path,
        ),
        SinkConfig::Ftp(c) => {
            let scheme = if c.secure { "ftps" } else { "ftp" };
            let user = if c.username.is_empty() {
                "anonymous"
            } else {
                &c.username
            };
            join_url_path(
                &format!("{scheme}://{user}@{}:{}", c.host, c.port),
                &c.base_path,
            )
        }
    }
}

pub fn sink_protocol_badge(config: &SinkConfig) -> (&'static str, IconName) {
    match config {
        SinkConfig::Webdav(_) => ("WEBDAV", IconName::Server),
        SinkConfig::S3(_) => ("S3", IconName::Database),
        SinkConfig::Sftp(_) => ("SFTP", IconName::Terminal),
        SinkConfig::Ftp(_) => ("FTP", IconName::HardDrive),
    }
}

pub fn rule_meta(rule: &UploadRule, t: &I18n) -> String {
    let m = &rule.r#match;
    let mut parts = Vec::new();
    if !m.task_kinds.is_empty() {
        parts.push(
            m.task_kinds
                .iter()
                .map(|k| k.to_ascii_uppercase())
                .collect::<Vec<_>>()
                .join("/"),
        );
    }
    if !m.categories.is_empty() {
        parts.push(
            m.categories
                .iter()
                .map(|c| {
                    let key = format!("cloudSinks.cat_{c}");
                    let label = t.t(&key);
                    if label == key {
                        c.clone()
                    } else {
                        label
                    }
                })
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    if !m.extensions.is_empty() {
        parts.push(
            m.extensions
                .iter()
                .map(|e| format!(".{e}"))
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    if let Some(min) = m.min_size.filter(|&v| v > 0) {
        parts.push(format!("≥ {}", bytes_to_size(min)));
    }
    if let Some(max) = m.max_size.filter(|&v| v > 0) {
        parts.push(format!("≤ {}", bytes_to_size(max)));
    }
    if parts.is_empty() {
        t.t("cloudSinks.ruleMatchAny")
    } else {
        parts.join(" · ")
    }
}

pub struct SectionHeaderSpec {
    pub icon: IconName,
    pub title: String,
    pub subtitle: Option<String>,
    pub highlighted: bool,
    pub action: Option<AnyElement>,
}

fn render_section_card(
    spec: SectionHeaderSpec,
    body: impl IntoElement,
    indent_body: bool,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let mut card = card_box(palette).p(inset::CARD).gap(gap::GROUP);
    if spec.highlighted {
        card = card
            .border_color(palette.primary)
            .bg(palette.primary_soft.opacity(0.35));
    }
    let has_sub = spec.subtitle.is_some();
    let header = h_flex()
        .flex_row_dir(cx)
        .w_full()
        .when(has_sub, |el| el.items_start())
        .when(!has_sub, |el| el.items_center())
        .gap(gap::GROUP)
        .pb(gap::PEER)
        .border_b_1()
        .border_color(palette.border)
        .child(
            div()
                .size(px(28.))
                .rounded(px(7.))
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .bg(palette.surface_2)
                .text_color(palette.text_2)
                .child(rtl_icon(spec.icon, LayoutDirection::global(cx).is_rtl()).size(px(15.))),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(gap::BOUND)
                .child(
                    div()
                        .text_size(sp(13.5))
                        .font_semibold()
                        .text_color(palette.text_1)
                        .child(spec.title),
                )
                .when_some(spec.subtitle, |el, sub| {
                    el.child(
                        div()
                            .text_size(sp(11.5))
                            .text_color(palette.text_3)
                            .child(paragraph(sub)),
                    )
                }),
        )
        .when_some(spec.action, |el, act| el.child(act));
    let body_wrap = div()
        .w_full()
        .when(indent_body, |el| el.ps(px(28.) + gap::GROUP, cx))
        .child(body);
    card.child(header).child(body_wrap)
}

pub fn section_card(
    spec: SectionHeaderSpec,
    body: impl IntoElement,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    render_section_card(spec, body, true, palette, cx)
}

pub fn section_card_full(
    spec: SectionHeaderSpec,
    body: impl IntoElement,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    render_section_card(spec, body, false, palette, cx)
}

pub fn fields_row(cx: &App) -> Div {
    h_flex()
        .flex_row_dir(cx)
        .w_full()
        .items_start()
        .gap(gap::GROUP)
}

pub fn pref_banner(
    icon: IconName,
    text: impl Into<SharedString>,
    fg: Hsla,
    bg: Hsla,
    cx: &App,
) -> Div {
    h_flex()
        .flex_row_dir(cx)
        .w_full()
        .items_start()
        .gap(gap::PEER)
        .px(inset::WELL)
        .py(inset::CONTROL)
        .rounded(px(6.))
        .bg(bg)
        .border_1()
        .border_color(fg.opacity(0.32))
        .text_size(sp(11.5))
        .text_color(fg)
        .child(Icon::new(icon).size(px(14.)).flex_shrink_0())
        .child(div().flex_1().min_w_0().child(paragraph(text)))
}

pub fn toggle_row(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    desc: Option<String>,
    checked: bool,
    palette: RisukoPalette,
    cx: &App,
    on_toggle: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> Div {
    let sw = Switch::new(id).checked(checked).on_click(on_toggle);
    control_row(title, desc, sw.into_any_element(), palette, cx)
}

pub fn checkbox_row(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    desc: Option<String>,
    checked: bool,
    palette: RisukoPalette,
    _cx: &App,
    on_toggle: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> Div {
    div().w_full().py(inset::CHIP).child(
        labelled_checkbox(id, title, desc, palette)
            .cursor_pointer()
            .checked(checked)
            .on_click(on_toggle),
    )
}

pub fn pending_checkbox_row(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    palette: RisukoPalette,
) -> Div {
    div()
        .w_full()
        .py(inset::CHIP)
        .child(labelled_checkbox(id, title, None, palette).disabled(true))
}

fn labelled_checkbox(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    desc: Option<String>,
    palette: RisukoPalette,
) -> Checkbox {
    let label_block = v_flex()
        .flex_1()
        .min_w_0()
        .gap(gap::BOUND)
        .child(
            div()
                .text_size(sp(13.))
                .font_medium()
                .text_color(palette.text_1)
                .child(title.into()),
        )
        .when_some(desc, |el, d| {
            el.child(
                div()
                    .text_size(sp(12.))
                    .text_color(palette.text_2)
                    .child(paragraph(d)),
            )
        });
    Checkbox::new(id)
        .w_full()
        .gap(gap::GROUP)
        .child(label_block)
}

pub fn control_row(
    title: impl Into<SharedString>,
    desc: Option<String>,
    control: AnyElement,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    h_flex()
        .flex_row_dir(cx)
        .w_full()
        .items_center()
        .justify_flex_start()
        .gap(gap::GROUP)
        .py(inset::CHIP)
        .child(div().flex_shrink_0().child(control))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(gap::BOUND)
                .child(
                    div()
                        .text_size(sp(13.))
                        .font_medium()
                        .text_color(palette.text_1)
                        .child(title.into()),
                )
                .when_some(desc, |el, d| {
                    el.child(
                        div()
                            .text_size(sp(12.))
                            .text_color(palette.text_2)
                            .child(paragraph(d)),
                    )
                }),
        )
}

pub fn field_column(
    label: String,
    hint: Option<String>,
    control: AnyElement,
    palette: RisukoPalette,
) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .gap(gap::BOUND)
        .child(
            div()
                .text_size(sp(11.5))
                .font_medium()
                .text_color(palette.text_2)
                .child(label),
        )
        .child(control)
        .when_some(hint, |el, h| {
            el.child(
                div()
                    .text_size(sp(11.))
                    .text_color(palette.text_3)
                    .child(paragraph(h)),
            )
        })
}

pub fn field_column_icon(
    icon: IconName,
    label: String,
    hint: Option<String>,
    control: AnyElement,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .gap(gap::BOUND)
        .child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::BOUND)
                .text_size(sp(11.5))
                .font_medium()
                .text_color(palette.text_2)
                .child(Icon::new(icon).size(px(12.)).flex_shrink_0())
                .child(label),
        )
        .child(control)
        .when_some(hint, |el, h| {
            el.child(
                div()
                    .text_size(sp(11.))
                    .text_color(palette.text_3)
                    .child(paragraph(h)),
            )
        })
}

pub struct ConfirmModalSpec {
    pub id: &'static str,
    pub title: String,
    pub message: String,
    pub detail: Option<String>,
    pub cancel_label: String,
    pub confirm_label: String,
    pub destructive: bool,
}

pub fn render_confirm_modal(
    spec: ConfirmModalSpec,
    palette: RisukoPalette,
    cx: &App,
    on_cancel: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_confirm: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let body = v_flex()
        .gap(gap::PEER)
        .child(
            div()
                .text_size(sp(13.))
                .text_color(palette.text_2)
                .child(paragraph(spec.message)),
        )
        .when_some(spec.detail, |el, detail| {
            el.child(
                div()
                    .px(inset::WELL)
                    .py(inset::CONTROL)
                    .rounded(px(6.))
                    .bg(palette.surface_2)
                    .border_1()
                    .border_color(palette.border)
                    .text_size(sp(12.))
                    .text_color(palette.text_1)
                    .child(paragraph(detail)),
            )
        });
    let confirm_btn = UiBtn::new(format!("{}-ok", spec.id), spec.confirm_label)
        .test_support()
        .on_click(on_confirm);
    let confirm_btn = if spec.destructive {
        confirm_btn.danger()
    } else {
        confirm_btn.primary()
    };
    let footer = h_flex()
        .flex_row_dir(cx)
        .gap(gap::PEER)
        .child(
            UiBtn::new(format!("{}-cancel", spec.id), spec.cancel_label)
                .test_support()
                .on_click(on_cancel)
                .render(palette, cx),
        )
        .child(confirm_btn.render(palette, cx));
    ModalFrame::new(spec.id, px(420.), spec.title, body)
        .warning_badge(palette)
        .footer(footer)
        .test_support()
        .render(palette, cx)
        .into_any_element()
}
