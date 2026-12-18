use std::fs::File;
use std::io;
use std::path::Path;

#[cfg(not(target_os = "macos"))]
pub fn sync_all(file: &File) -> io::Result<()> {
    file.sync_all()
}

#[cfg(not(target_os = "macos"))]
pub fn sync_data(file: &File) -> io::Result<()> {
    file.sync_data()
}

#[cfg(target_os = "macos")]
pub fn sync_all(file: &File) -> io::Result<()> {
    macos::sync_all(file)
}

#[cfg(target_os = "macos")]
pub fn sync_data(file: &File) -> io::Result<()> {
    macos::sync_all(file)
}

// Keeps a file's data ahead of its rename. On macOS the full flush follows within SETTLE_TIME,
// because it stalls every write on the volume while it runs
#[cfg(target_os = "macos")]
pub fn order(file: &File) -> io::Result<()> {
    if macos::barrier(file).is_ok() && macos::settle_later(file).is_ok() {
        return Ok(());
    }
    sync_all(file)
}

#[cfg(not(target_os = "macos"))]
pub fn order(file: &File) -> io::Result<()> {
    file.sync_all()
}

#[cfg(target_os = "macos")]
pub fn settle() -> io::Result<()> {
    macos::settle(|_| true)
}

#[cfg(not(target_os = "macos"))]
pub fn settle() -> io::Result<()> {
    Ok(())
}

pub struct FailedFlush {
    pub device: u64,
    pub error: String,
}

#[cfg(unix)]
pub fn device_of(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    path.metadata().ok().map(|found| found.dev())
}

#[cfg(not(unix))]
pub fn device_of(_path: &Path) -> Option<u64> {
    None
}

// A barrier only orders writes on one device, so a record kept elsewhere has to wait for the rest
#[cfg(target_os = "macos")]
pub fn settle_other_devices(record: &Path) -> Vec<FailedFlush> {
    let own = record.parent().and_then(device_of);
    let _ = macos::settle(|device| Some(device) != own);
    macos::take_failed()
}

#[cfg(not(target_os = "macos"))]
pub fn settle_other_devices(_record: &Path) -> Vec<FailedFlush> {
    Vec::new()
}

fn open_parent(path: &Path) -> Option<File> {
    let parent = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    File::open(parent.unwrap_or(Path::new("."))).ok()
}

pub fn sync_parent(path: &Path) {
    if let Some(directory) = open_parent(path) {
        let _ = sync_all(&directory);
    }
}

// The flush `order` promised may be over before the rename, so the folder asks for one of its own
#[cfg(target_os = "macos")]
pub fn order_parent(path: &Path) {
    let waiting =
        open_parent(path).is_some_and(|directory| macos::settle_later(&directory).is_ok());
    if !waiting {
        sync_parent(path);
    }
}

#[cfg(not(target_os = "macos"))]
pub fn order_parent(path: &Path) {
    sync_parent(path);
}

#[cfg(any(target_os = "macos", test))]
mod group {
    use std::io;
    use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

    #[derive(Default)]
    struct Rounds {
        started: u64,
        finished: u64,
        last_ok: u64,
        running: bool,
        #[cfg(test)]
        waiting: usize,
    }

    #[derive(Default)]
    pub struct FlushGroup {
        rounds: Mutex<Rounds>,
        done: Condvar,
    }

    impl FlushGroup {
        fn lock(&self) -> MutexGuard<'_, Rounds> {
            self.rounds.lock().unwrap_or_else(PoisonError::into_inner)
        }

        // Only a flush that starts after the caller's writes reached the drive covers them
        pub fn join(&self, flush: impl Fn() -> io::Result<()>) -> io::Result<()> {
            let mut rounds = self.lock();
            let needed = rounds.started + 1;
            loop {
                if rounds.last_ok >= needed {
                    return Ok(());
                }
                if rounds.finished >= needed {
                    drop(rounds);
                    return flush();
                }
                if !rounds.running {
                    break;
                }
                #[cfg(test)]
                {
                    rounds.waiting += 1;
                }
                rounds = self
                    .done
                    .wait(rounds)
                    .unwrap_or_else(PoisonError::into_inner);
                #[cfg(test)]
                {
                    rounds.waiting -= 1;
                }
            }
            rounds.running = true;
            rounds.started += 1;
            let round = rounds.started;
            drop(rounds);
            let result = flush();
            let mut rounds = self.lock();
            rounds.running = false;
            rounds.finished = round;
            if result.is_ok() {
                rounds.last_ok = round;
            }
            drop(rounds);
            self.done.notify_all();
            result
        }

