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
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::{Path, PathBuf};

    const HOUR: Duration = Duration::from_secs(3600);

    fn open(path: &Path) -> File {
        let mut opts = File::options();
        opts.read(true).write(true).create(true).truncate(false);
        opts.open(path).unwrap()
    }

    fn open_watched(watch: &Arc<FileWatch>, idx: usize, path: &Path) -> WatchedFile {
        WatchedFile::new(open(path), idx, watch)
    }

    fn write(file: &WatchedFile) {
        file.write(|mut file| file.write_all(b"ours")).unwrap();
    }

    fn write_to(watch: &Arc<FileWatch>, idx: usize, path: &Path) {
        write(&open_watched(watch, idx, path));
    }

    fn date(path: &Path) -> SystemTime {
        std::fs::metadata(path).unwrap().modified().unwrap()
    }

    fn set_date(path: &Path, date: SystemTime) {
        open(path).set_modified(date).unwrap();
    }

    fn trusts(watch: &FileWatch, idx: usize, path: &Path) -> bool {
        watch.is_unchanged(idx, &std::fs::metadata(path).unwrap())
    }

    // Made a day ago: on macOS a date before the creation would move that as well
    fn an_old_file() -> (tempfile::TempDir, PathBuf, Arc<FileWatch>) {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("f");
        std::fs::write(&path, b"old").unwrap();
        set_date(&path, SystemTime::now() - 24 * HOUR);
        (tmp, path, Arc::new(FileWatch::new(2)))
    }

    fn an_hour_passes(watch: &FileWatch, path: &Path) {
        let mut files = watch.files.lock();
        files[0].date = files[0].date.map(|date| date - HOUR);
        files[0].late = files[0].late.map(|(from, to)| (from - HOUR, to - HOUR));
        set_date(path, date(path) - HOUR);
    }

    fn write_undated(watch: &Arc<FileWatch>, path: &Path, is_late: bool) -> WatchedFile {
        let mut file = open_watched(watch, 0, path);
        file.lateness = is_late.then_some(Duration::from_secs(60));
        file.write(|_| ());
        file
    }

    #[test]
    fn our_own_writes_are_trusted_until_somebody_else_changes_the_file() {
        let (_tmp, path, watch) = an_old_file();
        write_to(&watch, 0, &path);
        write_to(&watch, 0, &path);
        let written = date(&path);
        for (date, expected) in [
            (written, true),
            (written + HOUR, false),
            (written - 48 * HOUR, false),
        ] {
            set_date(&path, date);
            assert_eq!(trusts(&watch, 0, &path), expected);
        }
    }

    #[test]
    fn a_later_write_of_ours_does_not_hide_a_change() {
        for edited in [false, true] {
            let (_tmp, path, watch) = an_old_file();
            write_to(&watch, 0, &path);
            an_hour_passes(&watch, &path);
            if edited {
                std::fs::write(&path, b"theirs").unwrap();
            }
            write_to(&watch, 0, &path);
            assert_eq!(trusts(&watch, 0, &path), !edited);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_change_between_two_writes_to_an_open_file_is_noticed() {
        for edited in [false, true] {
            let (_tmp, path, watch) = an_old_file();
            let file = open_watched(&watch, 0, &path);
            write(&file);
            // Coarse clocks give the next change the same date for some milliseconds
            std::thread::sleep(Duration::from_millis(50));
            if edited {
                std::fs::write(&path, b"theirs").unwrap();
            }
            write(&file);
            assert_eq!(trusts(&watch, 0, &path), !edited);
        }
    }

    #[test]
    fn a_late_date_is_ours_only_since_the_last_write() {
        for is_late in [false, true] {
            let (_tmp, path, watch) = an_old_file();
            let old = date(&path);
            write_undated(&watch, &path, is_late);
            let now = SystemTime::now();
            for (date, expected) in [
                (old, true),
                (now, is_late),
                (now - HOUR, false),
                (now + HOUR, false),
            ] {
                set_date(&path, date);
                assert_eq!(trusts(&watch, 0, &path), expected);
            }
        }
    }

    #[test]
    fn a_flush_moves_only_the_date_of_a_file_that_is_dated_late() {
        for (is_late, edited, expected) in [
            (true, false, true),
            (true, true, false),
            (false, false, false),
        ] {
            let (_tmp, path, watch) = an_old_file();
            let file = write_undated(&watch, &path, is_late);
            if edited {
                set_date(&path, SystemTime::now() - HOUR);
            }
            watch.redated_by(&file, true, || set_date(&path, SystemTime::now()));
            assert_eq!(trusts(&watch, 0, &path), expected);
            set_date(&path, SystemTime::now() + Duration::from_secs(5));
            assert!(!trusts(&watch, 0, &path));
        }
    }

    #[test]
    fn a_write_that_ends_during_a_flush_may_still_be_dated_later() {
        let (_tmp, path, watch) = an_old_file();
        let file = write_undated(&watch, &path, true);
        watch.write_starts(&file);
        watch.redated_by(&file, true, || watch.write_ended(&file));
        set_date(&path, SystemTime::now() + Duration::from_secs(5));
        assert!(trusts(&watch, 0, &path));
    }

    #[cfg(not(windows))]
    #[test]
    fn a_flush_long_after_our_last_write_dates_the_write_of_somebody_else() {
        let (_tmp, path, watch) = an_old_file();
        let file = write_undated(&watch, &path, true);
        let an_hour_ago = SystemTime::now() - HOUR;
        watch.files.lock()[0].late = Some((an_hour_ago, an_hour_ago));
        assert!(trusts(&watch, 0, &path));
        watch.redated_by(&file, true, || set_date(&path, SystemTime::now()));
        assert!(!trusts(&watch, 0, &path));
    }

    #[test]
    fn a_file_that_was_only_read_has_to_keep_its_exact_date() {
        let (_tmp, path, watch) = an_old_file();
        assert!(!trusts(&watch, 0, &path), "never opened");
        open_watched(&watch, 0, &path);
        assert!(trusts(&watch, 0, &path));
        let noted = date(&path);
        set_date(&path, noted + Duration::from_secs(1));
        assert!(!trusts(&watch, 0, &path));
        set_date(&path, noted);
        assert!(trusts(&watch, 0, &path));
        set_date(&path, noted + Duration::from_secs(1));
        open_watched(&watch, 0, &path);
        set_date(&path, noted);
        assert!(!trusts(&watch, 0, &path), "seen with another date");
    }

    #[test]
    fn a_file_that_vanished_and_was_made_again_is_not_trusted() {
        let (_tmp, path, watch) = an_old_file();
        write_to(&watch, 0, &path);
        std::fs::remove_file(&path).unwrap();
        write_to(&watch, 0, &path);
        assert!(!trusts(&watch, 0, &path));
    }

    #[cfg(unix)]
    #[test]
    fn another_file_with_the_same_size_and_date_is_not_trusted() {
        let (tmp, path, watch) = an_old_file();
        open_watched(&watch, 0, &path);
        let other = tmp.path().join("other");
        std::fs::write(&other, b"dlo").unwrap();
        set_date(&other, date(&path));
        std::fs::rename(&other, &path).unwrap();
        assert!(!trusts(&watch, 0, &path));
    }

    #[test]
    fn two_writers_of_one_file_trust_it_neither() {
        let (tmp, path, first) = an_old_file();
        let second = Arc::new(FileWatch::new(2));
        write_to(&first, 0, &path);
        assert!(trusts(&first, 0, &path));
        write_to(&second, 0, &path);
        assert!(!trusts(&first, 0, &path) && !trusts(&second, 0, &path));

        let (path, link) = (tmp.path().join("a"), tmp.path().join("b"));
        first.restart(2);
        write_to(&first, 0, &path);
        assert!(trusts(&first, 0, &path));
        std::fs::hard_link(&path, &link).unwrap();
        write_to(&first, 1, &link);
        assert!(!trusts(&first, 0, &path) && !trusts(&first, 1, &link));
    }

    #[test]
    fn a_new_file_with_the_number_of_a_deleted_one_is_trusted() {
        let (tmp, path, first) = an_old_file();
        write_to(&first, 0, &path);
        std::fs::remove_file(&path).unwrap();
        // Linux takes the date from a clock that can stand still for 10 ms
        std::thread::sleep(Duration::from_millis(30));
        let (path, second) = (tmp.path().join("new"), Arc::new(FileWatch::new(1)));
        write_to(&second, 0, &path);
        assert!(trusts(&second, 0, &path));
    }

    #[test]
    fn a_part_file_that_vanished_takes_the_trust_with_it() {
        for vanished in [false, true] {
            let (tmp, part, watch) = an_old_file();
            write_to(&watch, 0, &part);
            let copied = (!vanished).then(|| open(&part));
            watch.moves_from(0, copied.as_ref());
            let real = tmp.path().join("real");
            write_to(&watch, 0, &real);
            assert_eq!(trusts(&watch, 0, &real), !vanished);
        }
    }

    #[test]
    fn a_write_from_before_the_check_is_not_trusted() {
        let (_tmp, path, watch) = an_old_file();
        let file = open_watched(&watch, 0, &path);
        file.write(|_| watch.restart(2));
        assert!(!trusts(&watch, 0, &path));
        watch.restart(0);
        assert!(!trusts(&watch, 0, &path) && !watch.is_active());
        watch.restart(2);
        open_watched(&watch, 0, &path);
        assert!(trusts(&watch, 0, &path));
    }

    #[test]
    fn writes_to_a_drive_that_answers_slowly_are_not_trusted() {
        let (tmp, path, watch) = an_old_file();
        let unwritten = tmp.path().join("unwritten");
        std::fs::write(&unwritten, b"old").unwrap();
        open_watched(&watch, 1, &unwritten);
        for (looks, slow, expected) in [(31, 31, true), (32, 7, true), (32, 8, false)] {
            watch.restart(2);
            open_watched(&watch, 1, &unwritten);
            let file = open_watched(&watch, 0, &path);
            watch.looks.store(looks, Ordering::Relaxed);
            watch.slow_looks.store(slow, Ordering::Relaxed);
            write(&file);
            drop(file);
            assert_eq!(trusts(&watch, 0, &path), expected);
            assert!(trusts(&watch, 1, &unwritten));
        }
    }

    #[test]
    fn dropping_two_writers_clears_writer_several_for_a_later_watcher() {
        let (_tmp, path, first) = an_old_file();
        let second = Arc::new(FileWatch::new(1));
        write_to(&first, 0, &path);
        write_to(&first, 0, &path);
        write_to(&second, 0, &path);
        let place = first.files.lock()[0].place.unwrap();
        assert!(!trusts(&first, 0, &path));
        assert!(!trusts(&second, 0, &path));

        drop(first);
        assert!(!trusts(&second, 0, &path));
        assert!(WRITERS.lock().contains_key(&place));

        drop(second);
        assert!(!WRITERS.lock().contains_key(&place));

        let third = Arc::new(FileWatch::new(1));
        write_to(&third, 0, &path);
        assert!(trusts(&third, 0, &path));
        drop(third);
        assert!(!WRITERS.lock().contains_key(&place));
    }

    #[test]
    fn unwritten_and_flushed_handles_do_not_inspect_on_drop() {
        let (_tmp, path, watch) = an_old_file();
        let readonly = open_watched(&watch, 0, &path);
        assert!(!readonly.dirty_since_flush.load(Ordering::Acquire));
        watch.files.lock()[0].late = Some((
            SystemTime::now() - ROUNDING,
            SystemTime::now() + Duration::from_secs(60),
        ));
        let looks_before = watch.looks.load(Ordering::Relaxed);
        drop(readonly);
        assert_eq!(watch.looks.load(Ordering::Relaxed), looks_before);

        let writable = open_watched(&watch, 0, &path);
        write(&writable);
        assert!(writable.dirty_since_flush.load(Ordering::Acquire));
        writable.flush().unwrap();
        assert!(!writable.dirty_since_flush.load(Ordering::Acquire));
        assert!(watch.files.lock()[0].late.is_none());
        let looks_before = watch.looks.load(Ordering::Relaxed);
        drop(writable);
        assert_eq!(watch.looks.load(Ordering::Relaxed), looks_before);
    }
}
