use super::*;

// Tasks only change places with others of the same group
fn reorder_group(status: TaskStatus) -> Option<u8> {
    match status {
        TaskStatus::Active => Some(0),
        TaskStatus::Waiting | TaskStatus::Paused => Some(1),
        TaskStatus::Scheduled => Some(2),
        TaskStatus::Complete | TaskStatus::Error | TaskStatus::Removed => None,
    }
}

fn is_queued(task: &DownloadTask) -> bool {
    matches!(task.status, TaskStatus::Waiting | TaskStatus::Paused)
}

impl TaskManager {
    pub async fn move_tasks(
        &self,
        gids: &[String],
        target_gid: &str,
        after: bool,
    ) -> Result<(), String> {
        {
            let mut tasks = self.tasks.write().await;
            let moving: HashSet<&str> = gids.iter().map(String::as_str).collect();
            if moving.is_empty() {
                return Err("no matching tasks to move".to_string());
            }
            let target = tasks
                .iter()
                .find(|t| t.gid == target_gid && !moving.contains(t.gid.as_str()))
                .ok_or_else(|| format!("target task {target_gid} not found"))?;
            let group = reorder_group(target.status)
                .ok_or_else(|| format!("target task {target_gid} cannot be reordered"))?;
            let mut found = 0;
            for task in tasks.iter().filter(|t| moving.contains(t.gid.as_str())) {
                if reorder_group(task.status) != Some(group) {
                    return Err("cannot reorder tasks across status groups".to_string());
                }
                found += 1;
            }
            if found != moving.len() {
                return Err("one or more tasks to move were not found".to_string());
            }
            let (moved, mut rest): (Vec<_>, Vec<_>) = std::mem::take(&mut *tasks)
                .into_iter()
                .partition(|t| moving.contains(t.gid.as_str()));
            let at = rest.iter().position(|t| t.gid == target_gid);
            let at = at.map_or(rest.len(), |at| at + usize::from(after));
            rest.splice(at..at, moved);
            *tasks = rest;
        }
        self.signal_task_list_change();
        self.reconcile_active_set().await;
        Ok(())
    }

    pub async fn change_position(&self, gid: &str, pos: i64, how: &str) -> Result<Value, String> {
        let mut tasks = self.tasks.write().await;
        let waiting: Vec<usize> = tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| is_queued(t))
            .map(|(i, _)| i)
            .collect();

        let current_waiting_pos = waiting
            .iter()
            .position(|&idx| tasks[idx].gid == gid)
            .ok_or_else(|| format!("GID {} not in waiting queue", gid))?;

        let target_waiting_pos = match how {
            "POS_SET" => pos.max(0) as usize,
            "POS_CUR" => (current_waiting_pos as i64).saturating_add(pos).max(0) as usize,
            "POS_END" => {
                if pos >= 0 {
                    waiting.len().saturating_sub(1)
                } else {
                    (waiting.len() as i64 - 1).saturating_add(pos).max(0) as usize
                }
            }
            _ => return Err("Invalid position mode".to_string()),
        };

        let target_waiting_pos = target_waiting_pos.min(waiting.len().saturating_sub(1));

        if current_waiting_pos != target_waiting_pos {
            let task_idx = waiting[current_waiting_pos];
            let task = tasks.remove(task_idx);

            let queued = tasks.iter().enumerate().filter(|(_, t)| is_queued(t));
            let insert_idx = queued
                .map(|(i, _)| i)
                .nth(target_waiting_pos)
                .unwrap_or(tasks.len());

            tasks.insert(insert_idx, task);
            self.signal_task_list_change();
        }

        Ok(Value::from(target_waiting_pos))
    }
}
