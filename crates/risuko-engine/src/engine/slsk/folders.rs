use std::path::PathBuf;

use risuko_slsk::{parse_slsk_uri, sanitize_component, RemoteFile, SlskTarget};

const PATH_BUDGET: usize = if cfg!(windows) { 240 } else { 4000 };
const PATH_SLACK: usize = 16;
const MAX_LOCAL_DEPTH: usize = 16;

fn local_dir(
    base_dir: &str,
    file_path: &str,
    folder: Option<&str>,
    parent_folder: bool,
) -> PathBuf {
    local_dir_within(base_dir, file_path, folder, parent_folder, PATH_BUDGET)
}

fn local_dir_within(
    base_dir: &str,
    file_path: &str,
    folder: Option<&str>,
    parent_folder: bool,
    budget: usize,
) -> PathBuf {
    let mut parts: Vec<&str> = file_path.split('\\').collect();
    let name = parts.pop().unwrap_or(file_path);
    let components: Vec<&str> = match folder {
        Some(folder) => {
            let folder = folder.trim_end_matches('\\');
            let top = folder.rsplit('\\').next().unwrap_or(folder);
            let below = file_path
                .strip_prefix(folder)
                .and_then(|rest| rest.strip_prefix('\\'))
                .map_or(Vec::new(), |rest| {
                    let mut inner: Vec<&str> = rest.split('\\').collect();
                    inner.pop();
                    inner
                });
            std::iter::once(top).chain(below).collect()
        }
        None if parent_folder => parts.last().copied().into_iter().collect(),
        None => Vec::new(),
    };
    let mut sanitized: Vec<String> = components.into_iter().map(sanitize_component).collect();
    let used = base_dir.len() + sanitize_component(name).len() + PATH_SLACK;
    let max_depth = ((budget.saturating_sub(used)) / 9).clamp(1, MAX_LOCAL_DEPTH);
    if sanitized.len() > max_depth {
        let head = sanitized[..max_depth - 1].to_vec();
        let tail = sanitized[max_depth - 1..].join("_");
        sanitized = head;
        sanitized.push(sanitize_component(&tail));
    }
    let spent: usize = sanitized.iter().map(|part| part.len() + 1).sum();
    if used + spent > budget && !sanitized.is_empty() {
        let each = (budget.saturating_sub(used) / sanitized.len())
            .saturating_sub(1)
            .max(8);
        for part in &mut sanitized {
            *part = risuko_slsk::cap_length(part, each);
        }
    }
    let mut dir = PathBuf::from(base_dir);
    dir.extend(sanitized);
    dir
}

pub fn single_file_dir(base_dir: &str, uri: &str, parent_folder: bool) -> String {
    match parse_slsk_uri(uri) {
        Ok(target) => local_dir(base_dir, &target.path, None, parent_folder)
            .to_string_lossy()
            .into_owned(),
        Err(_) => base_dir.to_string(),
    }
}