        #[cfg(test)]
        pub fn waiting(&self) -> usize {
            self.lock().waiting
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::collections::HashMap;
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
    use std::time::Duration;

    use super::group::FlushGroup;
    use super::FailedFlush;

    const SETTLE_TIME: Duration = Duration::from_millis(500);

    fn group_for(device: u64) -> Arc<FlushGroup> {
        static GROUPS: OnceLock<Mutex<HashMap<u64, Arc<FlushGroup>>>> = OnceLock::new();
        GROUPS
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(device)
            .or_default()
            .clone()
    }

    struct Unsettled {
        file: Arc<File>,
        mark: u64,
    }

    #[derive(Default)]
    struct Pending {
        devices: Option<HashMap<u64, Unsettled>>,
        failed: Vec<FailedFlush>,
        marks: u64,
        settler: bool,
    }

    static PENDING: Mutex<Pending> = Mutex::new(Pending {
        devices: None,
        failed: Vec::new(),
        marks: 0,
        settler: false,
    });

    fn pending() -> MutexGuard<'static, Pending> {
        PENDING.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn settle_later(file: &File) -> io::Result<()> {
        let device = file.metadata()?.dev();
        let file = Arc::new(file.try_clone()?);
        let mut pending = pending();
        if !pending.settler {
            std::thread::Builder::new()
                .name("risuko-settle".into())
                .spawn(run_settler)?;
            pending.settler = true;
        }
        pending.marks += 1;
        let mark = pending.marks;
        pending
            .devices
            .get_or_insert_default()
            .insert(device, Unsettled { file, mark });
        Ok(())
    }

    fn run_settler() {
        loop {
            std::thread::sleep(SETTLE_TIME);
            if let Err(error) = settle(|_| true) {
                tracing::error!("Failed to flush finished downloads: {error}");
            }
            let mut pending = pending();
            if pending.devices.as_ref().is_none_or(HashMap::is_empty) {
                pending.settler = false;
                return;
            }
        }
    }

    pub fn settle(wanted: impl Fn(u64) -> bool) -> io::Result<()> {
        let files: Vec<_> = pending()
            .devices
            .iter()
            .flatten()
            .filter(|(device, _)| wanted(**device))
            .map(|(device, unsettled)| (*device, unsettled.mark, unsettled.file.clone()))
            .collect();
        let mut settled = Ok(());
        for (device, mark, file) in files {
            if let Err(error) = sync_all(&file) {
                // Kept on the list, a file that cannot be flushed would fail every later call
                forget(device, mark, &error);
                settled = settled.and(Err(error));
            }
        }
        settled
    }

    fn forget(device: u64, mark: u64, error: &io::Error) {
        let mut pending = pending();
        if let Some(devices) = &mut pending.devices {
            devices.retain(|key, unsettled| *key != device || unsettled.mark != mark);
        }
        if pending.failed.iter().all(|failed| failed.device != device) {
            let error = error.to_string();
            pending.failed.push(FailedFlush { device, error });
        }
    }

    pub fn take_failed() -> Vec<FailedFlush> {
        std::mem::take(&mut pending().failed)
    }

    fn fsync(file: &File) -> io::Result<()> {
        loop {
            // SAFETY: the descriptor stays open for as long as `file` is borrowed
            if unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    pub fn barrier(file: &File) -> io::Result<()> {
        // SAFETY: the descriptor stays open for as long as `file` is borrowed
        match unsafe { libc::fcntl(file.as_raw_fd(), libc::F_BARRIERFSYNC) } {
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        }
    }

    #[cfg(test)]
    pub fn unsettled() -> usize {
        pending().devices.as_ref().map_or(0, HashMap::len)
    }

    #[cfg(test)]
    pub fn marks() -> u64 {
        pending().marks
    }

    pub fn sync_all(file: &File) -> io::Result<()> {
        let device = file.metadata()?.dev();
        let covered = pending().marks;
        fsync(file)?;
        group_for(device).join(|| file.sync_all())?;
        if let Some(devices) = &mut pending().devices {
            devices.retain(|key, unsettled| *key != device || unsettled.mark > covered);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::group::FlushGroup;
    use std::io;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    #[test]
    fn waiting_files_share_the_next_flush() {
        let group = Arc::new(FlushGroup::default());
        let flushes = Arc::new(AtomicUsize::new(0));
        let (started, running) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let first = {
            let (group, flushes) = (group.clone(), flushes.clone());
            std::thread::spawn(move || {
                group
                    .join(|| {
                        flushes.fetch_add(1, Ordering::SeqCst);
                        started.send(()).unwrap();
                        released.recv().unwrap();
                        Ok(())
                    })
                    .unwrap();
            })
        };
        running.recv().unwrap();
        let waiters: Vec<_> = (0..7)
            .map(|_| {
                let (group, flushes) = (group.clone(), flushes.clone());
                std::thread::spawn(move || {
                    group
                        .join(|| {
                            flushes.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        })
                        .unwrap();
                })
            })
            .collect();
        while group.waiting() < 7 {
            std::thread::yield_now();
        }
        release.send(()).unwrap();
        first.join().unwrap();
        for waiter in waiters {
            waiter.join().unwrap();
        }
        assert_eq!(flushes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_flush_already_running_does_not_cover_a_later_file() {
        let group = Arc::new(FlushGroup::default());
        let flushes = Arc::new(AtomicUsize::new(0));
        let running = Arc::new(Barrier::new(2));
        let first = {
            let (group, flushes, running) = (group.clone(), flushes.clone(), running.clone());
            std::thread::spawn(move || {
                group
                    .join(|| {
                        running.wait();
                        std::thread::sleep(Duration::from_millis(50));
                        flushes.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .unwrap();
            })
        };
        running.wait();
        group
            .join(|| {
                flushes.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .unwrap();
        assert_eq!(flushes.load(Ordering::SeqCst), 2);
        first.join().unwrap();
    }

    #[test]
    fn a_failed_shared_flush_is_never_reported_as_success() {
        let group = Arc::new(FlushGroup::default());
        let gate = Arc::new(Barrier::new(4));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let (group, gate) = (group.clone(), gate.clone());
                std::thread::spawn(move || {
                    gate.wait();
                    group.join(|| {
                        std::thread::sleep(Duration::from_millis(20));
                        Err(io::Error::other("disk gone"))
                    })
                })
            })
            .collect();
        for thread in threads {
            assert!(thread.join().unwrap().is_err());
        }
    }

    static PENDING_LIST: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[cfg(target_os = "macos")]
    #[test]
    fn a_flush_that_failed_is_reported_once_and_not_tried_again() {
        let _alone = PENDING_LIST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (socket, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let unflushable = std::fs::File::from(std::os::fd::OwnedFd::from(socket));
        // A settler left by another test may take the first failure
        let reported = (0..2).any(|_| {
            super::macos::settle_later(&unflushable).unwrap();
            super::settle().is_err()
        });
        assert!(reported, "the failed flush was never reported");
        assert_eq!(super::macos::unsettled(), 0);
        super::settle().unwrap();
        let failed = super::settle_other_devices(std::path::Path::new("/"));
        assert!(
            !failed.is_empty(),
            "the failure was not kept for the session"
        );
        assert!(super::settle_other_devices(std::path::Path::new("/")).is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_rename_asks_for_a_flush_of_its_own() {
        let _alone = PENDING_LIST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!("risuko-rename-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (from, to) = (dir.join("a.tmp"), dir.join("a"));
        std::fs::write(&from, b"new").unwrap();
        super::order(&std::fs::File::open(&from).unwrap()).unwrap();
        super::settle().unwrap();
        std::fs::rename(&from, &to).unwrap();
        let asked = super::macos::marks();
        super::order_parent(&to);
        assert_eq!(super::macos::marks(), asked + 1);
        super::settle().unwrap();
        assert_eq!(super::macos::unsettled(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_ordered_file_stays_on_the_list_until_a_full_flush() {
        let _alone = PENDING_LIST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!("risuko-order-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (from, to) = (dir.join("a.tmp"), dir.join("a"));
        let mut file = std::fs::File::create(&from).unwrap();
        io::Write::write_all(&mut file, b"new").unwrap();
        super::order(&file).unwrap();
        drop(file);
        std::fs::rename(&from, &to).unwrap();
        assert!(super::settle_other_devices(&to).is_empty());
        super::settle().unwrap();
        #[cfg(target_os = "macos")]
        assert_eq!(super::macos::unsettled(), 0);
        assert_eq!(std::fs::read(&to).unwrap(), b"new");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sync_all_flushes_a_real_file() {
        let path = std::env::temp_dir().join(format!("risuko-flush-{}", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        super::sync_all(&file).unwrap();
        std::fs::remove_file(&path).unwrap();
    }
}
