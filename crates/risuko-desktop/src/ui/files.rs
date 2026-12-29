use std::collections::{BTreeSet, HashSet};
use std::ops::Range;
use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, uniform_list, AnyElement, App, Context, EventEmitter, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, UniformListScrollHandle,
    Window,
};
use risuko_core::utils::format::bytes_to_size;

use super::kit::{fold_mark, icon, Btn, KeyPress as _, TextStyle as _, TIP_DELAY};
use super::shared::i18n;
use super::spacing::{gap, inset, radius};
use super::theme::{sp, tabular_nums, Palette};

const LINE_HEIGHT: f32 = 30.;
const TOP_HEIGHT: f32 = 32.;
const INDENT: f32 = 18.;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Video,
    Subtitles,
    Audio,
    Image,
    Document,
    Archive,
    Program,
    Other,
}

const KINDS: [(Kind, &[&str]); 7] = [
    (
        Kind::Video,
        &[
            "3gp", "avi", "flv", "m3u8", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg", "rmvb", "ts",
            "vob", "webm", "wmv",
        ],
    ),
    (
        Kind::Subtitles,
        &[
            "ass", "idx", "smi", "srt", "ssa", "sst", "sub", "sup", "vtt",
        ],
    ),
    (
        Kind::Audio,
        &[
            "aac", "alac", "ape", "flac", "m4a", "mp3", "ogg", "opus", "wav", "wma",
        ],
    ),
    (
        Kind::Image,
        &[
            "ai", "bmp", "eps", "fig", "gif", "heic", "icn", "ico", "jpeg", "jpg", "png", "psd",
            "raw", "sketch", "svg", "tif", "tiff", "webp", "xd",
        ],
    ),
    (
        Kind::Document,
        &[
            "azw3", "csv", "doc", "docx", "epub", "key", "md", "mobi", "numbers", "pages", "pdf",
            "ppt", "pptx", "rtf", "txt", "xls", "xlsx",
        ],
    ),
    (
        Kind::Archive,
        &["7z", "bz2", "gz", "rar", "tar", "tgz", "xz", "zip", "zst"],
    ),
    (
        Kind::Program,
        &[
            "apk", "appimage", "deb", "dmg", "exe", "flatpak", "img", "iso", "msi", "pkg", "rpm",
        ],
    ),
];

impl Kind {
    pub fn of(name: &str) -> Self {
        let ext = Path::new(name).extension().unwrap_or_default();
        let ext = ext.to_string_lossy().to_ascii_lowercase();
        let known = KINDS.iter().find(|(_, exts)| exts.contains(&ext.as_str()));
        known.map_or(Self::Other, |(kind, _)| *kind)
    }

    // Subtitles are picked together with their video
    fn picked_as(self) -> Self {
        match self {
            Self::Subtitles => Self::Video,
            Self::Video
            | Self::Audio
            | Self::Image
            | Self::Document
            | Self::Archive
            | Self::Program
            | Self::Other => self,
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            Self::Video => IconName::Film,
            Self::Subtitles => IconName::FileText,
            Self::Audio => IconName::Music,
            Self::Image => IconName::Image,
            Self::Document => IconName::FileText,
            Self::Archive => IconName::Archive,
            Self::Program => IconName::Package,
            Self::Other => IconName::File,
        }
    }
}

const FILTERS: [(Kind, &str, &str); 4] = [
    (Kind::Video, "filter-video-files", "task.filter-video"),
    (Kind::Audio, "filter-audio-files", "task.filter-audio"),
    (Kind::Image, "filter-image-files", "task.filter-image"),
    (Kind::Document, "filter-doc-files", "task.filter-document"),
];

#[derive(Clone)]
pub struct PickFile {
    pub index: usize,
    pub path: String,
    pub length: u64,
    pub note: Option<(String, Hsla)>,
}

struct Folder {
    name: SharedString,
    depth: usize,
    files: Range<usize>,
    is_closed: bool,
}

struct Leaf {
    name: SharedString,
    kind: Kind,
    depth: usize,
    file: PickFile,
}

#[derive(Clone, Copy)]
enum Line {
    Folder(usize),
    File(usize),
}

pub struct Picked;

// The files of a torrent as a tree with a mark on each file and folder
pub struct FilePicker {
    folders: Vec<Folder>,
    files: Vec<Leaf>,
    lines: Vec<Line>,
    chosen: BTreeSet<usize>,
    rows: UniformListScrollHandle,
}

