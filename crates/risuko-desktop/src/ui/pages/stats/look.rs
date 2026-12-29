use gpui_kit::component::h_flex;
use gpui_kit::{div, px, rgb, App, Div, Hsla, ParentElement as _, Styled as _};

use super::data::{Trace, Way};
use crate::ui::shared::tr;
use crate::ui::theme::Palette;

// Light and dark, HTTP takes the accent of the theme
const PROTOCOL_COLORS: [(&str, u32, u32); 8] = [
    ("torrent", 0xf47230, 0xe76624),
    ("ed2k", 0x00b894, 0x00a888),
    ("slsk", 0x3b82f6, 0x60a5fa),
    ("usenet", 0xf2a600, 0xd28e05),
    ("media", 0xee7fac, 0xe24d8b),
    ("ftp", 0x008a17, 0x0aac23),
    ("m3u8", 0x6a4ce2, 0x9887ef),
    ("adc", 0xec4647, 0xeb6263),
];

pub fn protocol_color(protocol: &str, p: &Palette) -> Hsla {
    if protocol == "http" {
        return p.chart_download;
    }
    let known = PROTOCOL_COLORS.iter().find(|(name, ..)| *name == protocol);
    match known {
        Some((_, _, dark)) if p.is_dark => rgb(*dark).into(),
        Some((_, light, _)) => rgb(*light).into(),
        None => p.text_3,
    }
}

pub fn protocol_name(protocol: &str, cx: &App) -> String {
    let name = match protocol {
        "http" => "HTTP",
        "torrent" => "BitTorrent",
        "usenet" => "Usenet",
        "ftp" => "FTP",
        "ed2k" => "ED2K",
        "slsk" => "Soulseek",
        "m3u8" => "M3U8",
        "adc" => "ADC",
        "g2" => "G2",
        "gnutella" => "Gnutella",
        "media" => return tr("stats.protocol-media", cx),
        "unknown" => return tr("stats.protocol-unknown", cx),
        other => return other.to_ascii_uppercase(),
    };
    name.to_string()
}

pub fn way_name(way: Way, cx: &App) -> String {
    match way {
        Way::Down => tr("stats.down", cx),
        Way::Up => tr("stats.up", cx),
    }
}

pub fn trace_color(line: &Trace, p: &Palette) -> Hsla {
    let Some(protocol) = &line.protocol else {
        return match line.way {
            Way::Down => p.chart_download,
            Way::Up => p.chart_upload,
        };
    };
    match line.way {
        Way::Down => protocol_color(protocol, p),
        Way::Up => protocol_color(protocol, p).opacity(0.7),
    }
}

pub fn trace_name(line: &Trace, cx: &App) -> String {
    let way = way_name(line.way, cx);
    match &line.protocol {
        None => way,
        Some(protocol) => format!("{} {way}", protocol_name(protocol, cx)),
    }
}

// Upload lines are dashed, so their key is too
pub fn line_key(color: Hsla, way: Way) -> Div {
    let key = h_flex()
        .w(px(12.))
        .h(px(2.))
        .flex_shrink_0()
        .justify_between();
    match way {
        Way::Down => key.rounded_full().bg(color),
        Way::Up => key
            .child(div().w(px(5.)).h_full().bg(color))
            .child(div().w(px(5.)).h_full().bg(color)),
    }
}
