use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, px, uniform_list, AnyElement, App, Context, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _,
};
use risuko_core::i18n::ltr_value;
use risuko_core::tasks::TaskDetail;
use risuko_core::utils::format::format_speed;
use risuko_engine::engine::task::PeerInfo;

use super::DetailPanel;
use crate::ui::kit::{empty, KeyPress as _, TextStyle as _};
use crate::ui::shared::{i18n, tr};
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::system;
use crate::ui::theme::{sp, tabular_nums, Palette};

const PEER_HEIGHT: f32 = 44.;

pub fn trackers(detail: &TaskDetail, cx: &App) -> impl IntoElement {
    let p = Palette::current(cx);
    let trackers = detail.torrent.iter().flat_map(|torrent| &torrent.trackers);
    let row = |(index, tracker): (usize, &String)| {
        let copied = tracker.clone();
        div()
            .id(SharedString::from(format!("detail-tracker-{index}")))
            .role(Role::Button)
            .aria_label(tracker.clone())
            .p(inset::CHIP)
            .mx(-inset::CHIP)
            .rounded(radius::INNER)
            .key_press(&p)
            .truncate()
            .text_size(sp(12.))
            .text_color(p.text_2)
            .cursor_pointer()
            .hover(move |s| s.text_color(p.primary))
            .on_click(move |_, window, cx| {
                system::copy(copied.clone(), "share.copied", window, cx);
            })
            .child(tracker.clone())
            .test_support()
    };
    v_flex().w_full().children(trackers.enumerate().map(row))
}

fn peer(index: usize, peer: &PeerInfo, cx: &App) -> impl IntoElement {
    let p = Palette::current(cx);
    let locale = i18n(cx);
    let ltr = |text: String| ltr_value(locale.locale(), &text);
    let place = if peer.ip.contains(':') {
        format!("[{}]:{}", peer.ip, peer.port)
    } else {
        format!("{}:{}", peer.ip, peer.port)
    };
    let speed =
        |arrow: &str, speed: u64| (speed > 0).then(|| format!("{arrow} {}", format_speed(speed)));
    let down = speed("↓", peer.download_speed);
    let speeds: Vec<String> = down
        .into_iter()
        .chain(speed("↑", peer.upload_speed))
        .collect();
    h_flex()
        .id(("peer", index))
        .flex_row_dir(cx)
        .w_full()
        .h(px(PEER_HEIGHT))
        .px(inset::WELL)
        .gap(gap::GROUP)
        .font_features(tabular_nums())
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_size(sp(12.))
                        .text_color(p.text_1)
                        .child(place),
                )
                .child(
                    div()
                        .truncate()
                        .note(&p)
                        .child(peer.peer_client_name.clone()),
                ),
        )
        .child(
            v_flex()
                .flex_shrink_0()
                .note(&p)
                .child(div().text_end(cx).child(ltr(format!("{}%", peer.percent))))
                .child(div().text_color(p.text_2).child(ltr(speeds.join("  ")))),
        )
}

impl DetailPanel {
    pub(super) fn peer_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(peers) = self
            .detail
            .as_ref()
            .and_then(|detail| detail.peers.as_ref())
        else {
            return div().into_any_element();
        };
        if peers.is_empty() {
            return empty(IconName::Users, tr("task.no-peers", cx), None, cx).into_any_element();
        }
        let draw = cx.processor(|panel, range: Range<usize>, _, cx| {
            let peers = panel
                .detail
                .as_ref()
                .and_then(|detail| detail.peers.as_ref());
            let shown = peers
                .and_then(|peers| peers.get(range.clone()))
                .unwrap_or_default();
            let rows = range.zip(shown).map(|(index, row)| peer(index, row, cx));
            rows.collect::<Vec<_>>()
        });
        uniform_list("detail-peers", peers.len(), draw)
            .track_scroll(&self.rows)
            .size_full()
            .into_any_element()
    }
}