impl EventEmitter<Picked> for FilePicker {}

// Stored with the task, so a torrent of many files must not list each one
fn ranges(chosen: &BTreeSet<usize>) -> String {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for &index in chosen {
        match runs.last_mut() {
            Some(run) if run.1 + 1 == index => run.1 = index,
            _ => runs.push((index, index)),
        }
    }
    let written = runs.into_iter().map(|(first, last)| {
        if first == last {
            first.to_string()
        } else {
            format!("{first}-{last}")
        }
    });
    written.collect::<Vec<_>>().join(",")
}

fn split_path(path: &str) -> (Vec<String>, String) {
    let parts = Path::new(path).components();
    let mut parts: Vec<String> = parts
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    let name = parts.pop().unwrap_or_default();
    (parts, name)
}

fn plant(files: Vec<PickFile>) -> (Vec<Folder>, Vec<Leaf>) {
    let split = |file: PickFile| (split_path(&file.path), file);
    let mut files: Vec<_> = files.into_iter().map(split).collect();
    files.sort_by(|((a, _), _), ((b, _), _)| a.cmp(b));
    // Sorted, so what the first and the last share, all share
    let shared = match (files.first(), files.last()) {
        (Some(((first, _), _)), Some(((last, _), _))) => {
            first.iter().zip(last).take_while(|(a, b)| a == b).count()
        }
        _ => 0,
    };
    let mut folders: Vec<Folder> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    let mut leaves = Vec::new();
    for ((path, name), file) in files {
        let (at, path) = (leaves.len(), &path[shared..]);
        let is_open = |(folder, name): &(&usize, &String)| folders[**folder].name == name.as_str();
        let same = open.iter().zip(path).take_while(is_open).count();
        for left in open.drain(same..) {
            folders[left].files.end = at;
        }
        for name in &path[same..] {
            folders.push(Folder {
                name: name.clone().into(),
                depth: open.len(),
                files: at..at,
                is_closed: false,
            });
            open.push(folders.len() - 1);
        }
        leaves.push(Leaf {
            kind: Kind::of(&name),
            // A line break in a name would break the row
            name: name.replace(['\r', '\n'], " ").into(),
            depth: open.len(),
            file,
        });
    }
    for left in open {
        folders[left].files.end = leaves.len();
    }
    (folders, leaves)
}

