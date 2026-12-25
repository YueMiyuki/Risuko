use std::collections::HashSet;

use gpui_kit::{App, Modifiers};
use risuko_core::tasks::TaskView;

#[derive(Debug, Default)]
pub struct Selection {
    chosen: HashSet<String>,
    anchor: Option<String>,
    last: Option<String>,
}

fn place_of(gid: Option<&String>, tasks: &[TaskView]) -> Option<usize> {
    let gid = gid?;
    tasks.iter().position(|task| task.gid == *gid)
}

impl Selection {
    pub fn has(&self, gid: &str) -> bool {
        self.chosen.contains(gid)
    }

    pub fn len(&self) -> usize {
        self.chosen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.chosen.is_empty()
    }

    pub fn last(&self) -> Option<&str> {
        self.last.as_deref().filter(|gid| self.has(gid))
    }

    pub fn in_order(&self, tasks: &[TaskView]) -> Vec<TaskView> {
        let chosen = tasks.iter().filter(|task| self.has(&task.gid));
        chosen.cloned().collect()
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn only(&mut self, gid: &str) {
        self.chosen = HashSet::from([gid.to_string()]);
        self.anchor = Some(gid.to_string());
        self.last = Some(gid.to_string());
    }

    pub fn all(&self) -> HashSet<String> {
        self.chosen.clone()
    }

    pub fn set(&mut self, gids: impl Iterator<Item = String>) {
        self.chosen = gids.collect();
    }

    pub fn keep_present(&mut self, tasks: &[TaskView]) {
        self.chosen
            .retain(|gid| tasks.iter().any(|task| task.gid == *gid));
    }

    pub fn click(&mut self, gid: &str, keys: &Modifiers, tasks: &[TaskView], cx: &App) {
        let place = tasks.iter().position(|task| task.gid == gid);
        match (place_of(self.anchor.as_ref(), tasks), place) {
            (Some(anchor), Some(place)) if keys.shift => {
                self.choose_between(anchor, place, tasks);
            }
            _ if keys.secondary(cx) || keys.shift => {
                if !self.chosen.remove(gid) {
                    self.chosen.insert(gid.to_string());
                }
                self.anchor = Some(gid.to_string());
                self.last = Some(gid.to_string());
            }
            _ => self.only(gid),
        }
    }

    fn choose_between(&mut self, anchor: usize, place: usize, tasks: &[TaskView]) {
        let range = anchor.min(place)..=anchor.max(place);
        self.chosen = tasks[range].iter().map(|task| task.gid.clone()).collect();
        self.last = Some(tasks[place].gid.clone());
    }

    // The row the keyboard moved to
    pub fn step(&mut self, key: &str, extend: bool, tasks: &[TaskView]) -> Option<usize> {
        let end = tasks.len().checked_sub(1)?;
        let last = place_of(self.last.as_ref(), tasks);
        let place = match (key, last) {
            ("home", _) | ("down", None) => 0,
            ("end", _) | ("up", None) => end,
            ("up", Some(last)) => last.saturating_sub(1),
            ("down", Some(last)) => (last + 1).min(end),
            _ => return None,
        };
        match place_of(self.anchor.as_ref(), tasks) {
            Some(anchor) if extend => self.choose_between(anchor, place, tasks),
            _ => self.only(&tasks[place].gid),
        }
        Some(place)
    }
}
