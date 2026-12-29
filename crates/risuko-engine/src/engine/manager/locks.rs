use super::*;

type Turns = Arc<risuko_util::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>;

// What deletes a task's files, moves them or brings the task back takes turns
#[derive(Default)]
pub(super) struct TaskLocks(Turns);

pub(super) struct Turn {
    turns: Turns,
    gid: String,
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl TaskLocks {
    pub(super) async fn lock(&self, gid: &str) -> Turn {
        let turn = self.0.lock().entry(gid.to_string()).or_default().clone();
        Turn {
            turns: self.0.clone(),
            gid: gid.to_string(),
            guard: Some(turn.lock_owned().await),
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.guard = None;
        let mut turns = self.turns.lock();
        // Nobody waits for it when the list holds the only handle
        if turns
            .get(&self.gid)
            .is_some_and(|turn| Arc::strong_count(turn) == 1)
        {
            turns.remove(&self.gid);
        }
    }
}

pub(super) struct UpdatingGuard {
    pub(super) set: Arc<risuko_util::sync::Mutex<HashSet<String>>>,
    pub(super) gid: String,
}

impl Drop for UpdatingGuard {
    fn drop(&mut self) {
        self.set.lock().remove(&self.gid);
    }
}