impl FilePicker {
    pub fn new(files: Vec<PickFile>, chosen: BTreeSet<usize>) -> Self {
        let (folders, files) = plant(files);
        let mut picker = Self {
            folders,
            files,
            lines: Vec::new(),
            chosen,
            rows: UniformListScrollHandle::new(),
        };
        picker.lay_out();
        picker
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn height(&self, most_lines: usize) -> Pixels {
        let lines = self.lines.len();
        // Half a line at the edge shows that the list goes on
        let shown = if lines > most_lines {
            most_lines as f32 + 0.5
        } else {
            lines as f32
        };
        px(TOP_HEIGHT + LINE_HEIGHT * shown)
    }

    pub fn chosen(&self) -> &BTreeSet<usize> {
        &self.chosen
    }

    pub fn set_chosen(&mut self, chosen: BTreeSet<usize>, cx: &mut Context<Self>) {
        self.chosen = chosen;
        cx.notify();
    }

    pub fn chosen_size(&self) -> u64 {
        let chosen = self
            .files
            .iter()
            .filter(|leaf| self.chosen.contains(&leaf.file.index));
        chosen.map(|leaf| leaf.file.length).sum()
    }

    // The option of the engine: nothing when every file is wanted
    pub fn select_option(&self) -> String {
        if self.chosen.len() == self.files.len() {
            return String::new();
        }
        ranges(&self.chosen)
    }

    pub fn set_notes(&mut self, files: Vec<PickFile>, cx: &mut Context<Self>) {
        let mut notes: std::collections::HashMap<usize, _> = files
            .into_iter()
            .map(|file| (file.index, file.note))
            .collect();
        for leaf in &mut self.files {
            leaf.file.note = notes.remove(&leaf.file.index).flatten();
        }
        cx.notify();
    }

    fn lay_out(&mut self) {
        let mut lines = Vec::with_capacity(self.files.len() + self.folders.len());
        let mut folders = self.folders.iter().enumerate().peekable();
        let mut hidden_to = 0;
        for at in 0..self.files.len() {
            while let Some((id, folder)) = folders.next_if(|(_, folder)| folder.files.start == at) {
                if at >= hidden_to {
                    lines.push(Line::Folder(id));
                    if folder.is_closed {
                        hidden_to = folder.files.end;
                    }
                }
            }
            if at >= hidden_to {
                lines.push(Line::File(at));
            }
        }
        self.lines = lines;
    }

    fn choose(&mut self, files: Range<usize>, wanted: bool, cx: &mut Context<Self>) {
        for leaf in &self.files[files] {
            if wanted {
                self.chosen.insert(leaf.file.index);
            } else {
                self.chosen.remove(&leaf.file.index);
            }
        }
        cx.emit(Picked);
        cx.notify();
    }

    fn mark(
        &self,
        id: SharedString,
        name: impl Into<SharedString>,
        files: Range<usize>,
        cx: &Context<Self>,
    ) -> Checkbox {
        let total = files.len();
        let leaves = self.files[files.clone()].iter();
        let chosen = leaves.filter(|leaf| self.chosen.contains(&leaf.file.index));
        let chosen = chosen.count();
        Checkbox::new(id)
            .accessibility_label(name)
            .checked(total > 0 && chosen == total)
            .indeterminate(chosen > 0 && chosen < total)
            .on_click(cx.listener(move |picker, _, _, cx| {
                // The line of a folder opens and closes it
                cx.stop_propagation();
                picker.choose(files.clone(), chosen < total, cx);
            }))
    }

    fn turn(&mut self, folder: usize, cx: &mut Context<Self>) {
        self.folders[folder].is_closed ^= true;
        self.lay_out();
        cx.notify();
    }

    fn folder_line(&self, id: usize, cx: &Context<Self>) -> AnyElement {
        let p = Palette::current(cx);
        let folder = &self.folders[id];
        let mark = self.mark(
            format!("folder-mark-{id}").into(),
            folder.name.clone(),
            folder.files.clone(),
            cx,
        );
        let fold = h_flex()
            .id(("folder-turn", id))
            .role(Role::Button)
            .aria_label(folder.name.clone())
            .aria_expanded(!folder.is_closed)
            .size(px(18.))
            .mx(px(-3.))
            .justify_center()
            .rounded(radius::MARK)
            .key_press(&p)
            .on_click(cx.listener(move |picker, _, _, cx| {
                cx.stop_propagation();
                picker.turn(id, cx);
            }))
            .child(icon(fold_mark(!folder.is_closed), 12., cx).text_color(p.text_3));
        line(folder.depth, cx)
            .id(("folder", id))
            .on_click(cx.listener(move |picker, _, _, cx| picker.turn(id, cx)))
            .child(mark)
            .child(fold)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(folder.name.clone()),
            )
            .into_any_element()
    }

    fn file_line(&self, at: usize, cx: &Context<Self>) -> AnyElement {
        let p = Palette::current(cx);
        let leaf = &self.files[at];
        let index = leaf.file.index;
        let is_chosen = self.chosen.contains(&index);
        let tip = SharedString::from(leaf.file.path.clone());
        let mark = self.mark(
            format!("file-cb-{index}").into(),
            leaf.name.clone(),
            at..at + 1,
            cx,
        );
        let note = leaf
            .file
            .note
            .clone()
            .map(|(note, color)| div().flex_shrink_0().text_color(color).child(note));
        line(leaf.depth, cx)
            .id(SharedString::from(format!("file-name-{index}")))
            .on_click(cx.listener(move |picker, _, _, cx| {
                picker.choose(at..at + 1, !is_chosen, cx);
            }))
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
            })
            .tooltip_show_delay(TIP_DELAY)
            .child(mark)
            .child(icon(leaf.kind.icon(), 13., cx).text_color(p.text_3))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(!is_chosen, |el| el.text_color(p.text_3))
                    .child(leaf.name.clone()),
            )
            .children(note)
            .child(
                div()
                    .flex_shrink_0()
                    .min_w(px(56.))
                    .text_end(cx)
                    .text_color(p.text_3)
                    .child(bytes_to_size(leaf.file.length)),
            )
            .test_support()
            .into_any_element()
    }

    fn top(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = i18n(cx);
        let p = Palette::current(cx);
        let size = self.chosen_size();
        let sum = [
            ("selectedFilesCount", self.chosen.len().to_string()),
            ("selectedFilesTotalSize", bytes_to_size(size)),
        ];
        let sum = sum.each_ref().map(|(name, value)| (*name, value.as_str()));
        let kinds: HashSet<Kind> = self
            .files
            .iter()
            .map(|leaf| leaf.kind.picked_as())
            .collect();
        let is_mixed = kinds.len() > 1;
        let kinds = FILTERS.iter().filter(|(kind, ..)| kinds.contains(kind));
        let kinds = kinds.filter(|_| is_mixed).map(|(kind, id, label)| {
            let kind = *kind;
            Btn::icon(*id, kind.icon(), t.t(label)).on_click(cx.listener(
                move |picker, _, _, cx| {
                    let files = picker.files.iter();
                    let wanted = files.filter(|leaf| leaf.kind.picked_as() == kind);
                    picker.chosen = wanted.map(|leaf| leaf.file.index).collect();
                    cx.emit(Picked);
                    cx.notify();
                },
            ))
        });
        let mut kinds: Vec<Btn> = kinds.collect();
        let last = kinds.pop().map(Btn::last);
        h_flex()
            .flex_row_dir(cx)
            .h(px(TOP_HEIGHT))
            .flex_shrink_0()
            .px(inset::WELL)
            .gap(gap::PEER)
            .child(self.mark(
                "files-mark-all".into(),
                t.t("task.select-all-task"),
                0..self.files.len(),
                cx,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .note(&p)
                    .child(t.t_args("task.selected-files-sum", &sum)),
            )
            .children(kinds)
            .children(last)
    }
}

