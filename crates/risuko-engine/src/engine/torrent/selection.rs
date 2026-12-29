use std::collections::HashSet;

use serde_json::{Map, Value};

// The files to fetch, as indices into the torrent, and the `select-file` text to keep for it
pub(super) fn initial_file_selection(
    options: &Map<String, Value>,
    magnet_select: Option<&[usize]>,
    selectable: &[usize],
) -> (Option<Vec<usize>>, Option<String>) {
    if let Some(chosen) = options.get("select-file") {
        let Some(display) = chosen.as_str().and_then(parse_select_file) else {
            return (None, None);
        };
        return (matching(&display, selectable), None);
    }
    let Some(magnet_select) = magnet_select else {
        return (None, None);
    };
    let display = torrent_to_display_indices(magnet_select, selectable);
    if display.is_empty() {
        tracing::warn!("magnet so= matches none of the torrent's files; selecting everything");
        return (None, None);
    }
    let only_files = display_to_torrent_indices(&display, selectable);
    (Some(only_files), Some(format_select_file(&display)))
}

pub(super) fn matching(display: &[usize], selectable: &[usize]) -> Option<Vec<usize>> {
    let indices = display_to_torrent_indices(display, selectable);
    if indices.is_empty() {
        tracing::warn!("select-file matches none of the torrent's files; selecting everything");
    }
    (!indices.is_empty()).then_some(indices)
}

const MAX_SELECT_FILE_INDICES: usize = 1_000_000;

pub(crate) fn parse_select_file(raw: &str) -> Option<Vec<usize>> {
    let mut out = std::collections::BTreeSet::new();
    for part in raw.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (start, end) = match part.split_once('-') {
            Some((a, b)) => (
                a.trim().parse::<usize>().ok(),
                b.trim().parse::<usize>().ok(),
            ),
            None => {
                let i = part.parse::<usize>().ok();
                (i, i)
            }
        };
        let (Some(start), Some(end)) = (start, end) else {
            continue;
        };
        if start == 0 || end < start {
            continue;
        }
        for i in start..=end {
            if out.len() >= MAX_SELECT_FILE_INDICES {
                break;
            }
            out.insert(i - 1);
        }
    }
    (!out.is_empty()).then(|| out.into_iter().collect())
}

fn format_select_file(indices: &[usize]) -> String {
    let mut sorted = indices.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut parts = Vec::new();
    let mut iter = sorted.into_iter().peekable();
    while let Some(start) = iter.next() {
        let mut end = start;
        while iter.peek() == Some(&(end + 1)) {
            end += 1;
            iter.next();
        }
        parts.push(if start == end {
            format!("{}", start + 1)
        } else {
            format!("{}-{}", start + 1, end + 1)
        });
    }
    parts.join(",")
}

fn display_to_torrent_indices(display: &[usize], selectable: &[usize]) -> Vec<usize> {
    display
        .iter()
        .filter_map(|&i| selectable.get(i).copied())
        .collect()
}

pub(crate) fn selection_within(indices: Vec<usize>, file_count: usize) -> Option<HashSet<usize>> {
    let kept: HashSet<usize> = indices.into_iter().filter(|&i| i < file_count).collect();
    (!kept.is_empty()).then_some(kept)
}

fn torrent_to_display_indices(torrent: &[usize], selectable: &[usize]) -> Vec<usize> {
    torrent
        .iter()
        .filter_map(|t| selectable.binary_search(t).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn select_file_accepts_aria2_ranges() {
        assert_eq!(parse_select_file("1-3,5"), Some(vec![0, 1, 2, 4]));
        assert_eq!(parse_select_file(" 2 , 2-3 ,"), Some(vec![1, 2]));
        assert_eq!(parse_select_file("0,4-2,x"), None);
        assert_eq!(parse_select_file(""), None);
        assert_eq!(
            parse_select_file("1-4294967295").map(|v| v.len()),
            Some(MAX_SELECT_FILE_INDICES)
        );
        assert_eq!(format_select_file(&[4, 0, 1, 2, 2]), "1-3,5");
        assert_eq!(format_select_file(&[7]), "8");
    }

    #[test]
    fn a_task_selection_overrides_the_magnet_and_matching_nothing_selects_everything() {
        let selectable = [0, 2, 3];
        let so: &[usize] = &[2, 3];
        let choose = |select_file: Option<&str>, magnet: &[usize]| {
            let mut options = Map::new();
            if let Some(text) = select_file {
                options.insert("select-file".into(), json!(text));
            }
            initial_file_selection(&options, Some(magnet), &selectable)
        };
        assert_eq!(
            choose(None, so),
            (Some(vec![2, 3]), Some("2-3".to_string()))
        );
        assert_eq!(choose(None, &[1, 7]), (None, None));
        assert_eq!(choose(Some(""), so), (None, None));
        assert_eq!(choose(Some("99"), so), (None, None));
        assert_eq!(choose(Some("1,99"), so), (Some(vec![0]), None));
        assert_eq!(selection_within(vec![99], 3), None);
        assert_eq!(selection_within(vec![1, 99], 3), Some(HashSet::from([1])));
    }

    #[test]
    fn display_indices_skip_what_cannot_be_selected() {
        let selectable = [0, 2];
        assert_eq!(display_to_torrent_indices(&[1], &selectable), [2]);
        assert_eq!(display_to_torrent_indices(&[5], &selectable), [0usize; 0]);
        assert_eq!(torrent_to_display_indices(&[2, 9, 0], &selectable), [1, 0]);
    }
}
