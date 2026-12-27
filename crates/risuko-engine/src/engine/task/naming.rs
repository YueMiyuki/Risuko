use std::path::{Path, PathBuf};

use super::{DownloadTask, TaskKind, TaskStatus};
use crate::engine::part_claim::swarm_partial_path;
use crate::engine::part_file::without_part_suffix;
use crate::engine::torrent::{disk_component, in_subfolder};

fn is_link(path: &str) -> bool {
    path.contains("://") || path.starts_with("magnet:")
}

fn name_in_link(link: &str) -> Option<String> {
    let link = url::Url::parse(link).ok()?;
    let last = link.path_segments()?.rfind(|part| !part.is_empty())?;
    let name = percent_encoding::percent_decode_str(last).decode_utf8_lossy();
    let name = name.trim();
    (!name.is_empty() && !name.contains(['/', '\\'])).then(|| name.to_string())
}

impl DownloadTask {
    pub fn link(&self) -> Option<&str> {
        let listed = || Some(self.files.first()?.uris.first()?.uri.as_str());
        let link = self.uris.first().map(String::as_str).or_else(listed);
        link.filter(|link| !link.trim().is_empty())
    }

    pub fn swarm_partial(&self) -> Option<PathBuf> {
        let link = self.uris.first().filter(|_| self.kind.is_swarm())?;
        swarm_partial_path(link, self.dir.trim())
    }

    pub fn name(&self) -> String {
        if let Some(name) = self.bt_name.as_ref().filter(|name| !name.trim().is_empty()) {
            return name.clone();
        }
        let path = self.files.first().map_or("", |file| file.path.trim());
        if !path.is_empty() && !is_link(path) {
            if let Some(name) = Path::new(path).file_name() {
                return without_part_suffix(&name.to_string_lossy()).to_string();
            }
        }
        let link = self.link().unwrap_or(path);
        name_in_link(link).unwrap_or_else(|| link.to_string())
    }

    pub fn name_or_gid(&self) -> String {
        Some(self.name())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| self.gid.clone())
    }

    pub fn main_path(&self) -> String {
        match &self.bt_name {
            None if self.kind == TaskKind::Torrent => return self.dir.clone(),
            Some(name) if self.files.len() > 1 && !name.is_empty() => {
                if !in_subfolder(&self.options) {
                    return self.dir.clone();
                }
                let folder = Path::new(&self.dir).join(disk_component(name));
                return folder.to_string_lossy().into();
            }
            _ => {}
        }
        match self.files.first().map(|file| file.path.as_str()) {
            None | Some("") => self.dir.clone(),
            // A torrent writes under the names it lists, and one of those can end in .part
            Some(path) if self.status == TaskStatus::Complete && self.kind != TaskKind::Torrent => {
                without_part_suffix(path).to_string()
            }
            Some(path) => path.to_string(),
        }
    }

    // A script may move what it gets, and the download folder holds other downloads too
    pub(crate) fn script_path(&self) -> String {
        let path = self.main_path();
        let mut chosen = self.files.iter().filter(|file| file.selected);
        match chosen.find(|file| !file.path.is_empty()) {
            Some(file) if path == self.dir => file.path.clone(),
            _ => path,
        }
    }
}
