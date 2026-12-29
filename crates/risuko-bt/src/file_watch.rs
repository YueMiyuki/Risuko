use std::collections::HashMap;
use std::fs::{File, Metadata};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::num::NonZeroU64;
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime};

use risuko_util::sync::Mutex;

// A network share may write out everything it holds back when it is asked for a date
const SLOW_LOOK: Duration = Duration::from_micros(50);
const FIRST_LOOKS: u32 = 32;
// FAT rounds dates to two seconds
const ROUNDING: Duration = Duration::from_secs(2);

static NEXT_WATCH: AtomicUsize = AtomicUsize::new(0);
// Two files that are one on the disk hide each other's changes, so neither is trusted
static WRITERS: LazyLock<Mutex<HashMap<NonZeroU64, WriterEntry>>> = LazyLock::new(Mutex::default);

struct WriterEntry {
    writer: Writer,
    active: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Writer {
    Only { watch: usize, file: usize },
    Several,
}

#[derive(Clone, Copy, Default)]
struct Watched {
    identity: Option<NonZeroU64>,
    place: Option<NonZeroU64>,
    date: Option<SystemTime>,
    // The date may still move to one in this range
    late: Option<(SystemTime, SystemTime)>,
    began: Option<SystemTime>,
    settled: bool,
    changed: bool,
    writes: u32,
    writing: u32,
}

impl Watched {
    fn has_date(&self, date: SystemTime) -> bool {
        let is_ours = |(earliest, latest)| (earliest..=latest).contains(&date);
        self.date == Some(date) || self.late.is_some_and(is_ours)
    }

    fn settle(
        &mut self,
        identity: Option<NonZeroU64>,
        date: SystemTime,
        lateness: Option<Duration>,
    ) {
        self.settled = true;
        self.identity = identity;
        self.date = Some(date);
        self.late = lateness
            .zip(self.began)
            .map(|(lateness, began)| (began - ROUNDING, SystemTime::now() + lateness));
    }
}

pub(crate) struct WatchedFile {
    file: File,
    idx: usize,
    lateness: Option<Duration>,
    watch: Arc<FileWatch>,
    dirty_since_flush: AtomicBool,
}

impl WatchedFile {
    pub(crate) fn new(file: File, idx: usize, watch: &Arc<FileWatch>) -> Self {
        let opened = Self {
            idx,
            lateness: lateness_on(&file),
            watch: Arc::clone(watch),
            file,
            dirty_since_flush: AtomicBool::new(false),
        };
        opened.look();
        opened
    }

    fn look(&self) {
        self.watch.look_at(self.idx, &self.file, self.lateness);
    }

    pub(crate) fn write<T>(&self, write: impl FnOnce(&File) -> T) -> T {
        self.dirty_since_flush.store(true, Ordering::Release);
        self.watch.write_starts(self);
        let result = write(&self.file);
        self.watch.write_ended(self);
        result
    }

    pub(crate) fn flush(&self) -> io::Result<()> {
        let was_dirty = self.dirty_since_flush.swap(false, Ordering::AcqRel);
        let flush = || risuko_util::sync_data(&self.file);
        let result = self.watch.redated_by(self, true, flush);
        if result.is_err() {
            if was_dirty {
                self.dirty_since_flush.store(true, Ordering::Release);
            }
            self.watch.distrust(self.idx);
        }
        result
    }

    pub(crate) fn needs_drop_io(&self) -> bool {
        cfg!(windows) && self.dirty_since_flush.load(Ordering::Acquire)
    }
}

impl Deref for WatchedFile {
    type Target = File;

    fn deref(&self) -> &File {
        &self.file
    }
}

impl Drop for WatchedFile {
    fn drop(&mut self) {
        if cfg!(windows) && *self.dirty_since_flush.get_mut() {
            self.watch.redated_by(self, false, || ());
        }
    }
}

pub(crate) struct FileWatch {
    id: usize,
    files: Mutex<Vec<Watched>>,
    looks: AtomicU32,
    slow_looks: AtomicU32,
}

impl FileWatch {
    pub(crate) fn new(files: usize) -> Self {
        Self {
            id: NEXT_WATCH.fetch_add(1, Ordering::Relaxed),
            files: Mutex::new(vec![Watched::default(); files]),
            looks: AtomicU32::new(0),
            slow_looks: AtomicU32::new(0),
        }
    }

    pub(crate) fn restart(&self, files: usize) {
        let before = std::mem::replace(&mut *self.files.lock(), vec![Watched::default(); files]);
        self.release_all(&before);
    }

    pub(crate) fn is_active(&self) -> bool {
        !self.files.lock().is_empty()
    }