fn line(depth: usize, cx: &App) -> gpui_kit::Div {
    let p = Palette::current(cx);
    h_flex()
        .flex_row_dir(cx)
        .w_full()
        .h(px(LINE_HEIGHT))
        .ps(inset::CONTROL + px(INDENT * depth as f32), cx)
        .pe(inset::CONTROL, cx)
        .rounded(radius::CONTROL)
        .gap(gap::PEER)
        .text_size(sp(12.))
        .text_color(p.text_1)
        .font_features(tabular_nums())
        .cursor_pointer()
        .hover(move |s| s.bg(p.fill))
}

impl Render for FilePicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let draw = cx.processor(|picker, range: Range<usize>, _, cx| {
            let lines = picker.lines[range].to_vec();
            let draw = |line: Line| match line {
                Line::Folder(id) => picker.folder_line(id, cx),
                Line::File(at) => picker.file_line(at, cx),
            };
            let lines = lines.into_iter().map(draw);
            let lines = lines.map(|line| div().px(inset::CHIP).child(line));
            lines.collect::<Vec<_>>()
        });
        v_flex().size_full().child(self.top(cx)).child(
            uniform_list("file-lines", self.lines.len(), draw)
                .track_scroll(&self.rows)
                .flex_1()
                .min_h_0(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(paths: &[&str]) -> Vec<String> {
        let files = paths.iter().enumerate().map(|(index, path)| PickFile {
            index: index + 1,
            path: path.to_string(),
            length: 1,
            note: None,
        });
        let picker = FilePicker::new(files.collect(), BTreeSet::new());
        let draw = |line: &Line| match line {
            Line::Folder(id) => {
                let folder = &picker.folders[*id];
                let (start, end) = (folder.files.start, folder.files.end);
                format!(
                    "{}{}/ {start}..{end}",
                    " ".repeat(folder.depth),
                    folder.name
                )
            }
            Line::File(at) => {
                let leaf = &picker.files[*at];
                format!(
                    "{}{} {}",
                    " ".repeat(leaf.depth),
                    leaf.name,
                    leaf.file.index
                )
            }
        };
        picker.lines.iter().map(draw).collect()
    }

    #[test]
    fn a_selection_is_written_as_ranges() {
        assert_eq!(ranges(&BTreeSet::from([1, 2, 3, 5, 7, 8])), "1-3,5,7-8");
    }

    #[test]
    fn files_are_grouped_by_folder_without_the_part_they_all_share() {
        assert_eq!(
            tree(&["/dl/Show/a.mkv", "/dl/Show/b.mkv"]),
            ["a.mkv 1", "b.mkv 2"]
        );
        assert_eq!(
            tree(&["S/2/x.mkv", "S/1/e/y.srt", "S/1/z.mkv", "S/info.txt"]),
            [
                "info.txt 4",
                "1/ 1..3",
                " z.mkv 3",
                " e/ 2..3",
                "  y.srt 2",
                "2/ 3..4",
                " x.mkv 1"
            ]
        );
    }
}
