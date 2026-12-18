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

// A barrier only orders writes on one device, so a record kept elsewhere has to wait for the rest
#[cfg(target_os = "macos")]
pub fn settle_other_devices(record: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let own = record
        .parent()
        .and_then(|dir| dir.metadata().ok())
        .map(|dir| dir.dev());
    macos::settle(|device| Some(device) != own)
}

#[cfg(not(target_os = "macos"))]
pub fn settle_other_devices(_record: &Path) -> io::Result<()> {
    Ok(())
}

pub fn sync_parent(path: &Path) {
    let parent = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    if let Ok(directory) = File::open(parent.unwrap_or(Path::new("."))) {
        let _ = sync_all(&directory);
    }
}

// The flush `order` promised on macOS covers the folder as well
pub fn order_parent(path: &Path) {
    if !cfg!(target_os = "macos") {
        sync_parent(path);
    }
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
                rounds = self
                    .done
                    .wait(rounds)
                    .unwrap_or_else(PoisonError::into_inner);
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
        marks: u64,
        settler: bool,
    }

    static PENDING: Mutex<Pending> = Mutex::new(Pending {
        devices: None,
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
            let settled = settle(|_| true);
            let mut pending = pending();
            if settled.is_err() || pending.devices.as_ref().is_none_or(HashMap::is_empty) {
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
            .map(|(_, unsettled)| unsettled.file.clone())
            .collect();
        files.iter().try_for_each(|file| sync_all(file))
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
        let gate = Arc::new(Barrier::new(8));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let (group, flushes, gate) = (group.clone(), flushes.clone(), gate.clone());
                std::thread::spawn(move || {
                    gate.wait();
                    group
                        .join(|| {
                            flushes.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(50));
                            Ok(())
                        })
                        .unwrap();
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let flushes = flushes.load(Ordering::SeqCst);
        assert!((1..=3).contains(&flushes), "{flushes} flushes");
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

    #[test]
    fn an_ordered_file_stays_on_the_list_until_a_full_flush() {
        let dir = std::env::temp_dir().join(format!("risuko-order-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (from, to) = (dir.join("a.tmp"), dir.join("a"));
        std::fs::write(&from, b"new").unwrap();
        super::order(&std::fs::File::open(&from).unwrap()).unwrap();
        std::fs::rename(&from, &to).unwrap();
        super::settle_other_devices(&to).unwrap();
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
