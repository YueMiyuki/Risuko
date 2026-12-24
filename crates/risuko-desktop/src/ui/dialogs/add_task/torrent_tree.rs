use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::{LogicalStyledExt as _, ScrollBounce};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    h_flex, v_flex, Disableable as _, Icon, InteractiveElementExt as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, uniform_list, Context, Div, InteractiveElement as _, ParentElement as _, Pixels,
    SharedString, StatefulInteractiveElement as _, Styled as _, UniformListScrollHandle,
};
use risuko_core::i18n::I18n;
use risuko_core::torrent_ops::{ResolvedTorrentItem, ResolvedTorrentPayload};
use risuko_core::utils::format::bytes_to_size;

use crate::ui::motion::directional_icon;
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, tabular_nums, RisukoPalette};
use crate::ui::widgets::{BtnSize, IconBtn, UiBtn, FILE_TYPE_WIDTH};
use crate::ui::VIRTUAL_ROWS_ABOVE;

use super::AddTaskView;

pub const PREVIEW_PAGE_SIZE: usize = 300;
const FILE_LIST_HEIGHT: Pixels = px(160.);
pub(super) const SHORT_LIST_ROWS: usize = 16;

const VIDEO_AND_SUB_EXTS: &[&str] = &[
    ".mp4", ".mkv", ".avi", ".mov", ".wmv", ".flv", ".webm", ".m4v", ".m3u8", ".ts", ".vob",
    ".rmvb", ".3gp", ".mpg", ".mpeg", ".srt", ".ass", ".ssa", ".sub", ".smi", ".sst", ".vtt",
    ".idx", ".sup",
];
const AUDIO_EXTS: &[&str] = &[
    ".mp3", ".flac", ".wav", ".aac", ".ogg", ".wma", ".m4a", ".opus", ".ape", ".alac",
];
const IMAGE_EXTS: &[&str] = &[
    ".ai", ".bmp", ".eps", ".fig", ".gif", ".heic", ".icn", ".ico", ".jpeg", ".jpg", ".png",
    ".psd", ".raw", ".sketch", ".svg", ".tif", ".tiff", ".webp", ".xd",
];
const DOC_EXTS: &[&str] = &[
    ".azw3", ".csv", ".doc", ".docx", ".epub", ".key", ".md", ".mobi", ".numbers", ".pages",
    ".pdf", ".ppt", ".pptx", ".rtf", ".txt", ".xls", ".xlsx",
];

#[derive(Clone)]
pub struct FlatFileRow {
    pub index: usize,
    pub path: String,
    pub name: String,
    pub extension: String,
    pub length: u64,
}

impl FlatFileRow {
    pub fn from_parts(index: usize, path: String, name: String, length: u64) -> Self {
        let display_name = if name.is_empty() { path.clone() } else { name };
        let extension = extract_ext(&display_name);
        Self {
            index,
            path,
            name: display_name,
            extension,
            length,
        }
    }
}

fn extract_ext(name: &str) -> String {
    match name.rfind('.') {
        Some(pos) if pos > 0 => name[pos..].to_ascii_lowercase(),
        _ => String::new(),
    }
}

#[derive(Clone, Default)]
pub struct FolderPageState {
    pub next_offset: usize,
    pub total: usize,
}

