use super::*;

pub(super) fn start_seeding(task: &mut DownloadTask) {
    task.seeder = true;
    resume_seed_clock(task, crate::engine::util::now_ms());
    task.download_speed = 0;
}

pub(super) fn pause_seed_clock(task: &mut DownloadTask, now: u64) {
    task.seeded_ms = task.seeding_total_ms(now);
    task.seeding_since = 0;
}

pub(super) fn resume_seed_clock(task: &mut DownloadTask, now: u64) {
    if task.seeder {
        task.seeding_since = now;
    }
}

const SEED_CLOCK_CHECKPOINT_MS: u64 = 5 * 60 * 1000;

pub(super) fn checkpoint_seed_clock(task: &mut DownloadTask, now: u64) {
    if !(task.seeder && task.status == TaskStatus::Active) {
        if task.seeding_since > 0 {
            pause_seed_clock(task, now);
        }
    } else if task.seeding_since == 0
        // Wall-clock boundaries, so that all seeders dirty the session on the same tick
        || now / SEED_CLOCK_CHECKPOINT_MS > task.seeding_since / SEED_CLOCK_CHECKPOINT_MS
    {
        pause_seed_clock(task, now);
        resume_seed_clock(task, now);
    }
}

pub(super) fn clear_seeding(task: &mut DownloadTask) {
    pause_seed_clock(task, crate::engine::util::now_ms());
    task.seeder = false;
    task.upload_speed = 0;
}

fn seed_goal_met(task: &DownloadTask, seed_time_minutes: u64, seed_ratio: f64, now: u64) -> bool {
    let seed_time_ms = seed_time_minutes.saturating_mul(60_000);
    if seed_time_ms > 0 && task.seeding_total_ms(now) >= seed_time_ms {
        return true;
    }
    seed_ratio > 0.0
        && task.total_length > 0
        && task.upload_length as f64 / task.total_length as f64 >= seed_ratio
}

pub(super) fn finish_seeding(task: &mut DownloadTask, events: &EventBroadcaster) {
    clear_seeding(task);
    task.status = TaskStatus::Complete;
    task.error_code = None;
    task.error_message = None;
    if !seeds_in_place(&task.options) {
        events.send(EngineEvent::DownloadComplete {
            gid: task.gid.clone(),
            seeded: true,
        });
    }
}

pub(super) fn finish_seeding_if_due(
    task: &mut DownloadTask,
    global: SeedGoal,
    events: &EventBroadcaster,
) -> bool {
    if task.seeder && !should_seed(task, global) {
        finish_seeding(task, events);
        true
    } else {
        false
    }
}

pub(super) fn finish_resumed_seeding_if_due(
    task: &mut DownloadTask,
    global: SeedGoal,
    events: &EventBroadcaster,
) -> bool {
    if task.kind == TaskKind::Torrent
        && task.seeder
        && selects_unfinished_files(&task.files, &task.options)
    {
        clear_seeding(task);
        return false;
    }
    finish_seeding_if_due(task, global, events)
}

pub(super) fn should_seed(task: &DownloadTask, global: SeedGoal) -> bool {
    match resolve_seed_goal(&task.options, global) {
        SeedGoal::Off => false,
        SeedGoal::Forever => true,
        SeedGoal::Limited { minutes, ratio } => {
            !seed_goal_met(task, minutes, ratio, crate::engine::util::now_ms())
        }
    }
}

pub(super) fn requests_stop_seeding(change: &Map<String, Value>, own: &Map<String, Value>) -> bool {
    let seed_time = change.get("seed-time").and_then(parse_seed_time);
    let keeps_seeding = change.get("keep-seeding").and_then(json_bool) == Some(true);
    let ratio = change
        .get("seed-ratio")
        .or_else(|| {
            own.get("keep-seeding").and_then(json_bool)?;
            own.get("seed-ratio")
        })
        .and_then(parse_seed_ratio);
    seed_time == Some(0) && !keeps_seeding && ratio.unwrap_or(0.0) == 0.0
}

fn resolve_seed_goal(opts: &Map<String, Value>, global: SeedGoal) -> SeedGoal {
    if seeds_in_place(opts) {
        return SeedGoal::Forever;
    }
    let minutes = opts.get("seed-time").and_then(parse_seed_time).unwrap_or(0);
    let ratio = opts
        .get("seed-ratio")
        .and_then(parse_seed_ratio)
        .unwrap_or(0.0);
    let limited = minutes > 0 || ratio > 0.0;
    match opts.get("keep-seeding").and_then(json_bool) {
        None if limited => capped_by_leftover_limits(global, ratio, minutes),
        None => global,
        Some(_) if limited => SeedGoal::Limited { ratio, minutes },
        Some(true) => SeedGoal::Forever,
        Some(false) => SeedGoal::Off,
    }
}

fn capped_by_leftover_limits(global: SeedGoal, ratio: f64, minutes: u64) -> SeedGoal {
    fn earliest<T: PartialOrd + Default>(own: T, other: T) -> T {
        if own == T::default() || (other != T::default() && other < own) {
            other
        } else {
            own
        }
    }
    match global {
        SeedGoal::Off => SeedGoal::Off,
        SeedGoal::Forever => SeedGoal::Limited { ratio, minutes },
        SeedGoal::Limited {
            ratio: global_ratio,
            minutes: global_minutes,
        } => SeedGoal::Limited {
            ratio: earliest(ratio, global_ratio),
            minutes: earliest(minutes, global_minutes),
        },
    }
}

pub(super) fn normalize_seed_limits(
    change: &mut Map<String, Value>,
    own: Option<&Map<String, Value>>,
) {
    if own
        .and_then(|opts| opts.get("keep-seeding"))
        .and_then(json_bool)
        .is_some()
    {
        return;
    }
    let leftovers = match change.get("keep-seeding") {
        Some(value) if json_bool(value).is_none() => return,
        Some(_) => None,
        None => {
            let ratio = change.get("seed-ratio").and_then(parse_seed_ratio);
            let minutes = change.get("seed-time").and_then(parse_seed_time);
            if ratio.is_none() && minutes.is_none() {
                return;
            }
            // Bare limits in a new request are intentional; older stored tasks without a rule inherit
            change.insert(
                "keep-seeding".into(),
                Value::Bool(ratio.unwrap_or(0.0) > 0.0 || minutes.unwrap_or(0) > 0),
            );
            own
        }
    };
    for key in ["seed-ratio", "seed-time"] {
        if !change.contains_key(key) {
            let value = leftovers
                .and_then(|opts| opts.get(key))
                .cloned()
                .unwrap_or_else(|| Value::from(0));
            change.insert(key.into(), value);
        }
    }
}

#[cfg(test)]
mod tests;
