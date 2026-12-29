use std::collections::HashMap;
use std::ops::Range;

use risuko_core::slsk_view::SearchHit;

use super::model::{parent_folder, Audio, File, Format};

const OPEN_USERS: usize = 25;
const OPEN_FOLDERS: usize = 3;

pub const BITRATE_STEPS: [u32; 5] = [0, 128, 192, 256, 320];

#[derive(Debug, Clone, Default)]
pub struct Filters {
    formats: u8,
    pub min_bitrate: u32,
    pub free_slot_only: bool,
}

impl Filters {
    pub fn has(&self, format: Format) -> bool {
        self.formats & (1 << format as u8) != 0
    }

    pub fn toggle(&mut self, format: Format) {
        self.formats ^= 1 << format as u8;
    }

    pub fn next_bitrate(&mut self) {
        let at = BITRATE_STEPS
            .iter()
            .position(|step| *step == self.min_bitrate);
        self.min_bitrate = BITRATE_STEPS[at.map_or(0, |at| (at + 1) % BITRATE_STEPS.len())];
    }

    pub fn is_active(&self) -> bool {
        self.formats != 0 || self.min_bitrate > 0 || self.free_slot_only
    }

    fn accepts(&self, file: &File) -> bool {
        let is_format = self.formats == 0 || self.has(file.format);
        let is_good = self.min_bitrate == 0
            || file
                .audio
                .bitrate
                .is_some_and(|rate| rate >= self.min_bitrate);
        is_format && is_good
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SortKey {
    #[default]
    Speed,
    Queue,
    Files,
    Name,
}

impl SortKey {
    pub const ALL: [SortKey; 4] = [
        SortKey::Speed,
        SortKey::Queue,
        SortKey::Files,
        SortKey::Name,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SortKey::Speed => "app.soulseek-sort-speed",
            SortKey::Queue => "app.soulseek-sort-queue",
            SortKey::Files => "app.soulseek-sort-files",
            SortKey::Name => "app.soulseek-sort-name",
        }
    }

    pub fn starts_ascending(self) -> bool {
        matches!(self, SortKey::Queue | SortKey::Name)
    }
}

#[derive(Debug)]
pub struct Folder {
    pub path: String,
    key: String,
    pub is_open: bool,
    files: Vec<usize>,
}

#[derive(Debug)]
pub struct User {
    pub name: String,
    key: String,
    pub slot_free: bool,
    pub speed: u32,
    pub queue: u32,
    pub is_open: bool,
    pub folders: Vec<Folder>,
    order: Vec<usize>,
    by_path: HashMap<String, usize>,
}

#[derive(Debug, Default)]
pub struct Results {
    pub files: Vec<File>,
    pub users: Vec<User>,
    by_name: HashMap<String, usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    User {
        user: usize,
        files: Range<usize>,
    },
    Folder {
        user: usize,
        folder: usize,
        files: Range<usize>,
    },
    File {
        user: usize,
        id: usize,
    },
}

impl Row {
    fn key(&self) -> (usize, Option<usize>, Option<usize>) {
        match *self {
            Row::User { user, .. } => (user, None, None),
            Row::Folder { user, folder, .. } => (user, Some(folder), None),
            Row::File { user, id } => (user, None, Some(id)),
        }
    }

    pub fn is_same(&self, other: &Row) -> bool {
        self.key() == other.key()
    }
}

#[derive(Debug, Default)]
pub struct Listing {
    pub rows: Vec<Row>,
    pub shown: Vec<usize>,
    pub users: Vec<(usize, Range<usize>)>,
}

impl Results {
    pub fn add(&mut self, hits: Vec<SearchHit>) {
        let mut touched = Vec::new();
        for hit in hits {
            let user = self.user_of(hit.username);
            let entry = &mut self.users[user];
            entry.slot_free |= hit.slot_free;
            entry.speed = entry.speed.max(hit.upload_speed);
            entry.queue = hit.queue_length;
            let is_first = entry.folders.is_empty();
            for found in hit.files {
                let audio = Audio {
                    bitrate: found.bitrate,
                    duration: found.duration,
                    sample_rate: found.sample_rate,
                    bit_depth: found.bit_depth,
                };
                let folder = entry.folder_of(parent_folder(&found.path));
                entry.folders[folder].files.push(self.files.len());
                self.files.push(File::new(found.path, found.size, audio));
                touched.push((user, folder));
            }
            if is_first && user < OPEN_USERS && entry.folders.len() <= OPEN_FOLDERS {
                entry.folders.iter_mut().for_each(|f| f.is_open = true);
            }
        }
        touched.sort_unstable();
        touched.dedup();
        for (user, folder) in touched {
            let files = &self.files;
            self.users[user].folders[folder]
                .files
                .sort_by(|a, b| files[*a].key.cmp(&files[*b].key));
        }
    }