impl FolderPageState {
    fn has_more(&self) -> bool {
        self.next_offset < self.total
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PreviewMode {
    Flat,
    Disabled,
    Paged,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TriState {
    Unchecked,
    Indeterminate,
    Checked,
}

pub struct FilePreview {
    pub mode: PreviewMode,
    pub preview_reason: String,
    pub files: Vec<FlatFileRow>,
    pub selected: BTreeSet<usize>,
    pub total_count: usize,
    pub loading: bool,
    pub root_items: Vec<ResolvedTorrentItem>,
    pub children_by_folder: HashMap<String, Vec<ResolvedTorrentItem>>,
    pub page_state_by_folder: HashMap<String, FolderPageState>,
    pub expanded_folders: BTreeSet<String>,
    pub loading_folders: BTreeSet<String>,
    pub excluded_ranges: Vec<(usize, usize)>,
    pub scroll: UniformListScrollHandle,
    pub full_rows: usize,
}

impl Default for FilePreview {
    fn default() -> Self {
        Self {
            mode: PreviewMode::Flat,
            preview_reason: String::new(),
            files: Vec::new(),
            selected: BTreeSet::new(),
            total_count: 0,
            loading: false,
            root_items: Vec::new(),
            children_by_folder: HashMap::new(),
            page_state_by_folder: HashMap::new(),
            expanded_folders: BTreeSet::new(),
            loading_folders: BTreeSet::new(),
            excluded_ranges: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            full_rows: VIRTUAL_ROWS_ABOVE,
        }
    }
}

impl FilePreview {
    pub fn apply_initial_torrent(&mut self, payload: ResolvedTorrentPayload) -> Option<String> {
        self.loading = false;
        self.total_count = payload.file_count;
        self.preview_reason = payload.preview_reason.clone();
        self.reset_paged();
        self.files.clear();
        self.selected.clear();
        if payload.preview_disabled {
            self.mode = PreviewMode::Disabled;
            return None;
        }
        self.mode = PreviewMode::Flat;
        for (i, f) in payload.files.into_iter().enumerate() {
            let idx = i + 1;
            let row = FlatFileRow::from_parts(idx, f.path, f.name, f.length.max(0) as u64);
            self.files.push(row);
            self.selected.insert(idx);
        }
        self.total_count = self.total_count.max(self.files.len());
        (self.files.len() == 1).then(|| self.files[0].name.clone())
    }

    pub fn apply_paged_response(
        &mut self,
        parent_path: &str,
        append: bool,
        payload: ResolvedTorrentPayload,
    ) {
        self.loading = false;
        self.loading_folders.remove(parent_path);
        if parent_path.is_empty() && !append {
            self.preview_reason = payload.preview_reason.clone();
            if payload.preview_disabled {
                self.mode = PreviewMode::Disabled;
                return;
            }
            self.mode = PreviewMode::Paged;
            self.reset_paged();
            self.files.clear();
            self.selected.clear();
        }
        self.total_count = payload.file_count.max(self.total_count);
        let page = FolderPageState {
            next_offset: payload.next_offset,
            total: payload.items_total,
        };
        self.page_state_by_folder
            .insert(parent_path.to_string(), page);
        if parent_path.is_empty() {
            if append {
                merge_items(&mut self.root_items, payload.items);
            } else {
                self.root_items = payload.items;
            }
        } else {
            let entry = self
                .children_by_folder
                .entry(parent_path.to_string())
                .or_default();
            if append {
                merge_items(entry, payload.items);
            } else {
                *entry = payload.items;
            }
        }
    }

    fn reset_paged(&mut self) {
        self.root_items.clear();
        self.children_by_folder.clear();
        self.page_state_by_folder.clear();
        self.expanded_folders.clear();
        self.loading_folders.clear();
        self.excluded_ranges.clear();
    }

    pub fn is_empty_selection(&self) -> bool {
        match self.mode {
            PreviewMode::Disabled => false,
            PreviewMode::Flat => !self.files.is_empty() && self.selected.is_empty(),
            PreviewMode::Paged => self.total_count > 0 && self.paged_selected_count() == 0,
        }
    }

    pub fn select_spec(&self) -> Option<String> {
        match self.mode {
            PreviewMode::Disabled => None,
            PreviewMode::Flat => {
                if self.files.is_empty() || self.selected.len() == self.files.len() {
                    return None;
                }
                let mut indices: Vec<usize> = self.selected.iter().copied().collect();
                indices.sort_unstable();
                Some(format_ranges(&ranges_from_indices(&indices)))
            }
            PreviewMode::Paged => {
                if self.total_count == 0 || self.excluded_ranges.is_empty() {
                    return None;
                }
                let selected = complement_ranges(&self.excluded_ranges, self.total_count);
                (!selected.is_empty()).then(|| format_ranges(&selected))
            }
        }
    }

    pub fn toggle_flat(&mut self, idx: usize, checked: bool) {
        if checked {
            self.selected.insert(idx);
        } else {
            self.selected.remove(&idx);
        }
    }

    pub fn toggle_flat_all(&mut self, checked: bool) {
        if checked {
            self.selected = self.files.iter().map(|f| f.index).collect();
        } else {
            self.selected.clear();
        }
    }

    pub fn replace_flat_by_exts(&mut self, exts: &[&str]) {
        self.selected = self
            .files
            .iter()
            .filter(|f| exts.contains(&f.extension.as_str()))
            .map(|f| f.index)
            .collect();
    }

    pub fn paged_selected_count(&self) -> usize {
        self.total_count
            .saturating_sub(count_ranges_len(&self.excluded_ranges))
    }

    pub fn is_index_excluded(&self, idx: usize) -> bool {
        self.excluded_ranges
            .binary_search_by(|&(s, e)| {
                if idx < s {
                    std::cmp::Ordering::Greater
                } else if idx > e {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .is_ok()
    }

    pub fn apply_paged_selection(&mut self, ranges: &[(usize, usize)], select: bool) {
        let norm = normalize_ranges(ranges, self.total_count);
        if norm.is_empty() {
            return;
        }
        if select {
            self.excluded_ranges = subtract_ranges(&self.excluded_ranges, &norm);
        } else {
            let mut combined = self.excluded_ranges.clone();
            combined.extend_from_slice(&norm);
            self.excluded_ranges = normalize_ranges(&combined, self.total_count);
        }
    }

    pub fn folder_tri_state(&self, select_ranges: &str) -> TriState {
        let ranges = parse_select_ranges(select_ranges, self.total_count);
        let total = count_ranges_len(&ranges);
        if total == 0 {
            return TriState::Unchecked;
        }
        let excluded = count_overlap(&ranges, &self.excluded_ranges);
        if excluded == 0 {
            TriState::Checked
        } else if excluded >= total {
            TriState::Unchecked
        } else {
            TriState::Indeterminate
        }
    }

    pub fn collapse_folder(&mut self, folder: &str) {
        let prefix = format!("{folder}/");
        self.expanded_folders
            .retain(|p| p != folder && !p.starts_with(&prefix));
        self.loading_folders
            .retain(|p| p != folder && !p.starts_with(&prefix));
        self.children_by_folder
            .retain(|p, _| p != folder && !p.starts_with(&prefix));
        self.page_state_by_folder
            .retain(|p, _| p.is_empty() || (p != folder && !p.starts_with(&prefix)));
    }

    pub fn flatten_paged_rows(&self) -> Vec<PagedTreeRow> {
        let mut out = Vec::new();
        self.flatten_into("", 0, &mut out);
        out
    }

    fn flatten_into(&self, parent: &str, depth: usize, out: &mut Vec<PagedTreeRow>) {
        let items: &[ResolvedTorrentItem] = if parent.is_empty() {
            &self.root_items
        } else {
            self.children_by_folder
                .get(parent)
                .map(Vec::as_slice)
                .unwrap_or(&[])
        };
        for item in items {
            let is_folder = item.item_type == "folder";
            let expanded = is_folder && self.expanded_folders.contains(&item.path);
            let loading = is_folder && self.loading_folders.contains(&item.path);
            out.push(PagedTreeRow {
                kind: if is_folder {
                    PagedRowKind::Folder {
                        select_ranges: item.select_ranges.clone().unwrap_or_default(),
                        expanded,
                    }
                } else {
                    PagedRowKind::File {
                        index: item.index.unwrap_or(0),
                        length: item.length.max(0) as u64,
                    }
                },
                name: item.name.clone(),
                path: item.path.clone(),
                depth,
                loading,
            });
            if is_folder && expanded && self.page_state_by_folder.contains_key(&item.path) {
                self.flatten_into(&item.path, depth + 1, out);
            }
        }
        if self
            .page_state_by_folder
            .get(parent)
            .is_some_and(FolderPageState::has_more)
        {
            out.push(PagedTreeRow {
                kind: PagedRowKind::LoadMore,
                name: String::new(),
                path: parent.to_string(),
                depth,
                loading: self.loading_folders.contains(parent),
            });
        }
    }
}

pub enum PagedRowKind {
    File {
        index: usize,
        length: u64,
    },
    Folder {
        select_ranges: String,
        expanded: bool,
    },
    LoadMore,
}

pub struct PagedTreeRow {
    pub kind: PagedRowKind,
    pub name: String,
    pub path: String,
    pub depth: usize,
    pub loading: bool,
}

fn merge_items(existing: &mut Vec<ResolvedTorrentItem>, incoming: Vec<ResolvedTorrentItem>) {
    let mut known: BTreeSet<(String, String)> = existing
        .iter()
        .map(|it| (it.item_type.clone(), it.path.clone()))
        .collect();
    for item in incoming {
        if known.insert((item.item_type.clone(), item.path.clone())) {
            existing.push(item);
        }
    }
}

pub fn normalize_ranges(ranges: &[(usize, usize)], max_total: usize) -> Vec<(usize, usize)> {
    let mut clean: Vec<(usize, usize)> = ranges
        .iter()
        .filter_map(|&(a, b)| {
            if a == 0 || b == 0 {
                return None;
            }
            let s = a.min(b);
            let e = a.max(b);
            if max_total > 0 && s > max_total {
                return None;
            }
            Some((s, if max_total > 0 { e.min(max_total) } else { e }))
        })
        .collect();
    clean.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in clean {
        if let Some(last) = merged.last_mut() {
            if s <= last.1.saturating_add(1) {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }
    merged
}

pub fn subtract_ranges(source: &[(usize, usize)], cut: &[(usize, usize)]) -> Vec<(usize, usize)> {
    if source.is_empty() || cut.is_empty() {
        return source.to_vec();
    }
    let mut out = Vec::new();
    let mut j = 0usize;
    for &(mut cur_s, cur_e) in source {
        while j < cut.len() && cut[j].1 < cur_s {
            j += 1;
        }
        let mut k = j;
        while k < cut.len() && cut[k].0 <= cur_e {
            let (cs, ce) = cut[k];
            if cs > cur_s {
                out.push((cur_s, cur_e.min(cs - 1)));
            }
            if ce >= cur_e {
                cur_s = cur_e.saturating_add(1);
                break;
            }
            cur_s = cur_s.max(ce.saturating_add(1));
            k += 1;
        }
        if cur_s <= cur_e {
            out.push((cur_s, cur_e));
        }
    }
    out
}

pub fn parse_select_ranges(text: &str, max_total: usize) -> Vec<(usize, usize)> {
    let mut raw = Vec::new();
    for part in text.split(',') {
        let tok = part.trim();
        if tok.is_empty() {
            continue;
        }
        let (a, b) = match tok.split_once('-') {
            Some((s, e)) => (
                s.trim().parse::<usize>().ok(),
                e.trim().parse::<usize>().ok(),
            ),
            None => {
                let v = tok.parse::<usize>().ok();
                (v, v)
            }
        };
        if let (Some(s), Some(e)) = (a, b) {
            if s > 0 && e > 0 {
                raw.push((s.min(e), s.max(e)));
            }
        }
    }
    normalize_ranges(&raw, max_total)
}

fn ranges_from_indices(indices: &[usize]) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for &idx in indices {
        if idx == 0 {
            continue;
        }
        if let Some(last) = out.last_mut() {
            if idx <= last.1.saturating_add(1) {
                last.1 = last.1.max(idx);
                continue;
            }
        }
        out.push((idx, idx));
    }
    out
}

fn complement_ranges(excluded: &[(usize, usize)], total: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 1usize;
    for &(es, ee) in excluded {
        if es > start {
            out.push((start, es - 1));
        }
        start = start.max(ee.saturating_add(1));
    }
    if start <= total {
        out.push((start, total));
    }
    out
}

fn format_ranges(ranges: &[(usize, usize)]) -> String {
    ranges
        .iter()
        .map(|&(s, e)| {
            if s == e {
                s.to_string()
            } else {
                format!("{s}-{e}")
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn count_ranges_len(ranges: &[(usize, usize)]) -> usize {
    ranges.iter().map(|&(s, e)| e.saturating_sub(s) + 1).sum()
}

fn count_overlap(a: &[(usize, usize)], b: &[(usize, usize)]) -> usize {
    let mut total = 0usize;
    let mut j = 0usize;
    for &(as_, ae) in a {
        while j < b.len() && b[j].1 < as_ {
            j += 1;
        }
        let mut k = j;
        while k < b.len() && b[k].0 <= ae {
            let os = as_.max(b[k].0);
            let oe = ae.min(b[k].1);
            if os <= oe {
                total += oe - os + 1;
            }
            k += 1;
        }
    }
    total
}

fn render_flat_file_row(
    item_id: u64,
    prefix: &'static str,
    f: &FlatFileRow,
    checked: bool,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> Div {
    let idx = f.index;
    let tip = SharedString::from(if f.path.is_empty() {
        f.name.clone()
    } else {
        f.path.clone()
    });
    h_flex()
        .flex_row_dir(cx)
        .w_full()
        .px(inset::CONTROL)
        .py(inset::CHIP)
        .rounded(px(4.))
        .items_center()
        .gap(gap::PEER)
        .text_size(sp(11.))
        .font_features(tabular_nums())
        .when(checked, |el| el.bg(palette.primary_soft.opacity(0.45)))
        .child(
            Checkbox::new(SharedString::from(format!("{prefix}-{item_id}-{idx}")))
                .checked(checked)
                .on_click(cx.listener(move |this, val: &bool, _, cx| {
                    this.with_preview_mut(item_id, |p| p.toggle_flat(idx, *val));
                    cx.notify();
                })),
        )
        .child(
            div()
                .id(SharedString::from(format!("{prefix}-n-{item_id}-{idx}")))
                .flex_1()
                .min_w_0()
                .truncate()
                .cursor_pointer()
                .text_color(palette.text_1)
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .tooltip_show_delay(Duration::from_millis(300))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.with_preview_mut(item_id, |p| p.toggle_flat(idx, !checked));
                    cx.notify();
                }))
                .child(f.name.replace(['\r', '\n'], " ")),
        )
        .child(
            div()
                .w(FILE_TYPE_WIDTH)
                .flex_shrink_0()
                .truncate()
                .text_color(palette.text_3)
                .child(f.extension.replace(['\r', '\n'], " ")),
        )
        .child(
            div()
                .min_w(px(60.))
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_end(cx)
                .text_color(palette.text_3)
                .child(bytes_to_size(f.length)),
        )
}

fn render_flat_filter_bar(
    item_id: u64,
    prefix: &'static str,
    selected_count: usize,
    sel_bytes: u64,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> Div {
    let mut filters = h_flex().flex_row_dir(cx).gap(gap::BOUND);
    for (fid, icon, tip_key, exts) in [
        (
            "vid",
            IconName::Video,
            "task.filter-video",
            VIDEO_AND_SUB_EXTS,
        ),
        ("aud", IconName::Headphones, "task.filter-audio", AUDIO_EXTS),
        ("img", IconName::Image, "task.filter-image", IMAGE_EXTS),
        ("doc", IconName::FileText, "task.filter-document", DOC_EXTS),
    ] {
        filters = filters.child(
            IconBtn::new(
                SharedString::from(format!("{prefix}-{fid}-{item_id}")),
                icon,
            )
            .size_px(22., 12.)
            .tooltip(t.t(tip_key))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.with_preview_mut(item_id, |p| p.replace_flat_by_exts(exts));
                cx.notify();
            }))
            .render(palette),
        );
    }
    h_flex()
        .flex_row_dir(cx)
        .px(inset::CONTROL)
        .py(inset::CHIP)
        .border_t_1()
        .border_color(palette.border)
        .items_center()
        .justify_between()
        .gap(gap::PEER)
        .child(filters)
        .child(
            div()
                .text_size(sp(10.5))
                .font_features(tabular_nums())
                .text_color(palette.text_2)
                .child(t.t_args(
                    "task.selected-files-sum",
                    &[
                        ("selectedFilesCount", &selected_count.to_string()),
                        ("selectedFilesTotalSize", &bytes_to_size(sel_bytes)),
                    ],
                )),
        )
}

fn render_virtual_file_rows(
    item_id: u64,
    prefix: &'static str,
    preview: &FilePreview,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> Div {
    let mut list = uniform_list(
        SharedString::from(format!("{prefix}-list-{item_id}")),
        preview.files.len(),
        cx.processor(move |this: &mut AddTaskView, range: Range<usize>, _, cx| {
            let mut rows = Vec::with_capacity(range.len());
            this.with_preview_mut(item_id, |p| {
                rows.extend(p.files.get(range).unwrap_or_default().iter().map(|f| {
                    let checked = p.selected.contains(&f.index);
                    render_flat_file_row(item_id, prefix, f, checked, palette, cx)
                }));
            });
            rows
        }),
    )
    .track_scroll(&preview.scroll)
    .h(FILE_LIST_HEIGHT);
    list.style().restrict_scroll_to_axis = Some(true);
    div()
        .relative()
        .child(ScrollBounce::new(
            SharedString::from(format!("{prefix}-bounce-{item_id}")),
            &preview.scroll,
            list,
        ))
        .vertical_scrollbar(&preview.scroll)
}

fn render_all_file_rows(
    item_id: u64,
    prefix: &'static str,
    preview: &FilePreview,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> Div {
    let mut list = v_flex()
        .id(SharedString::from(format!("{prefix}-list-{item_id}")))
        .flex_none();
    for f in &preview.files {
        let checked = preview.selected.contains(&f.index);
        list = list.child(render_flat_file_row(
            item_id, prefix, f, checked, palette, cx,
        ));
    }
    let scroll = preview.scroll.0.borrow().base_handle.clone();
    let area = v_flex()
        .id(SharedString::from(format!("{prefix}-scroll-{item_id}")))
        .max_h(FILE_LIST_HEIGHT)
        .track_scroll(&scroll)
        .overflow_y_scroll()
        .lock_scroll_axis()
        .child(list);
    div()
        .relative()
        .child(ScrollBounce::new(
            SharedString::from(format!("{prefix}-bounce-{item_id}")),
            &scroll,
            area,
        ))
        .vertical_scrollbar(&scroll)
}

pub fn render_flat_file_selector(
    item_id: u64,
    prefix: &'static str,
    preview: &FilePreview,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> Div {
    if preview.files.is_empty() {
        return v_flex();
    }
    let all_checked = preview.selected.len() == preview.files.len();
    let sel_bytes: u64 = preview
        .files
        .iter()
        .filter(|f| preview.selected.contains(&f.index))
        .map(|f| f.length)
        .sum();
    let header = h_flex()
        .flex_row_dir(cx)
        .px(inset::CONTROL)
        .py(inset::CHIP)
        .border_b_1()
        .border_color(palette.border)
        .items_center()
        .gap(gap::PEER)
        .text_size(sp(10.5))
        .font_medium()
        .text_color(palette.text_3)
        .child(
            Checkbox::new(SharedString::from(format!("{prefix}-all-{item_id}")))
                .checked(all_checked)
                .on_click(cx.listener(move |this, val: &bool, _, cx| {
                    this.with_preview_mut(item_id, |p| p.toggle_flat_all(*val));
                    cx.notify();
                })),
        )
        .child(div().flex_1().min_w_0().child(t.t("task.file-name")))
        .child(
            div()
                .w(FILE_TYPE_WIDTH)
                .flex_shrink_0()
                .truncate()
                .child(t.t("task.file-extension")),
        )
        .child(
            div()
                .w(px(60.))
                .flex_shrink_0()
                .truncate()
                .text_end(cx)
                .child(t.t("task.file-size")),
        );

    let list = if preview.files.len() > preview.full_rows {
        render_virtual_file_rows(item_id, prefix, preview, palette, cx)
    } else {
        render_all_file_rows(item_id, prefix, preview, palette, cx)
    };

    v_flex()
        .gap(gap::BOUND)
        .rounded(px(6.))
        .border_1()
        .border_color(palette.border)
        .bg(palette.bg)
        .child(header)
        .child(list)
        .child(render_flat_filter_bar(
            item_id,
            prefix,
            preview.selected.len(),
            sel_bytes,
            t,
            palette,
            cx,
        ))
}

pub fn render_torrent_preview(
    item_id: u64,
    path: &str,
    preview: &FilePreview,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> Div {
    match preview.mode {
        PreviewMode::Flat => {
            render_flat_file_selector(item_id, "add-tfile", preview, t, palette, cx)
        }
        PreviewMode::Disabled => {
            let notice = if preview.preview_reason.eq_ignore_ascii_case("count")
                && preview.total_count > 0
            {
                t.t_args(
                    "task.torrent-preview-disabled-count",
                    &[("count", &preview.total_count.to_string())],
                )
            } else {
                t.t("task.torrent-preview-disabled-size")
            };
            let p_owned = path.to_string();
            v_flex()
                .gap(gap::PEER)
                .p(inset::CONTROL)
                .rounded(px(6.))
                .border_1()
                .border_color(palette.border)
                .bg(palette.bg)
                .child(
                    div()
                        .text_size(sp(11.))
                        .text_color(palette.text_2)
                        .child(paragraph(notice)),
                )
                .child(
                    h_flex().flex_row_dir(cx).child(
                        UiBtn::new(
                            SharedString::from(format!("add-preview-torrent-{item_id}")),
                            t.t(if preview.loading {
                                "task.torrent-preview-loading"
                            } else {
                                "task.torrent-preview-anyway"
                            }),
                        )
                        .size(BtnSize::Xs)
                        .loading(preview.loading)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.load_torrent_page(
                                item_id,
                                p_owned.clone(),
                                String::new(),
                                false,
                                cx,
                            );
                        }))
                        .render(palette, cx),
                    ),
                )
        }
        PreviewMode::Paged => render_paged_explorer(item_id, path, preview, t, palette, cx),
    }
}

fn render_paged_explorer(
    item_id: u64,
    torrent_path: &str,
    preview: &FilePreview,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<AddTaskView>,
) -> Div {
    let rows = preview.flatten_paged_rows();
    let loaded_indices: Vec<usize> = rows
        .iter()
        .filter_map(|r| match r.kind {
            PagedRowKind::File { index, .. } if index > 0 => Some(index),
            PagedRowKind::File { .. } | PagedRowKind::Folder { .. } | PagedRowKind::LoadMore => {
                None
            }
        })
        .collect();
    let checked_count = loaded_indices
        .iter()
        .filter(|&&idx| !preview.is_index_excluded(idx))
        .count();
    let all_loaded_checked = !loaded_indices.is_empty() && checked_count == loaded_indices.len();
    let some_loaded_checked = checked_count > 0 && !all_loaded_checked;

    let header = h_flex()
        .flex_row_dir(cx)
        .px(inset::CONTROL)
        .py(inset::CHIP)
        .border_b_1()
        .border_color(palette.border)
        .items_center()
        .gap(gap::PEER)
        .text_size(sp(10.5))
        .font_medium()
        .text_color(palette.text_3)
        .child(
            Checkbox::new(SharedString::from(format!("paged-all-{item_id}")))
                .checked(all_loaded_checked)
                .indeterminate(some_loaded_checked)
                .disabled(loaded_indices.is_empty())
                .on_click(cx.listener(move |this, val: &bool, _, cx| {
                    let ranges = ranges_from_indices(&loaded_indices);
                    this.with_preview_mut(item_id, |p| p.apply_paged_selection(&ranges, *val));
                    cx.notify();
                })),
        )
        .child(div().flex_1().min_w_0().child(t.t("task.file-name")))
        .child(div().w(px(64.)).text_end(cx).child(t.t("task.file-size")));

    let row_ctx = PagedRowCtx {
        item_id,
        torrent_path,
        preview,
        t,
        palette,
    };
    let mut body = v_flex()
        .id(SharedString::from(format!("paged-tree-{item_id}")))
        .max_h(px(200.));
    for (row_idx, row) in rows.into_iter().enumerate() {
        body = body.child(render_paged_row(row_idx, row, &row_ctx, cx));
    }

    v_flex()
        .gap(gap::BOUND)
        .child(
            div()
                .text_size(sp(10.5))
                .text_color(palette.text_3)
                .child(paragraph(t.t_args(
                    "task.torrent-preview-root-tip",
                    &[
                        ("rootCount", &preview.root_items.len().to_string()),
                        ("fileCount", &preview.total_count.to_string()),
                    ],
                ))),
        )
        .child(
            div()
                .text_size(sp(10.5))
                .font_features(tabular_nums())
                .text_color(palette.text_2)
                .child(t.t_args(
                    "task.torrent-preview-selected-count",
                    &[
                        ("count", &preview.paged_selected_count().to_string()),
                        ("total", &preview.total_count.to_string()),
                    ],
                )),
        )
        .child(
            v_flex()
                .rounded(px(6.))
                .border_1()
                .border_color(palette.border)
                .bg(palette.bg)
                .child(header)
                .child(
                    body.overflow_y_scrollbar()
                        .id(SharedString::from(format!("paged-scroll-{item_id}"))),
                ),
        )
}

struct PagedRowCtx<'a> {
    item_id: u64,
    torrent_path: &'a str,
    preview: &'a FilePreview,
    t: &'a I18n,
    palette: RisukoPalette,
}

fn render_paged_folder_row(
    row_idx: usize,
    row: PagedTreeRow,
    select_ranges: String,
    expanded: bool,
    ctx: &PagedRowCtx<'_>,
    cx: &mut Context<AddTaskView>,
) -> Div {
    let item_id = ctx.item_id;
    let palette = ctx.palette;
    let pad_start = inset::CONTROL + gap::SECTION * row.depth as f32;
    let tri = ctx.preview.folder_tri_state(&select_ranges);
    let checked = tri == TriState::Checked;
    let t_path = ctx.torrent_path.to_string();
    let folder = row.path;
    let ranges_cb = select_ranges.clone();
    let ranges_click = select_ranges;
    h_flex()
        .flex_row_dir(cx)
        .ps(pad_start, cx)
        .pe(inset::CONTROL, cx)
        .py(inset::CHIP)
        .items_center()
        .gap(gap::BOUND)
        .text_size(sp(11.))
        .child(
            Checkbox::new(SharedString::from(format!("paged-fcb-{item_id}-{row_idx}")))
                .checked(checked)
                .indeterminate(tri == TriState::Indeterminate)
                .disabled(row.loading || ranges_cb.is_empty())
                .on_click(cx.listener(move |this, val: &bool, _, cx| {
                    this.with_preview_mut(item_id, |p| {
                        let r = parse_select_ranges(&ranges_cb, p.total_count);
                        p.apply_paged_selection(&r, *val);
                    });
                    cx.notify();
                })),
        )
        .child(
            div()
                .id(SharedString::from(format!(
                    "paged-ftog-{item_id}-{row_idx}"
                )))
                .size(px(18.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_torrent_folder(item_id, t_path.clone(), folder.clone(), cx);
                }))
                .child(
                    Icon::new(if expanded {
                        IconName::ChevronDown
                    } else {
                        directional_icon(IconName::ChevronRight, ctx.t.is_rtl())
                    })
                    .size(px(12.))
                    .text_color(palette.text_3),
                ),
        )
        .child(
            Icon::new(IconName::Folder)
                .size(px(13.))
                .text_color(palette.text_3),
        )
        .child(
            div()
                .id(SharedString::from(format!("paged-fn-{item_id}-{row_idx}")))
                .flex_1()
                .min_w_0()
                .truncate()
                .cursor_pointer()
                .text_color(palette.text_1)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let next = !checked;
                    this.with_preview_mut(item_id, |p| {
                        let r = parse_select_ranges(&ranges_click, p.total_count);
                        p.apply_paged_selection(&r, next);
                    });
                    cx.notify();
                }))
                .child(if row.loading {
                    format!(
                        "{} ({})",
                        row.name,
                        ctx.t.t("task.torrent-preview-folder-loading")
                    )
                } else {
                    row.name
                }),
        )
}

fn render_paged_file_row(
    row_idx: usize,
    row: PagedTreeRow,
    index: usize,
    length: u64,
    ctx: &PagedRowCtx<'_>,
    cx: &mut Context<AddTaskView>,
) -> Div {
    let item_id = ctx.item_id;
    let palette = ctx.palette;
    let pad_start = inset::CONTROL + gap::SECTION * row.depth as f32;
    let checked = index == 0 || !ctx.preview.is_index_excluded(index);
    h_flex()
        .flex_row_dir(cx)
        .ps(pad_start, cx)
        .pe(inset::CONTROL, cx)
        .py(inset::CHIP)
        .items_center()
        .gap(gap::BOUND)
        .text_size(sp(11.))
        .font_features(tabular_nums())
        .when(checked, |el| el.bg(palette.primary_soft.opacity(0.35)))
        .child(
            Checkbox::new(SharedString::from(format!("paged-icb-{item_id}-{row_idx}")))
                .checked(checked)
                .on_click(cx.listener(move |this, val: &bool, _, cx| {
                    if index > 0 {
                        this.with_preview_mut(item_id, |p| {
                            p.apply_paged_selection(&[(index, index)], *val);
                        });
                        cx.notify();
                    }
                })),
        )
        .child(div().w(px(18.)))
        .child(
            Icon::new(IconName::File)
                .size(px(13.))
                .text_color(palette.text_3),
        )
        .child(
            div()
                .id(SharedString::from(format!("paged-in-{item_id}-{row_idx}")))
                .flex_1()
                .min_w_0()
                .truncate()
                .cursor_pointer()
                .text_color(palette.text_1)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if index > 0 {
                        let next = !checked;
                        this.with_preview_mut(item_id, |p| {
                            p.apply_paged_selection(&[(index, index)], next);
                        });
                        cx.notify();
                    }
                }))
                .child(row.name),
        )
        .child(
            div()
                .w(px(64.))
                .flex_shrink_0()
                .text_end(cx)
                .text_color(palette.text_3)
                .child(bytes_to_size(length)),
        )
}

