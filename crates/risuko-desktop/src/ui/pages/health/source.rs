use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use super::lines::Line;

pub(super) type Stamp = (String, u64, u64);

#[derive(Debug, PartialEq, Eq)]
pub(super) struct FileName {
    pub name: String,
    pub label: String,
}

pub(super) struct Fresh {
    pub stamp: Option<Stamp>,
    pub lines: Vec<Line>,
    pub is_truncated: bool,
}

pub(super) struct Reading {
    pub files: Vec<FileName>,
    // None when the lines on screen stay. An error leaves the files to pick from
    pub fresh: Result<Option<Fresh>, String>,
}

fn read_lines(core: &RisukoCore, stamp: Option<Stamp>) -> Result<Fresh, String> {
    let found = stamp
        .as_ref()
        .map(|(name, ..)| core.read_log_file(name, None, None))
        .transpose()?;
    let is_truncated = found.as_ref().is_some_and(|found| found.truncated);
    let entries = found.into_iter().flat_map(|found| found.entries);
    Ok(Fresh {
        lines: entries.map(Line::from).collect(),
        is_truncated,
        stamp,
    })
}

pub(super) fn read(
    core: &RisukoCore,
    wanted: Option<String>,
    known: Option<Stamp>,
    is_following: bool,
) -> Result<Reading, String> {
    let files = core.list_log_files()?;
    let chosen = wanted.and_then(|name| files.iter().find(|file| file.name == name));
    let file = chosen.or_else(|| files.first());
    let stamp = file.map(|f| (f.name.clone(), f.size, f.modified_ms));
    let is_same = known.is_some() && (stamp == known || !is_following);
    let fresh = if is_same {
        Ok(None)
    } else {
        read_lines(core, stamp).map(Some)
    };
    let files = files.into_iter().map(|file| FileName {
        label: format!("{} · {}", file.name, bytes_to_size(file.size)),
        name: file.name,
    });
    Ok(Reading {
        files: files.collect(),
        fresh,
    })
}
