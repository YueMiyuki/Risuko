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
    macos::order(file, None)
}

#[cfg(not(target_os = "macos"))]
pub fn order(file: &File) -> io::Result<()> {
    file.sync_all()
}

// A full flush that fails later is kept under the owner's name until `forget_failed`
#[cfg(target_os = "macos")]
pub fn order_for(file: &File, owner: &str) -> io::Result<()> {
    macos::order(file, Some(owner))
}

#[cfg(not(target_os = "macos"))]
pub fn order_for(file: &File, _owner: &str) -> io::Result<()> {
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

#[derive(Clone)]
pub struct FailedFlush {
    pub owner: String,
    pub error: String,
}

#[cfg(target_os = "macos")]
pub fn failed() -> Vec<FailedFlush> {
    macos::failed()
}

#[cfg(not(target_os = "macos"))]
pub fn failed() -> Vec<FailedFlush> {
    Vec::new()
}

#[cfg(target_os = "macos")]
pub fn forget_failed(owners: &[String]) {
    macos::forget_failed(owners);
}

#[cfg(not(target_os = "macos"))]
pub fn forget_failed(_owners: &[String]) {}

// True while a full flush asked for with `order_for` is still to come
#[cfg(target_os = "macos")]
pub fn owed() -> bool {
    macos::owed()
}

#[cfg(not(target_os = "macos"))]
pub fn owed() -> bool {
    false
}

// True while a full flush one of these owners asked for is still to come, so its outcome is not known yet
#[cfg(target_os = "macos")]
pub fn owed_to(asked: impl Fn(&str) -> bool) -> bool {
    macos::owed_to(asked)
}

#[cfg(not(target_os = "macos"))]
pub fn owed_to(_asked: impl Fn(&str) -> bool) -> bool {
    false
}

// What the owner asked for is no longer wanted, so a flush of it that fails is nobody's
#[cfg(target_os = "macos")]
pub fn disown(owner: &str) {
    macos::disown(owner);
}

#[cfg(not(target_os = "macos"))]
pub fn disown(_owner: &str) {}

// A barrier only orders writes on one device, so a record kept elsewhere has to wait for the rest
#[cfg(target_os = "macos")]
pub fn settle_other_devices(record: &Path) {
    use std::os::unix::fs::MetadataExt;
    let own = record.parent().and_then(|dir| dir.metadata().ok());
    let own = own.map(|found| found.dev());
    let _ = macos::settle(|device| Some(device) != own);
}

#[cfg(not(target_os = "macos"))]
pub fn settle_other_devices(_record: &Path) {}

#[cfg(unix)]
fn parent_of(path: &Path) -> &Path {
    let parent = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    parent.unwrap_or(Path::new("."))
}

pub fn sync_parent(path: &Path) {
    let _ = try_sync_parent(path);
}

// Windows has no flush of a folder to ask for
#[cfg(not(unix))]
pub fn try_sync_parent(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
pub fn try_sync_parent(path: &Path) -> io::Result<()> {
    use io::ErrorKind::{InvalidInput, Unsupported};
    match sync_all(&File::open(parent_of(path))?) {
        // Off macOS a file system that has no flush for folders says so with one of these, and has nothing more to give
        Err(none)
            if !cfg!(target_os = "macos") && matches!(none.kind(), InvalidInput | Unsupported) =>
        {
            Ok(())
        }
        tried => tried,
    }
}

// The flush `order` promised may be over before the rename, so the folder asks for one of its own. It waits behind a barrier that keeps the rename ahead of whatever is written after it, and is not waited for where there is no barrier to be had
#[cfg(target_os = "macos")]
fn ordered_parent(path: &Path, owner: Option<&str>) -> io::Result<()> {
    let directory = File::open(parent_of(path))?;
    if macos::barrier(&directory).is_ok() && macos::settle_later(&directory, owner).is_ok() {
        return Ok(());
    }
    sync_all(&directory)
}

#[cfg(target_os = "macos")]
pub fn order_parent(path: &Path) {
    let _ = ordered_parent(path, None);
}

#[cfg(not(target_os = "macos"))]
pub fn order_parent(path: &Path) {
    sync_parent(path);
}

// The same, with a flush of the folder that fails later kept under the owner's name like the file's
#[cfg(target_os = "macos")]
pub fn order_parent_for(path: &Path, owner: &str) -> io::Result<()> {
    ordered_parent(path, Some(owner))
}

#[cfg(not(target_os = "macos"))]
pub fn order_parent_for(path: &Path, _owner: &str) -> io::Result<()> {
    try_sync_parent(path)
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

    struct Asked {
        mark: u64,
        owner: String,
        inode: u64,
    }

    struct Lost {
        device: u64,
        inode: u64,
        flush: FailedFlush,
    }

    impl Lost {
        fn is_of(&self, owner: &str, device: u64, inode: u64) -> bool {
            self.flush.owner == owner && self.device == device && self.inode == inode
        }
    }

    // When the newest file cannot flush even itself, the one asked for before it vouches for the device
    const KEPT: usize = 2;

    #[derive(Clone)]
    struct Kept {
        file: Arc<File>,
        inode: u64,
        tried: bool,
    }

    struct Unsettled {
        files: Vec<Kept>,
        mark: u64,
        owners: Vec<Asked>,
    }

    #[derive(Default)]
    struct Pending {
        devices: Option<HashMap<u64, Unsettled>>,
        failed: Vec<Lost>,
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

    fn charge(
        owners: &mut Vec<Asked>,
        failed: &mut Vec<Lost>,
        device: u64,
        mark: u64,
        error: &io::Error,
        lost: impl Fn(&Asked) -> bool,
    ) {
        let (lost, waiting): (Vec<_>, Vec<_>) = std::mem::take(owners)
            .into_iter()
            .partition(|asked| asked.mark <= mark && lost(asked));
        *owners = waiting;
        for Asked { owner, inode, .. } in lost {
            failed.retain(|known| !known.is_of(&owner, device, inode));
            let error = error.to_string();
            let flush = FailedFlush { owner, error };
            failed.push(Lost {
                device,
                inode,
                flush,
            });
        }
    }

    // A file leaves the list only once it was tried, so one that can flush the device is not dropped for two that cannot
    fn make_room(files: &mut Vec<Kept>) -> Vec<(u64, io::Error)> {
        let newest = files.pop();
        let mut unflushable = Vec::new();
        let mut vouching = None;
        for mut kept in files.drain(..) {
            if !kept.tried {
                if let Err(error) = fsync(&kept.file) {
                    unflushable.push((kept.inode, error));
                    continue;
                }
                kept.tried = true;
            }
            vouching = Some(kept);
        }
        files.extend(vouching);
        files.extend(newest);
        unflushable
    }

    impl Pending {
        fn lose(
            &mut self,
            device: u64,
            mark: u64,
            error: &io::Error,
            lost: impl Fn(&Asked) -> bool,
        ) {
            let Pending {
                devices, failed, ..
            } = self;
            let slot = devices
                .as_mut()
                .and_then(|devices| devices.get_mut(&device));
            if let Some(unsettled) = slot {
                charge(&mut unsettled.owners, failed, device, mark, error, lost);
            }
        }

        // What a flush was asked to cover leaves the list even when it failed, or it would fail every later call
        fn release(&mut self, device: u64, mark: u64, tried: &[Kept]) {
            let Some(devices) = &mut self.devices else {
                return;
            };
            if let Some(unsettled) = devices.get_mut(&device) {
                unsettled.owners.retain(|asked| asked.mark > mark);
                let was_tried =
                    |kept: &Kept| tried.iter().any(|old| Arc::ptr_eq(&old.file, &kept.file));
                unsettled.files.retain(|kept| !was_tried(kept));
            }
            devices.retain(|key, unsettled| *key != device || unsettled.mark > mark);
        }
    }

    pub fn order(file: &File, owner: Option<&str>) -> io::Result<()> {
        if let (Some(owner), Ok(found)) = (owner, file.metadata()) {
            // The flush asked for here decides for this file, and for no other file of the same owner
            let (device, inode) = (found.dev(), found.ino());
            pending()
                .failed
                .retain(|lost| !lost.is_of(owner, device, inode));
        }
        if barrier(file).is_ok() && settle_later(file, owner).is_ok() {
            return Ok(());
        }
        sync_all(file)
    }

    pub fn settle_later(file: &File, owner: Option<&str>) -> io::Result<()> {
        let found = file.metadata()?;
        let (device, inode) = (found.dev(), found.ino());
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
        let Pending {
            devices, failed, ..
        } = &mut *pending;
        let devices = devices.get_or_insert_default();
        let earlier = devices.remove(&device);
        let (mut files, mut owners) =
            earlier.map_or_else(Default::default, |earlier| (earlier.files, earlier.owners));
        if let Some(owner) = owner {
            owners.retain(|asked| asked.owner != owner || asked.inode != inode);
            let owner = owner.to_string();
            owners.push(Asked { mark, owner, inode });
        }
        files.retain(|kept| kept.inode != inode);
        let tried = false;
        files.push(Kept { file, inode, tried });
        if files.len() > KEPT {
            for (inode, error) in make_room(&mut files) {
                let own = |asked: &Asked| asked.inode == inode;
                charge(&mut owners, failed, device, mark, &error, own);
            }
        }
        let waiting = Unsettled {
            files,
            mark,
            owners,
        };
        devices.insert(device, waiting);
        Ok(())
    }

    #[cfg(test)]
    pub fn hold_settler() -> MutexGuard<'static, ()> {
        static HELD: Mutex<()> = Mutex::new(());
        HELD.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run_settler() {
        loop {
            std::thread::sleep(SETTLE_TIME);
            #[cfg(test)]
            let _held = hold_settler();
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
            .map(|(device, unsettled)| (*device, unsettled.mark, unsettled.files.clone()))
            .collect();
        let mut settled = Ok(());
        for (device, mark, files) in files {
            settled = settled.and(settle_device(device, mark, &files));
        }
        settled
    }

    // A file that cannot flush itself fails the downloads that asked for it, and the device only when no other file can vouch
    fn settle_device(device: u64, mark: u64, files: &[Kept]) -> io::Result<()> {
        let mut unflushable = Vec::new();
        let mut whole = None;
        for kept in files.iter().rev() {
            match fsync(&kept.file) {
                Ok(()) => {
                    whole = Some(group_for(device).join(|| kept.file.sync_all()));
                    break;
                }
                Err(error) => unflushable.push((kept.inode, error)),
            }
        }
        let device_lost = match whole {
            Some(flushed) => flushed.err(),
            None => unflushable.pop().map(|(_, error)| error),
        };
        let mut pending = pending();
        let settled = match device_lost {
            Some(error) => {
                pending.lose(device, mark, &error, |_| true);
                Err(error)
            }
            None => {
                for (inode, error) in &unflushable {
                    pending.lose(device, mark, error, |asked| asked.inode == *inode);
                }
                let first = unflushable.into_iter().next();
                first.map_or(Ok(()), |(_, error)| Err(error))
            }
        };
        pending.release(device, mark, files);
        settled
    }

    pub fn failed() -> Vec<FailedFlush> {
        let mut found: Vec<FailedFlush> = Vec::new();
        for lost in &pending().failed {
            if !found.iter().any(|known| known.owner == lost.flush.owner) {
                found.push(lost.flush.clone());
            }
        }
        found
    }

    pub fn forget_failed(owners: &[String]) {
        pending()
            .failed
            .retain(|lost| !owners.contains(&lost.flush.owner));
    }

    pub fn owed() -> bool {
        let pending = pending();
        let mut waiting = pending.devices.iter().flatten();
        waiting.any(|(_, unsettled)| !unsettled.owners.is_empty())
    }

    // Asked with the list let go, as the caller's own locks are not to be taken under it
    pub fn owed_to(asked: impl Fn(&str) -> bool) -> bool {
        let owners: Vec<String> = {
            let pending = pending();
            let waiting = pending.devices.iter().flatten();
            let known = waiting.flat_map(|(_, unsettled)| &unsettled.owners);
            known.map(|known| known.owner.clone()).collect()
        };
        owners.iter().any(|owner| asked(owner))
    }

    pub fn disown(owner: &str) {
        let mut pending = pending();
        for unsettled in pending.devices.iter_mut().flatten().map(|(_, found)| found) {
            unsettled.owners.retain(|asked| asked.owner != owner);
        }
        pending.failed.retain(|lost| lost.flush.owner != owner);
    }

    #[cfg(test)]
    pub static UNFLUSHABLE: Mutex<Vec<u64>> = Mutex::new(Vec::new());

    fn fsync(file: &File) -> io::Result<()> {
        #[cfg(test)]
        if let Ok(found) = file.metadata() {
            let planted = UNFLUSHABLE.lock().unwrap_or_else(PoisonError::into_inner);
            if planted.contains(&found.ino()) {
                return Err(io::Error::other("planted"));
            }
        }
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

    #[cfg(test)]
    pub static UNBARRIERED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

    pub fn barrier(file: &File) -> io::Result<()> {
        #[cfg(test)]
        if let Ok(found) = file.metadata() {
            let planted = UNBARRIERED.lock().unwrap_or_else(PoisonError::into_inner);
            if planted.contains(&found.ino()) {
                return Err(io::Error::other("planted"));
            }
        }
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
        pending().release(device, covered, &[]);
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
    fn a_flush_that_failed_is_not_tried_again() {
        let _alone = PENDING_LIST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (socket, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let unflushable = std::fs::File::from(std::os::fd::OwnedFd::from(socket));
        // A settler left by another test may take the first failure
        let reported = (0..2).any(|_| {
            super::macos::settle_later(&unflushable, None).unwrap();
            super::settle().is_err()
        });
        assert!(reported, "the failed flush was never reported");
        assert_eq!(super::macos::unsettled(), 0);
        super::settle().unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_failed_flush_is_charged_to_the_download_that_asked_for_it() {
        let _alone = PENDING_LIST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // The settler in the background would otherwise flush between an order and the look at what is owed
        let _held = super::macos::hold_settler();
        let charged = |owner: &str| super::failed().iter().any(|lost| lost.owner == owner);
        let path = std::env::temp_dir().join(format!("risuko-owner-{}", std::process::id()));
        let healthy = std::fs::File::create(&path).unwrap();
        let (socket, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let unflushable = std::fs::File::from(std::os::fd::OwnedFd::from(socket));

        super::order_for(&healthy, "bystander").unwrap();
        super::macos::settle_later(&unflushable, Some("unlucky")).unwrap();
        let _ = super::settle();
        assert!(charged("unlucky"));
        assert!(!charged("bystander"));
        assert!(
            charged("unlucky"),
            "a failure is kept until it is dealt with"
        );

        super::order_for(&healthy, "unlucky").unwrap();
        assert!(super::owed());
        assert!(
            charged("unlucky"),
            "another file of the same download does not answer for the lost one"
        );
        super::settle().unwrap();
        assert!(!super::owed());
        assert!(charged("unlucky"));

        assert!(super::order_for(&unflushable, "unlucky").is_err());
        assert!(
            !charged("unlucky"),
            "asked again, the file answers for itself"
        );

        super::macos::settle_later(&unflushable, Some("unlucky")).unwrap();
        let _ = super::settle();
        assert!(charged("unlucky"));
        super::forget_failed(&["unlucky".to_string()]);
        assert!(!charged("unlucky"));
        std::fs::remove_file(&path).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_file_that_cannot_be_flushed_does_not_fail_the_other_downloads_on_its_device() {
        use std::os::unix::fs::MetadataExt;
        let _alone = PENDING_LIST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _held = super::macos::hold_settler();
        let charged = |owner: &str| super::failed().iter().any(|lost| lost.owner == owner);
        let dir = std::env::temp_dir().join(format!("risuko-vouch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str| std::fs::File::create(dir.join(name)).unwrap();
        let (healthy, broken, folder) = (file("healthy"), file("broken"), file("folder"));
        let plant = |files: &[&std::fs::File]| {
            let inodes = files.iter().map(|file| file.metadata().unwrap().ino());
            *super::macos::UNFLUSHABLE.lock().unwrap() = inodes.collect();
        };

        plant(&[&broken, &folder]);
        super::order_for(&healthy, "bystander").unwrap();
        super::macos::settle_later(&broken, Some("unlucky")).unwrap();
        let owed_by = |owner: &str| super::owed_to(|asked| asked == owner);
        assert!(owed_by("unlucky") && owed_by("bystander"));
        assert!(!owed_by("nobody"));
        assert!(super::settle().is_err(), "the failure is still reported");
        assert!(charged("unlucky"));
        assert!(!charged("bystander"), "its own file vouched for the device");
        assert!(!super::owed());
        assert!(!owed_by("unlucky") && !owed_by("bystander"));
        super::forget_failed(&["unlucky".to_string()]);

        super::order_for(&healthy, "bystander").unwrap();
        super::macos::settle_later(&folder, None).unwrap();
        assert!(super::settle().is_err());
        assert!(super::failed().is_empty(), "nobody asked for the folder");
        assert_eq!(super::macos::unsettled(), 0);

        plant(&[&broken, &healthy]);
        super::macos::settle_later(&healthy, Some("bystander")).unwrap();
        super::macos::settle_later(&broken, Some("unlucky")).unwrap();
        assert!(super::settle().is_err());
        assert!(charged("unlucky"));
        assert!(
            charged("bystander"),
            "no file was left to vouch for the device"
        );
        super::forget_failed(&["unlucky".to_string(), "bystander".to_string()]);

        plant(&[&broken, &folder]);
        super::order_for(&healthy, "bystander").unwrap();
        super::macos::settle_later(&broken, Some("unlucky")).unwrap();
        super::macos::settle_later(&folder, Some("unluckier")).unwrap();
        assert!(super::settle().is_err());
        assert!(charged("unlucky") && charged("unluckier"));
        assert!(
            !charged("bystander"),
            "the one file that can flush the device stays on the list"
        );
        super::forget_failed(&["unlucky".to_string(), "unluckier".to_string()]);
        plant(&[]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_folder_that_cannot_be_flushed_fails_the_owner_of_the_file_put_in_it() {
        use std::os::unix::fs::MetadataExt;
        let _alone = PENDING_LIST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _held = super::macos::hold_settler();
        let dir = std::env::temp_dir().join(format!("risuko-folder-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("record");
        let file = std::fs::File::create(&path).unwrap();
        *super::macos::UNFLUSHABLE.lock().unwrap() = vec![dir.metadata().unwrap().ino()];

        super::order_for(&file, "bystander").unwrap();
        super::order_parent(&path);
        assert!(super::settle().is_err());
        assert!(super::failed().is_empty(), "nobody asked for the folder");

        super::order_for(&file, "writer").unwrap();
        super::order_parent_for(&path, "writer").unwrap();
        assert!(super::settle().is_err());
        let charged = super::failed();
        assert_eq!(charged.len(), 1, "the file itself was flushed");
        assert_eq!(charged[0].owner, "writer");
        super::forget_failed(&["writer".to_string()]);
        super::macos::UNFLUSHABLE.lock().unwrap().clear();
        std::fs::remove_dir_all(&dir).unwrap();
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

    #[cfg(target_os = "macos")]
    #[test]
    fn a_rename_with_no_barrier_to_keep_it_ahead_is_flushed_at_once() {
        use std::os::unix::fs::MetadataExt;
        let _alone = PENDING_LIST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _held = super::macos::hold_settler();
        let dir = std::env::temp_dir().join(format!("risuko-ahead-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let to = dir.join("a");
        std::fs::write(&to, b"new").unwrap();
        super::settle().unwrap();
        *super::macos::UNBARRIERED.lock().unwrap() = vec![dir.metadata().unwrap().ino()];

        let asked = super::macos::marks();
        super::order_parent(&to);
        super::order_parent_for(&to, "writer").unwrap();
        assert_eq!(super::macos::marks(), asked, "left for later");
        assert_eq!(super::macos::unsettled(), 0);
        assert!(!super::owed());

        // The flush that stands in for the barrier is asked for there and then, so a folder that cannot be flushed is told of at once
        *super::macos::UNFLUSHABLE.lock().unwrap() = vec![dir.metadata().unwrap().ino()];
        assert!(super::ordered_parent(&to, None).is_err());
        assert!(super::order_parent_for(&to, "writer").is_err());
        assert!(super::failed().is_empty(), "kept for later");
        super::macos::UNFLUSHABLE.lock().unwrap().clear();

        super::macos::UNBARRIERED.lock().unwrap().clear();
        super::order_parent(&to);
        super::order_parent_for(&to, "writer").unwrap();
        assert_eq!(super::macos::marks(), asked + 2);
        drop(_held);
        super::settle().unwrap();
        assert!(super::failed().is_empty());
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
        super::settle_other_devices(&to);
        super::settle().unwrap();
        #[cfg(target_os = "macos")]
        assert_eq!(super::macos::unsettled(), 0);
        assert_eq!(std::fs::read(&to).unwrap(), b"new");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_opened_is_an_error_only_where_it_is_asked_for() {
        let _alone = PENDING_LIST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!("risuko-no-folder-{}", std::process::id()));
        let inside = dir.join("gone").join("file");
        super::sync_parent(&inside);
        super::order_parent(&inside);
        assert!(super::try_sync_parent(&inside).is_err());
        assert!(super::order_parent_for(&inside, "writer").is_err());
        assert!(
            super::failed().is_empty(),
            "told at once, not kept for later"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_file_that_is_disowned_fails_nobody() {
        use std::os::unix::fs::MetadataExt;
        let _alone = PENDING_LIST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _held = super::macos::hold_settler();
        let dir = std::env::temp_dir().join(format!("risuko-disown-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rejected = std::fs::File::create(dir.join("rejected")).unwrap();
        let kept = std::fs::File::create(dir.join("kept")).unwrap();
        *super::macos::UNFLUSHABLE.lock().unwrap() = vec![rejected.metadata().unwrap().ino()];
        let owed_by = |owner: &'static str| super::owed_to(move |asked| asked == owner);

        super::order_for(&kept, "other").unwrap();
        super::order_for(&rejected, "run").unwrap();
        assert!(owed_by("run"));
        super::disown("run");
        assert!(
            !owed_by("run") && owed_by("other"),
            "only its own claim goes"
        );
        let _ = super::settle();
        assert!(
            super::failed().is_empty(),
            "nobody waits for the file any more"
        );

        super::order_for(&kept, "other").unwrap();
        super::order_for(&rejected, "run").unwrap();
        let _ = super::settle();
        assert_eq!(super::failed().len(), 1, "a failure that was already found");
        super::disown("run");
        assert!(super::failed().is_empty());

        super::order_for(&kept, "run").unwrap();
        assert!(owed_by("run"), "what it asks for afterwards counts again");
        super::settle().unwrap();
        super::macos::UNFLUSHABLE.lock().unwrap().clear();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn owners_are_asked_about_with_the_list_let_go() {
        let _alone = PENDING_LIST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _held = super::macos::hold_settler();
        let path = std::env::temp_dir().join(format!("risuko-asked-{}", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        super::order_for(&file, "asker").unwrap();
        assert!(super::owed_to(|owner| super::owed() && owner == "asker"));
        super::settle().unwrap();
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn sync_all_flushes_a_real_file() {
        // A full flush takes every file waiting on its device off the list the tests above look at
        let _alone = PENDING_LIST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let path = std::env::temp_dir().join(format!("risuko-flush-{}", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        super::sync_all(&file).unwrap();
        std::fs::remove_file(&path).unwrap();
    }
}
