use std::collections::HashMap;
use std::time::Duration;

use risuko_engine::engine::options::json_bool;
use risuko_engine::engine::task::TaskKind;
use serde_json::{Map, Value};
use tokio::time::Instant;

use super::number;
use super::sample::Sample;

const REST: Duration = Duration::from_secs(30);

pub(super) struct LowSpeedRules {
    bytes_per_second: u64,
    strikes: u32,
}

impl LowSpeedRules {
    pub(super) fn from_config(user: &Map<String, Value>) -> Option<Self> {
        let is_enabled = user.get("auto-detect-low-speed-tasks").and_then(json_bool);
        let kilobytes = number(user, "low-speed-threshold").unwrap_or(20);
        let strikes = number(user, "low-speed-strike-threshold").unwrap_or(5);
        (is_enabled == Some(true)).then(|| Self {
            bytes_per_second: kilobytes.clamp(1, 10_240) * 1024,
            strikes: strikes.clamp(1, 20) as u32,
        })
    }
}

#[derive(Default)]
struct Slow {
    strikes: u32,
    rests_until: Option<Instant>,
}

#[derive(Default)]
pub(super) struct LowSpeed {
    tasks: HashMap<String, Slow>,
}

fn can_be_too_slow(task: &Sample) -> bool {
    !task.is_seeding
        && task.total > 0
        && matches!(
            task.kind,
            TaskKind::Http | TaskKind::Ftp | TaskKind::M3u8 | TaskKind::Media
        )
}

impl LowSpeed {
    pub(super) fn find(
        &mut self,
        rules: Option<LowSpeedRules>,
        tasks: &[Sample],
        now: Instant,
    ) -> Vec<String> {
        let mut known = std::mem::take(&mut self.tasks);
        let Some(rules) = rules else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for task in tasks {
            if !can_be_too_slow(task) || task.download_speed >= rules.bytes_per_second {
                continue;
            }
            let mut slow = known.remove(&task.gid).unwrap_or_default();
            slow.strikes += 1;
            let is_resting = slow.rests_until.is_some_and(|until| until > now);
            if slow.strikes >= rules.strikes && !is_resting {
                slow.strikes = 0;
                slow.rests_until = Some(now + REST);
                found.push(task.gid.clone());
            }
            self.tasks.insert(task.gid.clone(), slow);
        }
        found
    }
}