    pub(crate) fn found(&self, idx: usize, meta: &Metadata) {
        self.note(idx, &Watched::default(), Some(meta), None);
    }

    pub(crate) fn distrust(&self, idx: usize) {
        if let Some(watched) = self.files.lock().get_mut(idx) {
            watched.changed = true;
        }
    }

    pub(crate) fn moves_from(&self, idx: usize, part: Option<&File>) {
        if let Some(part) = part {
            self.look_at(idx, part, None);
        }
        let mut files = self.files.lock();
        if let Some(watched) = files.get_mut(idx) {
            let before = std::mem::take(watched);
            watched.changed = before.changed || (part.is_none() && before.identity.is_some());
            self.release(&before);
        }
    }

    pub(crate) fn is_unchanged(&self, idx: usize, meta: &Metadata) -> bool {
        self.get(idx).is_some_and(|watched| {
            watched.settled
                && !watched.changed
                && is_same_file(watched.identity, identity_of(meta))
                && meta.modified().is_ok_and(|date| watched.has_date(date))
                && (watched.writes == 0 || self.is_only_writer(idx, &watched))
        })
    }

    fn get(&self, idx: usize) -> Option<Watched> {
        self.files.lock().get(idx).copied()
    }

    fn look_at(&self, idx: usize, file: &File, lateness: Option<Duration>) {
        // Read before the file is, so a write that starts in between does not look like a change
        if let Some(before) = self.get(idx) {
            let asked = Instant::now();
            let meta = file.metadata().ok();
            self.looks.fetch_add(1, Ordering::Relaxed);
            if asked.elapsed() >= SLOW_LOOK {
                self.slow_looks.fetch_add(1, Ordering::Relaxed);
            }
            self.note(idx, &before, meta.as_ref(), lateness);
        }
    }

    fn answers_slowly(&self) -> bool {
        let looks = self.looks.load(Ordering::Relaxed);
        looks >= FIRST_LOOKS && self.slow_looks.load(Ordering::Relaxed) >= looks / 4
    }

    fn note(
        &self,
        idx: usize,
        before: &Watched,
        meta: Option<&Metadata>,
        lateness: Option<Duration>,
    ) {
        let mut files = self.files.lock();
        let Some(watched) = files.get_mut(idx) else {
            return;
        };
        let Some((meta, date)) = meta.and_then(|meta| Some((meta, meta.modified().ok()?))) else {
            watched.changed = true;
            return;
        };
        let identity = identity_of(meta);
        watched.changed |= !is_same_file(before.identity, identity);
        if before.writing > 0 || before.writes != watched.writes {
            return;
        }
        if watched.settled {
            watched.changed |= !watched.has_date(date);
            watched.identity = identity;
        } else {
            watched.settle(identity, date, lateness);
        }
    }

    fn write_starts(&self, opened: &WatchedFile) {
        let Some(before) = self.get(opened.idx) else {
            return;
        };
        let now = SystemTime::now();
        let is_slow = self.answers_slowly();
        if before.writing == 0 && !before.changed && !is_slow {
            opened.look();
        }
        if let Some(watched) = self.files.lock().get_mut(opened.idx) {
            if watched.writing == 0 {
                watched.began = Some(now);
            }
            watched.changed |= is_slow;
            watched.settled = false;
            watched.writes = watched.writes.saturating_add(1);
            watched.writing += 1;
        }
    }

    fn write_ended(&self, opened: &WatchedFile) {
        let looks = self
            .files
            .lock()
            .get_mut(opened.idx)
            .is_some_and(|watched| {
                // Nothing in progress means that this one started before the last restart
                watched.changed |= watched.writing == 0;
                watched.writing = watched.writing.saturating_sub(1);
                watched.writing == 0 && !watched.changed
            });
        if looks {
            opened.look();
            self.claim(opened.idx, &opened.file);
        }
    }

    // A flush or close moves the date where writes are dated late, and that hides earlier changes
    fn redated_by<T>(&self, opened: &WatchedFile, flushed: bool, work: impl FnOnce() -> T) -> T {
        let now = SystemTime::now();
        // Elsewhere what we wrote is written out by then, and a flush dates the writes of others
        let is_ours = |(_, latest)| cfg!(windows) || now <= latest;
        let before = self.get(opened.idx);
        let Some(before) = before.filter(|watched| watched.late.is_some_and(is_ours)) else {
            return work();
        };
        opened.look();
        let result = work();
        let mut files = self.files.lock();
        let Some(watched) = files.get_mut(opened.idx) else {
            return result;
        };
        if cfg!(windows) && !flushed {
            let now = SystemTime::now() + ROUNDING;
            watched.late = watched.late.map(|(from, to)| (from, to.max(now)));
        } else if before.writing + watched.writing == 0 && watched.writes == before.writes {
            // All of it is written out, so the date moves no more
            watched.began = None;
            watched.settled = false;
            drop(files);
            opened.look();
        }
        result
    }