fn render_paged_row(
    row_idx: usize,
    row: PagedTreeRow,
    ctx: &PagedRowCtx<'_>,
    cx: &mut Context<AddTaskView>,
) -> Div {
    let item_id = ctx.item_id;
    let palette = ctx.palette;
    let pad_start = inset::CONTROL + gap::SECTION * row.depth as f32;
    match row.kind {
        PagedRowKind::LoadMore => {
            let t_path = ctx.torrent_path.to_string();
            let folder = row.path;
            h_flex()
                .flex_row_dir(cx)
                .ps(pad_start, cx)
                .py(inset::CHIP)
                .child(
                    UiBtn::new(
                        SharedString::from(format!("paged-more-{item_id}-{row_idx}")),
                        ctx.t.t(if row.loading {
                            "task.torrent-preview-loading-more"
                        } else {
                            "task.torrent-preview-load-more"
                        }),
                    )
                    .ghost()
                    .size(BtnSize::Xs)
                    .disabled(row.loading)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.load_torrent_page(item_id, t_path.clone(), folder.clone(), true, cx);
                    }))
                    .render(palette, cx),
                )
        }
        PagedRowKind::Folder {
            select_ranges,
            expanded,
        } => {
            let row_meta = PagedTreeRow {
                kind: PagedRowKind::LoadMore,
                ..row
            };
            render_paged_folder_row(row_idx, row_meta, select_ranges, expanded, ctx, cx)
        }
        PagedRowKind::File { index, length } => {
            let row_meta = PagedTreeRow {
                kind: PagedRowKind::LoadMore,
                ..row
            };
            render_paged_file_row(row_idx, row_meta, index, length, ctx, cx)
        }
    }
}
