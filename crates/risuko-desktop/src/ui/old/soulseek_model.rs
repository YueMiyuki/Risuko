use std::collections::{HashMap, HashSet};

use risuko_core::i18n::I18n;
use risuko_core::slsk_view::{HitFile, SearchHit};
use risuko_engine::engine::slsk::{RemoteDir, RemoteFile};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileItem {
    pub path: String,
    pub name: String,
    pub size: u64,
    pub bitrate: Option<u32>,
    pub duration: Option<u32>,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u32>,
    pub ext: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Mp3,
    Flac,
    Ogg,
    Aac,
    Wav,
    Other,
}

impl Format {
    pub const ALL: [Format; 6] = [
        Format::Mp3,
        Format::Flac,
        Format::Ogg,
        Format::Aac,
        Format::Wav,
        Format::Other,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Format::Mp3 => "MP3",
            Format::Flac => "FLAC",
            Format::Ogg => "OGG",
            Format::Aac => "AAC",
            Format::Wav => "WAV",
            Format::Other => "Other",
        }
    }

    pub fn label(self, t: &I18n) -> String {
        match self {
            Format::Other => t.t("app.soulseek-format-other"),
            Format::Mp3 | Format::Flac | Format::Ogg | Format::Aac | Format::Wav => {
                self.id().to_string()
            }
        }
    }

    fn bit(self) -> u8 {
        match self {
            Format::Mp3 => 1,
            Format::Flac => 2,
            Format::Ogg => 4,
            Format::Aac => 8,
            Format::Wav => 16,
            Format::Other => 32,
        }
    }

    pub fn of_extension(ext: &str) -> Format {
        match ext {
            "mp3" | "mp2" => Format::Mp3,
            "flac" => Format::Flac,
            "ogg" | "opus" | "oga" => Format::Ogg,
            "m4a" | "aac" | "mp4" | "m4b" => Format::Aac,
            "wav" | "aif" | "aiff" | "ape" | "wv" | "alac" => Format::Wav,
            _ => Format::Other,
        }
    }
}

impl FileItem {
    fn from_hit(file: &HitFile) -> FileItem {
        let name = base_name(&file.path).to_string();
        let ext = extension_of(&name);
        FileItem {
            path: file.path.clone(),
            name,
            size: file.size,
            bitrate: file.bitrate,
            duration: file.duration,
            sample_rate: file.sample_rate,
            bit_depth: file.bit_depth,
            ext,
        }
    }

    fn from_remote(file: RemoteFile) -> FileItem {
        let attr = |wanted: u32| {
            file.attributes
                .iter()
                .find(|(code, _)| *code == wanted)
                .map(|(_, value)| *value)
        };
        let (bitrate, duration) = (attr(0), attr(1));
        let (sample_rate, bit_depth) = (attr(4), attr(5));
        let name = base_name(&file.path).to_string();
        let ext = extension_of(&name);
        FileItem {
            path: file.path,
            name,
            size: file.size,
            bitrate,
            duration,
            sample_rate,
            bit_depth,
            ext,
        }
    }

    pub fn format(&self) -> Format {
        Format::of_extension(&self.ext)
    }
}

fn extension_of(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default()
}

pub fn base_name(path: &str) -> &str {
    path.rsplit('\\').next().unwrap_or(path)
}

pub fn parent_folder(path: &str) -> &str {
    path.rsplit_once('\\').map_or("", |(folder, _)| folder)
}

pub fn short_folder(path: &str) -> String {
    let parts: Vec<&str> = path.split('\\').collect();
    if parts.len() <= 3 {
        return path.replace('\\', " / ");
    }
    format!("… / {}", parts[parts.len() - 3..].join(" / "))
}

pub fn format_duration(seconds: u32) -> String {
    let (minutes, secs) = (seconds / 60, seconds % 60);
    if minutes >= 60 {
        format!("{}:{:02}:{secs:02}", minutes / 60, minutes % 60)
    } else {
        format!("{minutes}:{secs:02}")
    }
}

pub fn quality_label(file: &FileItem) -> String {
    let lossless = matches!(file.format(), Format::Flac | Format::Wav);
    match (file.bitrate, file.sample_rate, file.bit_depth) {
        (_, Some(rate), Some(depth)) if lossless => format!("{depth}-bit {}", khz(rate)),
        (Some(bitrate), Some(rate), _) => format!("{bitrate} kbps {}", khz(rate)),
        (Some(bitrate), None, _) => format!("{bitrate} kbps"),
        (None, Some(rate), _) => khz(rate),
        (None, None, _) => String::new(),
    }
}