    fn as_writer(&self, file: usize) -> Writer {
        let watch = self.id;
        Writer::Only { watch, file }
    }

    fn is_only_writer(&self, idx: usize, watched: &Watched) -> bool {
        let writers = WRITERS.lock();
        watched
            .place
            .and_then(|place| writers.get(&place))
            .is_some_and(|entry| entry.writer == self.as_writer(idx))
    }

    fn claim(&self, idx: usize, file: &File) {
        if self.get(idx).is_none_or(|watched| watched.place.is_some()) {
            return;
        }
        let place = place_of(file);
        let mut files = self.files.lock();
        let Some(watched) = files.get_mut(idx).filter(|watched| watched.place.is_none()) else {
            return;
        };
        watched.place = place;
        if let Some(place) = place {
            let writer = self.as_writer(idx);
            let mut writers = WRITERS.lock();
            writers
                .entry(place)
                .and_modify(|entry| {
                    entry.active += 1;
                    if entry.writer != writer {
                        entry.writer = Writer::Several;
                    }
                })
                .or_insert(WriterEntry { writer, active: 1 });
        }
    }

    fn release(&self, watched: &Watched) {
        let Some(place) = watched.place else {
            return;
        };
        let mut writers = WRITERS.lock();
        if let std::collections::hash_map::Entry::Occupied(mut entry) = writers.entry(place) {
            entry.get_mut().active = entry.get().active.saturating_sub(1);
            if entry.get().active == 0 {
                entry.remove();
            }
        }
    }

    fn release_all(&self, files: &[Watched]) {
        for watched in files {
            self.release(watched);
        }
    }
}

impl Drop for FileWatch {
    fn drop(&mut self) {
        let files = std::mem::take(&mut *self.files.lock());
        self.release_all(&files);
    }
}

// Windows may keep the old date of a written file until it is flushed or closed
#[cfg(windows)]
fn lateness_on(_: &File) -> Option<Duration> {
    Some(ROUNDING)
}

// macOS dates a write to exFAT or FAT, some versions say lifs, when it writes the data out
#[cfg(target_vendor = "apple")]
fn lateness_on(file: &File) -> Option<Duration> {
    use std::os::fd::AsRawFd;
    // SAFETY: the descriptor is open, and all zeros is a valid value of this plain struct
    let drive = unsafe {
        let mut drive: libc::statfs = std::mem::zeroed();
        let read = libc::fstatfs(file.as_raw_fd(), &mut drive);
        (read == 0).then_some(drive)?
    };
    let kind = drive.f_fstypename.map(|letter| letter as u8);
    let is_late = ["exfat\0", "msdos\0", "lifs\0"]
        .iter()
        .any(|name| kind.starts_with(name.as_bytes()));
    // It does so every 30 seconds
    is_late.then_some(Duration::from_secs(60))
}

#[cfg(not(any(windows, target_vendor = "apple")))]
fn lateness_on(_: &File) -> Option<Duration> {
    None
}

fn hash_of(value: impl Hash) -> NonZeroU64 {
    let mut hash = DefaultHasher::new();
    value.hash(&mut hash);
    NonZeroU64::new(hash.finish()).unwrap_or(NonZeroU64::MIN)
}

fn is_same_file(known: Option<NonZeroU64>, now: Option<NonZeroU64>) -> bool {
    known.is_none() || known == now
}

fn identity_of(meta: &Metadata) -> Option<NonZeroU64> {
    if meta.len() == 0 {
        return None;
    }
    // macOS counts down from the highest number for exFAT and FAT files without a place on the disk
    #[cfg(unix)]
    let number = {
        use std::os::unix::fs::MetadataExt;
        (meta.ino() <= i64::MAX as u64).then(|| (meta.dev(), meta.ino()))?
    };
    #[cfg(windows)]
    let number = ();
    Some(hash_of((number, meta.created().ok())))
}

#[cfg(unix)]
fn place_of(file: &File) -> Option<NonZeroU64> {
    file.metadata().ok().and_then(|meta| identity_of(&meta))
}

#[cfg(windows)]
fn place_of(file: &File) -> Option<NonZeroU64> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    // SAFETY: the handle is open, and all zeros is a valid value of this plain struct
    let info = unsafe {
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        let read = GetFileInformationByHandle(file.as_raw_handle(), &mut info);
        (read != 0).then_some(info)?
    };
    let number = (info.nFileIndexHigh, info.nFileIndexLow);
    Some(hash_of((info.dwVolumeSerialNumber, number)))
}

#[cfg(test)]
mod tests;