    fn user_of(&mut self, name: String) -> usize {
        if let Some(at) = self.by_name.get(&name) {
            return *at;
        }
        let at = self.users.len();
        self.by_name.insert(name.clone(), at);
        self.users.push(User {
            key: name.to_lowercase(),
            name,
            slot_free: false,
            speed: 0,
            queue: 0,
            is_open: at < OPEN_USERS,
            folders: Vec::new(),
            order: Vec::new(),
            by_path: HashMap::new(),
        });
        at
    }

    pub fn open_all(&mut self, is_open: bool) {
        for user in &mut self.users {
            user.is_open = is_open;
            user.folders.iter_mut().for_each(|f| f.is_open = is_open);
        }
    }

    pub fn listing(&self, filters: &Filters, sort: SortKey, is_ascending: bool) -> Listing {
        let counts: Vec<usize> = self
            .users
            .iter()
            .map(|user| self.count(user, filters))
            .collect();
        let mut order: Vec<usize> = (0..self.users.len()).filter(|at| counts[*at] > 0).collect();
        order.sort_by(|a, b| {
            let (x, y) = (&self.users[*a], &self.users[*b]);
            let ordering = match sort {
                SortKey::Speed => x.speed.cmp(&y.speed),
                SortKey::Queue => (!x.slot_free, x.queue).cmp(&(!y.slot_free, y.queue)),
                SortKey::Files => counts[*a].cmp(&counts[*b]),
                SortKey::Name => x.key.cmp(&y.key),
            };
            let ordering = if is_ascending {
                ordering
            } else {
                ordering.reverse()
            };
            ordering.then_with(|| x.name.cmp(&y.name))
        });
        let mut listing = Listing::default();
        for user in order {
            self.list_user(user, filters, &mut listing);
        }
        listing
    }

    fn count(&self, user: &User, filters: &Filters) -> usize {
        if filters.free_slot_only && !user.slot_free {
            return 0;
        }
        let files = user.folders.iter().flat_map(|folder| &folder.files);
        files
            .filter(|id| filters.accepts(&self.files[**id]))
            .count()
    }

    fn list_user(&self, at: usize, filters: &Filters, listing: &mut Listing) {
        let user = &self.users[at];
        let first = listing.shown.len();
        let header = listing.rows.len();
        listing.rows.push(Row::User {
            user: at,
            files: first..first,
        });
        for &folder in &user.order {
            let entry = &user.folders[folder];
            let start = listing.shown.len();
            let files = entry.files.iter().copied();
            listing
                .shown
                .extend(files.filter(|id| filters.accepts(&self.files[*id])));
            let range = start..listing.shown.len();
            if range.is_empty() || !user.is_open {
                continue;
            }
            listing.rows.push(Row::Folder {
                user: at,
                folder,
                files: range.clone(),
            });
            if entry.is_open {
                let files = listing.shown[range].iter();
                listing
                    .rows
                    .extend(files.map(|&id| Row::File { user: at, id }));
            }
        }
        let range = first..listing.shown.len();
        listing.rows[header] = Row::User {
            user: at,
            files: range.clone(),
        };
        listing.users.push((at, range));
    }
}

impl User {
    fn folder_of(&mut self, path: &str) -> usize {
        if let Some(at) = self.by_path.get(path) {
            return *at;
        }
        let at = self.folders.len();
        let key = path.to_lowercase();
        let place = self
            .order
            .partition_point(|other| self.folders[*other].key <= key);
        self.order.insert(place, at);
        self.by_path.insert(path.to_string(), at);
        self.folders.push(Folder {
            path: path.to_string(),
            key,
            is_open: false,
            files: Vec::new(),
        });
        at
    }
}

#[cfg(test)]
mod tests;
