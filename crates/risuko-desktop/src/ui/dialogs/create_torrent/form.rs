use std::path::Path;

use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::component::select::SelectState;
use gpui_kit::component::IndexPath;
use gpui_kit::{AppContext as _, Context, Entity, Subscription, Window};
use risuko_core::torrent_create::CreateTorrentRequest;
use risuko_core::utils::format::bytes_to_size;

use super::CreateTorrent;
use crate::ui::folder::{FolderChosen, FolderField};
use crate::ui::kit::Choice;
use crate::ui::shared::tr;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Format {
    Hybrid,
    V2,
    V1,
}

type Formats = SelectState<Vec<Choice<Format>>>;
type Pieces = SelectState<Vec<Choice<Option<u32>>>>;

pub(super) struct Form {
    pub(super) output: Entity<FolderField>,
    pub(super) format: Entity<Formats>,
    pub(super) piece: Entity<Pieces>,
    pub(super) trackers: Entity<TextareaState>,
    pub(super) web_seeds: Entity<TextareaState>,
    pub(super) comment: Entity<InputState>,
    pub(super) source_tag: Entity<InputState>,
    pub(super) is_private: bool,
    pub(super) is_seeding: bool,
    pub(super) shows_more: bool,
    _watched: [Subscription; 3],
}

impl Form {
    pub(super) fn new(window: &mut Window, cx: &mut Context<CreateTorrent>) -> Self {
        let formats = [
            ("task.create-torrent-format-hybrid", Format::Hybrid),
            ("task.create-torrent-format-v2", Format::V2),
            ("task.create-torrent-format-v1", Format::V1),
        ];
        let formats: Vec<_> = formats
            .map(|(key, format)| Choice(tr(key, cx), format))
            .into();
        let mut pieces = vec![Choice(tr("task.create-torrent-piece-auto", cx), None)];
        pieces.extend((14..=25).map(|n| Choice(bytes_to_size(1 << n), Some(1 << n))));
        let format = cx.new(|cx| SelectState::new(formats, Some(IndexPath::default()), window, cx));
        let piece = cx.new(|cx| SelectState::new(pieces, Some(IndexPath::default()), window, cx));
        let output = cx.new(|cx| FolderField::new("ctor-output", "", window, cx));
        let trackers_hint = tr("task.create-torrent-trackers-hint", cx);
        let web_seeds_hint = tr("task.create-torrent-web-seeds-hint", cx);
        let source_hint = tr("task.create-torrent-source-tag-hint", cx);
        let watched = [
            cx.observe(&format, |_, _, cx| cx.notify()),
            cx.observe(&piece, |_, _, cx| cx.notify()),
            cx.subscribe(&output, |_, _, _: &FolderChosen, cx| cx.notify()),
        ];
        Self {
            output,
            format,
            piece,
            trackers: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(3)
                    .placeholder(trackers_hint)
            }),
            web_seeds: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(2)
                    .placeholder(web_seeds_hint)
            }),
            comment: cx.new(|cx| InputState::new(window, cx)),
            source_tag: cx.new(|cx| InputState::new(window, cx).placeholder(source_hint)),
            is_private: false,
            is_seeding: true,
            shows_more: false,
            _watched: watched,
        }
    }

    pub(super) fn output_path(&self, cx: &gpui_kit::App) -> String {
        self.output.read(cx).path(cx)
    }

    pub(super) fn set_output(
        &self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<CreateTorrent>,
    ) {
        self.output
            .update(cx, |output, cx| output.set(path, window, cx));
    }

    pub(super) fn is_filled(&self, cx: &gpui_kit::App) -> bool {
        let areas = [&self.trackers, &self.web_seeds];
        let lines = [&self.comment, &self.source_tag];
        areas.iter().any(|area| !area.read(cx).value().is_empty())
            || lines.iter().any(|line| !line.read(cx).value().is_empty())
    }

    pub(super) fn format(&self, cx: &gpui_kit::App) -> Format {
        let chosen = self.format.read(cx).selected_value().copied();
        chosen.unwrap_or(Format::Hybrid)
    }

    pub(super) fn piece_length(&self, cx: &gpui_kit::App) -> Option<u32> {
        self.piece.read(cx).selected_value().copied().flatten()
    }

    pub(super) fn request(&self, source: &Path, cx: &gpui_kit::App) -> CreateTorrentRequest {
        let optional = |line: &Entity<InputState>| {
            let value = line.read(cx).value().trim().to_string();
            (!value.is_empty()).then_some(value)
        };
        let mut output_dir = self.output_path(cx);
        if output_dir.is_empty() {
            let parent = source.parent().map(Path::to_string_lossy);
            output_dir = parent.unwrap_or_default().into_owned();
        }
        let web_seeds = self.web_seeds.read(cx).value();
        CreateTorrentRequest {
            path: source.to_string_lossy().into_owned(),
            output_dir,
            version: match self.format(cx) {
                Format::Hybrid => risuko_bt::core::MetaVersion::Hybrid,
                Format::V2 => risuko_bt::core::MetaVersion::V2,
                Format::V1 => risuko_bt::core::MetaVersion::V1,
            },
            piece_length: self.piece_length(cx),
            trackers: tiers(&self.trackers.read(cx).value()),
            web_seeds: tiers(&web_seeds).concat(),
            comment: optional(&self.comment),
            source: optional(&self.source_tag),
            private: self.is_private,
            seed: self.is_seeding,
        }
    }
}

// One address per line, an empty line starts the next tier
pub(super) fn tiers(text: &str) -> Vec<Vec<String>> {
    let lines: Vec<_> = text.lines().map(str::trim).collect();
    lines
        .split(|line| line.is_empty())
        .filter(|tier| !tier.is_empty())
        .map(|tier| tier.iter().map(ToString::to_string).collect())
        .collect()
}