pub fn folder_download_plan(
    user: &str,
    folder: &str,
    files: &[RemoteFile],
    base_dir: &str,
) -> Vec<(String, String)> {
    let folder = folder.trim_end_matches('\\');
    let prefix = format!("{folder}\\");
    files
        .iter()
        .filter(|file| file.path.starts_with(&prefix))
        .map(|file| {
            let dir = local_dir(base_dir, &file.path, Some(folder), false);
            let target = SlskTarget {
                username: user.to_string(),
                path: file.path.clone(),
                size: Some(file.size),
            };
            (target.to_uri(), dir.to_string_lossy().into_owned())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn dir_of(base: &str, path: &str, folder: Option<&str>, parent: bool) -> PathBuf {
        local_dir_within(base, path, folder, parent, 4000)
    }

    #[test]
    fn folder_downloads_keep_the_selected_hierarchy() {
        let base = "/dl";
        let folder = Some("Music\\Artist\\Album");
        assert_eq!(
            dir_of(base, "Music\\Artist\\Album\\01.mp3", folder, false),
            Path::new("/dl/Album")
        );
        assert_eq!(
            dir_of(
                base,
                "Music\\Artist\\Album\\CD2\\Bonus\\09.mp3",
                folder,
                false
            ),
            Path::new("/dl/Album/CD2/Bonus")
        );
        assert_eq!(
            dir_of(base, "Music\\Artist\\Album\\01.mp3", folder, true),
            Path::new("/dl/Album")
        );
    }

    #[test]
    fn single_files_go_to_the_base_or_their_parent_folder() {
        let path = "@@share\\Music\\Some Album\\01.mp3";
        assert_eq!(dir_of("/dl", path, None, false), Path::new("/dl"));
        assert_eq!(dir_of("/dl", path, None, true), Path::new("/dl/Some Album"));
        assert_eq!(dir_of("/dl", "root.mp3", None, true), Path::new("/dl"));
        let uri = SlskTarget {
            username: "bob".into(),
            path: path.into(),
            size: Some(1),
        }
        .to_uri();
        let on = PathBuf::from(single_file_dir("/dl", &uri, true));
        assert_eq!(on, Path::new("/dl/Some Album"));
        assert_eq!(single_file_dir("/dl", &uri, false), "/dl");
        assert_eq!(single_file_dir("/dl", "slsk://broken", true), "/dl");
    }

    #[test]
    fn hostile_remote_paths_cannot_leave_the_download_directory() {
        let hostile = [
            "..\\..\\..\\etc\\passwd",
            "Album\\..\\..\\x.mp3",
            "C:\\Windows\\System32\\evil.dll",
            "\\\\server\\share\\a.mp3",
            "/abs/olute/a.mp3",
            "Album\\\\\\\\a.mp3",
            "CON\\NUL\\a.mp3",
        ];
        for path in hostile {
            for (folder, parent) in [
                (None, false),
                (None, true),
                (path.rsplit_once('\\').map(|x| x.0), false),
            ] {
                let dir = dir_of("/dl", path, folder, parent);
                assert!(dir.starts_with("/dl"), "{path}: {dir:?}");
                assert!(
                    dir.components()
                        .all(|part| !matches!(part, std::path::Component::ParentDir)),
                    "{path}: {dir:?}"
                );
                let rel = dir.strip_prefix("/dl").unwrap();
                for part in rel.components() {
                    let name = part.as_os_str().to_string_lossy();
                    assert!(
                        !name.contains([':', '*', '?', '"', '<', '>', '|']),
                        "{name}"
                    );
                    assert!(!name.eq_ignore_ascii_case("con") && !name.eq_ignore_ascii_case("nul"));
                }
            }
        }
    }

    #[test]
    fn very_deep_and_long_paths_are_shortened_to_fit_the_budget() {
        let long = "x".repeat(110);
        let path = format!("{long}\\{long}\\{long}\\{long}\\song.flac");
        let folder = format!("{long}\\{long}");
        let base = "C:\\Users\\someone\\Downloads";
        let dir = local_dir_within(base, &path, Some(&folder), false, 240);
        let total = dir.to_string_lossy().len() + 1 + "song.flac.part".len() + 7;
        assert!(total <= 240, "{total}: {dir:?}");
        assert!(dir.to_string_lossy().starts_with(base));
        let relative = dir.strip_prefix(base).unwrap();
        assert_eq!(relative.components().count(), 3);
        let again = local_dir_within(base, &path, Some(&folder), false, 240);
        assert_eq!(dir, again);

        let deep = format!("{}\\song.flac", vec!["sub"; 40].join("\\"));
        let deep_dir = local_dir_within(base, &deep, Some("sub"), false, 240);
        assert!(deep_dir.to_string_lossy().len() + 20 <= 240, "{deep_dir:?}");
    }

    #[test]
    fn folder_plans_stay_inside_the_chosen_directory() {
        let files = vec![
            RemoteFile {
                path: "Music\\Album\\CD1\\01.mp3".into(),
                size: 3,
                attributes: vec![],
            },
            RemoteFile {
                path: "Music\\Album\\02.mp3".into(),
                size: 4,
                attributes: vec![],
            },
            RemoteFile {
                path: "Music\\Other\\03.mp3".into(),
                size: 5,
                attributes: vec![],
            },
        ];
        let plan = folder_download_plan("bob", "Music\\Album", &files, "/dl");
        assert_eq!(plan.len(), 2);
        assert!(Path::new(&plan[0].1).ends_with(Path::new("Album").join("CD1")));
        assert!(Path::new(&plan[1].1).ends_with("Album"));
        assert!(plan.iter().all(|(uri, ..)| parse_slsk_uri(uri).is_ok()));
    }
}
