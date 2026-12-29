use std::collections::BTreeSet;

use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Styled as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::tasks::{FileView, TaskState};
use risuko_core::utils::format::format_progress_percent;
use serde_json::{Map, Value};

use super::DetailPanel;
use crate::ui::files::{FilePicker, PickFile};
use crate::ui::kit::{toast, Btn};
use crate::ui::shared::{i18n, tr, AskCore as _};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::Palette;

#[derive(Default)]
pub struct Picks {
    picker: Option<Entity<FilePicker>>,
    saved: BTreeSet<usize>,
    is_saving: bool,
}

fn pick_file(file: &FileView, state: TaskState, p: &Palette) -> PickFile {
    let is_done = file.completed >= file.length;
    let percent = || format_progress_percent(file.length, file.completed);
    let note = if state == TaskState::Checking && file.completed == 0 {
        Some(("—".to_string(), p.text_3))
    } else if file.failed {
        Some((percent(), p.danger))
    } else {
        (file.selected && !is_done).then(|| (percent(), p.text_2))
    };
    PickFile {
        index: file.index,
        path: file.path.clone(),
        length: file.length,
        note,
    }
}

impl Picks {
    pub fn follow(&mut self, files: &[FileView], state: TaskState, cx: &mut App) {
        let p = Palette::current(cx);
        let rows: Vec<PickFile> = files
            .iter()
            .map(|file| pick_file(file, state, &p))
            .collect();
        let selected = files.iter().filter(|file| file.selected);
        let selected: BTreeSet<usize> = selected.map(|file| file.index).collect();
        let is_changed = self.is_changed(cx);
        let same = self
            .picker
            .as_ref()
            .filter(|picker| picker.read(cx).len() == files.len());
        let Some(picker) = same else {
            self.saved = selected.clone();
            self.picker = Some(cx.new(|_| FilePicker::new(rows, selected)));
            return;
        };
        picker.update(cx, |picker, cx| {
            picker.set_notes(rows, cx);
            if !is_changed {
                picker.set_chosen(selected.clone(), cx);
            }
        });
        if !is_changed {
            self.saved = selected;
        }
    }

    pub fn is_changed(&self, cx: &App) -> bool {
        let picker = self.picker.as_ref();
        picker.is_some_and(|picker| *picker.read(cx).chosen() != self.saved)
    }

    pub fn discard(&self, cx: &mut App) {
        if let Some(picker) = self.picker.as_ref().filter(|_| self.is_changed(cx)) {
            picker.update(cx, |picker, cx| picker.set_chosen(self.saved.clone(), cx));
        }
    }
}

impl DetailPanel {
    fn save_picks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = self.picks.picker.as_ref().map(|picker| picker.read(cx)) else {
            return;
        };
        let chosen = picker.chosen().clone();
        if chosen.is_empty() {
            toast::warning(tr("task.select-at-least-one", cx), window, cx);
            return;
        }
        let option = Value::String(picker.select_option());
        let options = Map::from_iter([("select-file".to_string(), option)]);
        let gid = self.task.gid.clone();
        let asked = gid.clone();
        self.picks.is_saving = true;
        cx.notify();
        cx.ask(
            window,
            |core| async move { core.change_task_options(&gid, options).await },
            move |panel, answer, window, cx| {
                let is_saved = answer.is_ok();
                match answer {
                    Ok(()) => toast::success(tr("task.edit-success", cx), window, cx),
                    Err(error) => toast::error(error, window, cx),
                }
                if asked != panel.task.gid {
                    return;
                }
                panel.picks.is_saving = false;
                if is_saved {
                    panel.picks.saved = chosen;
                    panel.refresh(window, cx);
                }
                cx.notify();
            },
        );
    }

    fn save_row(&self, t: &I18n, cx: &mut Context<Self>) -> impl IntoElement {
        let discard = cx.listener(|panel, _, _, cx| {
            panel.picks.discard(cx);
            cx.notify();
        });
        h_flex()
            .flex_row_dir(cx)
            .flex_shrink_0()
            .justify_flex_end()
            .gap(gap::PEER)
            .p(inset::WELL)
            .child(Btn::new("detail-files-discard", t.t("app.reset")).on_click(discard))
            .child(
                Btn::new("detail-files-save", t.t("app.save"))
                    .primary()
                    .busy(self.picks.is_saving)
                    .on_click(cx.listener(|panel, _, window, cx| panel.save_picks(window, cx))),
            )
    }

    pub(super) fn file_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_changed = self.picks.is_changed(cx);
        v_flex()
            .size_full()
            .children(self.picks.picker.clone())
            .children(is_changed.then(|| self.save_row(&i18n(cx), cx)))
    }
}
