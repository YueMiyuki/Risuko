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