fn khz(rate: u32) -> String {
    let value = f64::from(rate) / 1000.0;
    if (value - value.round()).abs() < 0.05 {
        format!("{value:.0} kHz")
    } else {
        format!("{value:.1} kHz")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderGroup {
    pub path: String,
    pub files: Vec<FileItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserGroup {
    pub user: String,
    pub slot_free: bool,
    pub speed: u32,
    pub queue: u32,
    pub folders: Vec<FolderGroup>,
    pub files: usize,
    folder_index: HashMap<String, usize>,
}

#[derive(Debug, Default)]
pub struct Results {
    pub users: Vec<UserGroup>,
    index: HashMap<String, usize>,
    pub files: usize,
}

impl Results {
    pub fn ingest(&mut self, responses: &[SearchHit]) {
        for response in responses {
            let user = response.username.as_str();
            let next = self.users.len();
            let at = *self.index.entry(user.to_string()).or_insert(next);
            if at == next {
                self.users.push(UserGroup {
                    user: user.to_string(),
                    slot_free: false,
                    speed: 0,
                    queue: 0,
                    folders: Vec::new(),
                    files: 0,
                    folder_index: HashMap::new(),
                });
            }
            let group = &mut self.users[at];
            group.slot_free |= response.slot_free;
            group.speed = group.speed.max(response.upload_speed);
            group.queue = response.queue_length;
            for file in &response.files {
                group.push(FileItem::from_hit(file));
                self.files += 1;
            }
        }
    }
}

impl UserGroup {
    fn push(&mut self, item: FileItem) {
        let folder = parent_folder(&item.path).to_string();
        let next = self.folders.len();
        let at = *self.folder_index.entry(folder.clone()).or_insert(next);
        if at == next {
            self.folders.push(FolderGroup {
                path: folder,
                files: Vec::new(),
            });
        }
        self.folders[at].files.push(item);
        self.files += 1;
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filters {
    formats: u8,
    pub min_bitrate: u32,
    pub free_slot_only: bool,
}

pub const BITRATE_STEPS: [u32; 5] = [0, 128, 192, 256, 320];

impl Filters {
    pub fn has_format(&self, format: Format) -> bool {
        self.formats & format.bit() != 0
    }

    pub fn toggle_format(&mut self, format: Format) {
        self.formats ^= format.bit();
    }

    pub fn cycle_bitrate(&mut self) {
        let at = BITRATE_STEPS
            .iter()
            .position(|step| *step == self.min_bitrate)
            .unwrap_or(0);
        self.min_bitrate = BITRATE_STEPS[(at + 1) % BITRATE_STEPS.len()];
    }

    pub fn is_active(&self) -> bool {
        self.formats != 0 || self.min_bitrate > 0 || self.free_slot_only
    }

    pub fn accepts_user(&self, user: &UserGroup) -> bool {
        !self.free_slot_only || user.slot_free
    }

    pub fn accepts_file(&self, file: &FileItem) -> bool {
        if self.formats != 0 && self.formats & file.format().bit() == 0 {
            return false;
        }
        self.min_bitrate == 0 || file.bitrate.is_some_and(|rate| rate >= self.min_bitrate)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Speed,
    Queue,
    Files,
    Name,
}

impl SortKey {
    pub fn next(self) -> SortKey {
        match self {
            SortKey::Speed => SortKey::Queue,
            SortKey::Queue => SortKey::Files,
            SortKey::Files => SortKey::Name,
            SortKey::Name => SortKey::Speed,
        }
    }

    pub fn default_ascending(self) -> bool {
        matches!(self, SortKey::Queue | SortKey::Name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flat {
    User(usize),
    Folder(usize, usize),
    File(usize, usize, usize),
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Totals {
    pub users: usize,
    pub files: usize,
}

pub struct View<'a> {
    pub filters: &'a Filters,
    pub sort: SortKey,
    pub ascending: bool,
    pub open_users: &'a HashSet<usize>,
    pub open_folders: &'a HashSet<(usize, usize)>,
}

fn visible_files<'a>(
    filters: &'a Filters,
    folder: &'a FolderGroup,
) -> impl Iterator<Item = usize> + 'a {
    folder
        .files
        .iter()
        .enumerate()
        .filter(|(_, file)| filters.accepts_file(file))
        .map(|(index, _)| index)
}

fn filtered_user_counts(results: &Results, filters: &Filters) -> Vec<usize> {
    results
        .users
        .iter()
        .map(|user| {
            if !filters.accepts_user(user) {
                return 0;
            }
            if !filters.is_active() {
                return user.files;
            }
            user.folders
                .iter()
                .map(|folder| visible_files(filters, folder).count())
                .sum()
        })
        .collect()
}

fn order_users(results: &Results, view: &View<'_>, counts: &[usize]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..results.users.len())
        .filter(|at| counts[*at] > 0)
        .collect();
    order.sort_by(|a, b| {
        let (x, y) = (&results.users[*a], &results.users[*b]);
        let ordering = match view.sort {
            SortKey::Speed => x.speed.cmp(&y.speed),
            SortKey::Queue => (!x.slot_free, x.queue).cmp(&(!y.slot_free, y.queue)),
            SortKey::Files => counts[*a].cmp(&counts[*b]),
            SortKey::Name => x.user.to_lowercase().cmp(&y.user.to_lowercase()),
        };
        let ordering = if view.ascending {
            ordering
        } else {
            ordering.reverse()
        };
        ordering.then_with(|| x.user.cmp(&y.user))
    });
    order
}

pub struct Flattened {
    pub rows: Vec<Flat>,
    pub totals: Totals,
    pub user_counts: Vec<usize>,
}

pub fn flatten(results: &Results, view: &View<'_>) -> Flattened {
    let user_counts = filtered_user_counts(results, view.filters);
    let mut rows = Vec::new();
    let mut totals = Totals::default();
    for at in order_users(results, view, &user_counts) {
        let user = &results.users[at];
        let mut folders: Vec<usize> = (0..user.folders.len())
            .filter(|f| {
                visible_files(view.filters, &user.folders[*f])
                    .next()
                    .is_some()
            })
            .collect();
        if folders.is_empty() {
            continue;
        }
        folders.sort_by(|a, b| {
            user.folders[*a]
                .path
                .to_lowercase()
                .cmp(&user.folders[*b].path.to_lowercase())
        });
        totals.users += 1;
        totals.files += user_counts[at];
        rows.push(Flat::User(at));
        if !view.open_users.contains(&at) {
            continue;
        }
        for f in folders {
            let folder = &user.folders[f];
            rows.push(Flat::Folder(at, f));
            if view.open_folders.contains(&(at, f)) {
                let mut files: Vec<usize> = visible_files(view.filters, folder).collect();
                files.sort_by_key(|i| folder.files[*i].name.to_lowercase());
                rows.extend(files.into_iter().map(|i| Flat::File(at, f, i)));
            }
        }
    }
    Flattened {
        rows,
        totals,
        user_counts,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryFolder {
    pub path: String,
    pub files: Vec<FileItem>,
}

#[derive(Debug, Default)]
pub struct Library {
    pub user: String,
    pub folders: Vec<LibraryFolder>,
    lower_paths: Vec<String>,
    known_lower: HashSet<String>,
    depths: Vec<usize>,
    pub files: usize,
}

impl Library {
    pub fn from_dirs(user: String, dirs: Vec<RemoteDir>) -> Library {
        let mut folders: Vec<LibraryFolder> = dirs
            .into_iter()
            .map(|dir| LibraryFolder {
                files: dir.files.into_iter().map(FileItem::from_remote).collect(),
                path: dir.path,
            })
            .collect();
        folders.sort_by_cached_key(|folder| folder.path.to_lowercase());
        let lower_paths: Vec<String> = folders.iter().map(|f| f.path.to_lowercase()).collect();
        let known_lower: HashSet<String> = lower_paths.iter().cloned().collect();
        let depths = lower_paths
            .iter()
            .map(|lower| {
                lower
                    .match_indices('\\')
                    .filter(|(cut, _)| known_lower.contains(&lower[..*cut]))
                    .count()
            })
            .collect();
        let files = folders.iter().map(|folder| folder.files.len()).sum();
        Library {
            user,
            folders,
            lower_paths,
            known_lower,
            depths,
            files,
        }
    }

    pub fn depth(&self, at: usize) -> usize {
        self.depths.get(at).copied().unwrap_or(0)
    }

    // Names such as "Music!" sort between a folder and its children
    pub fn has_children(&self, at: usize) -> bool {
        let Some(lower) = self.lower_paths.get(at) else {
            return false;
        };
        let prefix = format!("{lower}\\");
        let first = self.lower_paths.partition_point(|path| *path < prefix);
        self.lower_paths
            .get(first)
            .is_some_and(|path| path.starts_with(&prefix))
    }

    pub fn matching_files(&self, at: usize, filter: &str) -> Vec<usize> {
        let Some(folder) = self.folders.get(at) else {
            return Vec::new();
        };
        let needle = filter.trim().to_lowercase();
        let whole = needle.is_empty()
            || self
                .lower_paths
                .get(at)
                .is_some_and(|lower| lower.contains(&needle));
        folder
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| whole || file.name.to_lowercase().contains(&needle))
            .map(|(at, _)| at)
            .collect()
    }

    pub fn visible_folders(&self, filter: &str, open: &HashSet<String>) -> Vec<usize> {
        let needle = filter.trim().to_lowercase();
        if !needle.is_empty() {
            return (0..self.folders.len())
                .filter(|at| {
                    self.lower_paths[*at].contains(&needle)
                        || self.folders[*at]
                            .files
                            .iter()
                            .any(|file| file.name.to_lowercase().contains(&needle))
                })
                .collect();
        }
        (0..self.folders.len())
            .filter(|at| {
                let lower = &self.lower_paths[*at];
                lower.match_indices('\\').all(|(cut, _)| {
                    let ancestor = &lower[..cut];
                    !self.known_lower.contains(ancestor) || open.contains(ancestor)
                })
            })
            .collect()
    }

    pub fn subtree(&self, folder: &str) -> Vec<&FileItem> {
        let target = folder.trim_end_matches('\\').to_lowercase();
        let prefix = format!("{target}\\");
        self.folders
            .iter()
            .zip(&self.lower_paths)
            .filter(|(_, lower)| **lower == target || lower.starts_with(&prefix))
            .flat_map(|(f, _)| f.files.iter())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn hit(value: serde_json::Value) -> SearchHit {
        serde_json::from_value(value).unwrap()
    }

    fn responses() -> Vec<SearchHit> {
        [
            json!({"username": "slow", "slotFree": false, "uploadSpeed": 100, "queueLength": 9,
            "files": [
                {"path": "Music\\A\\01.mp3", "size": 5, "bitrate": 128},
                {"path": "Music\\A\\02.mp3", "size": 6, "bitrate": 320},
            ]}),
            json!({"username": "fast", "slotFree": true, "uploadSpeed": 9000, "queueLength": 0,
            "files": [
                {"path": "Lossless\\B\\01.flac", "size": 50, "sampleRate": 44100, "bitDepth": 16},
                {"path": "Lossless\\B\\cover.jpg", "size": 1},
            ]}),
            json!({"username": "slow", "slotFree": false, "uploadSpeed": 100, "queueLength": 9,
                "files": [{"path": "Music\\C\\03.mp3", "size": 7, "bitrate": 256}]}),
        ]
        .map(hit)
        .into()
    }

    fn all_open(results: &Results) -> (HashSet<usize>, HashSet<(usize, usize)>) {
        let users = (0..results.users.len()).collect();
        let folders = results
            .users
            .iter()
            .enumerate()
            .flat_map(|(u, user)| (0..user.folders.len()).map(move |f| (u, f)))
            .collect();
        (users, folders)
    }

    #[test]
    fn responses_from_one_user_merge_and_group_by_folder() {
        let mut results = Results::default();
        results.ingest(&responses());
        assert_eq!(results.users.len(), 2);
        assert_eq!(results.files, 5);
        let slow = &results.users[0];
        assert_eq!(slow.folders.len(), 2);
        assert_eq!(slow.files, 3);
    }

    #[test]
    fn format_and_bitrate_filters_hide_other_files_and_empty_groups() {
        let mut results = Results::default();
        results.ingest(&responses());
        let (users, folders) = all_open(&results);
        let mut filters = Filters::default();
        filters.toggle_format(Format::Mp3);
        filters.min_bitrate = 256;
        let view = View {
            filters: &filters,
            sort: SortKey::Name,
            ascending: true,
            open_users: &users,
            open_folders: &folders,
        };
        let out = flatten(&results, &view);
        assert_eq!(out.totals, Totals { users: 1, files: 2 });
        assert_eq!(out.user_counts[0], 2);
        assert_eq!(out.user_counts[1], 0);
        assert!(out.rows.iter().all(|row| !matches!(row, Flat::User(1))));
    }

    #[test]
    fn sorting_puts_the_fastest_or_shortest_queue_first() {
        let mut results = Results::default();
        results.ingest(&responses());
        let (users, folders) = all_open(&results);
        let filters = Filters::default();
        let first_user = |sort: SortKey, ascending: bool| {
            let view = View {
                filters: &filters,
                sort,
                ascending,
                open_users: &users,
                open_folders: &folders,
            };
            flatten(&results, &view).rows.first().copied()
        };
        assert_eq!(first_user(SortKey::Speed, false), Some(Flat::User(1)));
        assert_eq!(first_user(SortKey::Queue, true), Some(Flat::User(1)));
        assert_eq!(first_user(SortKey::Files, false), Some(Flat::User(0)));
    }

    #[test]
    fn sort_by_files_uses_filtered_counts() {
        let mut results = Results::default();
        results.ingest(&[
            hit(
                json!({"username": "many_mp3", "slotFree": true, "uploadSpeed": 1, "queueLength": 0,
                "files": [
                    {"path": "a\\1.mp3", "size": 1},
                    {"path": "a\\2.mp3", "size": 1},
                    {"path": "a\\3.mp3", "size": 1},
                    {"path": "a\\4.flac", "size": 1},
                ]}),
            ),
            hit(
                json!({"username": "two_flac", "slotFree": true, "uploadSpeed": 1, "queueLength": 0,
                "files": [
                    {"path": "b\\1.flac", "size": 1},
                    {"path": "b\\2.flac", "size": 1},
                ]}),
            ),
        ]);
        let mut filters = Filters::default();
        filters.toggle_format(Format::Flac);
        let view = View {
            filters: &filters,
            sort: SortKey::Files,
            ascending: false,
            open_users: &HashSet::new(),
            open_folders: &HashSet::new(),
        };
        assert_eq!(
            flatten(&results, &view).rows.first().copied(),
            Some(Flat::User(1))
        );
    }

    #[test]
    fn collapsed_users_and_folders_emit_fewer_rows() {
        let mut results = Results::default();
        results.ingest(&responses());
        let filters = Filters::default();
        let none = HashSet::new();
        let view = View {
            filters: &filters,
            sort: SortKey::Name,
            ascending: true,
            open_users: &none,
            open_folders: &HashSet::new(),
        };
        assert_eq!(flatten(&results, &view).rows.len(), 2);
        let users: HashSet<usize> = [0, 1].into_iter().collect();
        let view = View {
            filters: &filters,
            sort: SortKey::Name,
            ascending: true,
            open_users: &users,
            open_folders: &HashSet::new(),
        };
        assert_eq!(flatten(&results, &view).rows.len(), 2 + 3);
    }

    #[test]
    fn thousands_of_results_flatten_quickly() {
        let mut results = Results::default();
        let batch: Vec<SearchHit> = (0..2000)
            .map(|user| {
                let files: Vec<serde_json::Value> = (0..40)
                    .map(|n| json!({"path": format!("M\\album {}\\{n:02}.mp3", n % 4), "size": n}))
                    .collect();
                hit(json!({"username": format!("user{user}"), "slotFree": false,
                    "uploadSpeed": user, "queueLength": 0, "files": files}))
            })
            .collect();
        results.ingest(&batch);
        let (users, folders) = all_open(&results);
        let filters = Filters::default();
        let view = View {
            filters: &filters,
            sort: SortKey::Speed,
            ascending: false,
            open_users: &users,
            open_folders: &folders,
        };
        let started = std::time::Instant::now();
        let out = flatten(&results, &view);
        assert_eq!(out.totals.files, 80_000);
        assert_eq!(out.rows.len(), 2000 + 2000 * 4 + 80_000);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn quality_and_durations_read_naturally() {
        let item = |value| FileItem::from_hit(&serde_json::from_value(value).unwrap());
        let flac =
            item(json!({"path": "a\\b.flac", "size": 1, "sampleRate": 44100, "bitDepth": 16}));
        assert_eq!(quality_label(&flac), "16-bit 44.1 kHz");
        let mp3 = item(json!({"path": "a\\b.mp3", "size": 1, "bitrate": 320}));
        assert_eq!(quality_label(&mp3), "320 kbps");
        assert_eq!(format_duration(225), "3:45");
        assert_eq!(format_duration(3725), "1:02:05");
        assert_eq!(short_folder("a\\b"), "a / b");
        assert_eq!(short_folder("a\\b\\c\\d\\e"), "… / c / d / e");
    }

    fn library() -> Library {
        let dir = |path: &str, files: &[(&str, u64)]| RemoteDir {
            path: path.to_string(),
            files: files
                .iter()
                .map(|(name, size)| RemoteFile {
                    path: format!("{path}\\{name}"),
                    size: *size,
                    attributes: Vec::new(),
                })
                .collect(),
        };
        Library::from_dirs(
            "bob".into(),
            vec![
                dir("Other", &[("x.flac", 9)]),
                dir("Music", &[]),
                dir("Music\\Album", &[("01.mp3", 3)]),
                dir("Music\\Album\\CD2", &[("02.mp3", 4)]),
            ],
        )
    }

    #[test]
    fn library_files_keep_their_audio_attributes() {
        let library = Library::from_dirs(
            "bob".into(),
            vec![RemoteDir {
                path: "Music".into(),
                files: vec![RemoteFile {
                    path: "Music\\a.FLAC".into(),
                    size: 7,
                    attributes: vec![(1, 225), (4, 44_100), (5, 16)],
                }],
            }],
        );
        let file = &library.folders[0].files[0];
        assert_eq!((file.name.as_str(), file.ext.as_str()), ("a.FLAC", "flac"));
        assert_eq!(file.duration, Some(225));
        assert_eq!((file.sample_rate, file.bit_depth), (Some(44_100), Some(16)));
        assert_eq!(file.bitrate, None);
    }

    #[test]
    fn library_tree_hides_children_of_closed_folders_case_insensitively() {
        let lib = library();
        assert_eq!(lib.files, 3);
        let mut open = HashSet::new();
        assert_eq!(lib.visible_folders("", &open), vec![0, 3]);
        open.insert("music".to_string());
        assert_eq!(lib.visible_folders("", &open), vec![0, 1, 3]);
        open.insert("music\\album".to_string());
        assert_eq!(lib.visible_folders("", &open), vec![0, 1, 2, 3]);
        assert!(lib.has_children(0) && lib.has_children(1) && !lib.has_children(2));
    }

    #[test]
    fn library_depth_counts_only_present_ancestors() {
        let lib = library_of(&[
            ("C:\\Users\\Alice\\Music", &[]),
            ("C:\\Users\\Alice\\Music\\Album", &["01.mp3"]),
        ]);
        assert_eq!(lib.depth(0), 0);
        assert_eq!(lib.depth(1), 1);
    }

    #[test]
    fn library_filter_searches_folders_and_file_names() {
        let lib = library();
        assert_eq!(lib.visible_folders("flac", &HashSet::new()), vec![3]);
        assert_eq!(lib.visible_folders("album", &HashSet::new()), vec![1, 2]);
    }

    #[test]
    fn subtree_collects_nested_files_case_insensitively() {
        let lib = library();
        let names: Vec<&str> = lib
            .subtree("music\\ALBUM")
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert_eq!(
            names,
            vec!["Music\\Album\\01.mp3", "Music\\Album\\CD2\\02.mp3"]
        );
        assert!(lib.subtree("Mus").is_empty());
    }

    fn library_of(folders: &[(&str, &[&str])]) -> Library {
        let dirs = folders
            .iter()
            .map(|(path, files)| RemoteDir {
                path: path.to_string(),
                files: files
                    .iter()
                    .map(|name| risuko_engine::engine::slsk::RemoteFile {
                        path: format!("{path}\\{name}"),
                        size: 1,
                        attributes: Vec::new(),
                    })
                    .collect(),
            })
            .collect();
        Library::from_dirs("bob".into(), dirs)
    }

    #[test]
    fn a_sibling_sorting_first_does_not_hide_the_children() {
        let library = library_of(&[("Music", &[]), ("Music!", &[]), ("Music\\Album", &[])]);
        assert!(library.has_children(0));
        assert!(!library.has_children(1));
    }

    #[test]
    fn a_folder_matching_the_filter_keeps_its_files() {
        let library = library_of(&[("Album", &["01.mp3", "cover.jpg"])]);
        assert_eq!(library.matching_files(0, "album"), [0, 1]);
        assert_eq!(library.matching_files(0, "cover"), [1]);
    }
}
