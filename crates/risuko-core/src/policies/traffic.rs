use std::collections::HashMap;
use std::time::Duration;

use risuko_engine::engine::task::TaskKind;
use tokio::time::Instant;

use super::sample::Sample;

const UPLOAD_LULL: Duration = Duration::from_secs(60);
const PEER_WAIT: Duration = Duration::from_secs(15 * 60);
const START_WAIT: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct Traffic {
    last_upload: Option<Instant>,
    quiet_since: HashMap<String, Instant>,
    held_up_since: Option<Instant>,
}

fn waits_for_peers(task: &Sample) -> bool {
    let uses_peers = matches!(
        task.kind,
        TaskKind::Torrent
            | TaskKind::Ed2k
            | TaskKind::Adc
            | TaskKind::Gnutella
            | TaskKind::G2
            | TaskKind::Slsk
    );
    uses_peers && !task.is_checking && task.download_speed == 0 && task.upload_speed == 0
}

impl Traffic {
    pub(super) fn is_moving(
        &mut self,
        tasks: &[Sample],
        waiting: usize,
        now: Instant,
        on_phone: bool,
    ) -> bool {
        let (seeding, loading): (Vec<_>, Vec<_>) = tasks.iter().partition(|task| task.is_seeding);
        if seeding.is_empty() {
            self.last_upload = None;
        } else if seeding.iter().any(|task| task.upload_speed > 0) {
            self.last_upload = Some(now);
        }
        // A torrent nobody shares would keep a phone awake until its battery is empty
        let quiet = loading
            .iter()
            .filter(|task| on_phone && waits_for_peers(task));
        let since = |gid: &String| self.quiet_since.get(gid).copied().unwrap_or(now);
        self.quiet_since = quiet
            .map(|task| (task.gid.clone(), since(&task.gid)))
            .collect();
        let lasts = |since: &Instant, limit| now.duration_since(*since) < limit;
        let given_up = self
            .quiet_since
            .values()
            .filter(|since| !lasts(since, PEER_WAIT));
        let is_moving = loading.len() > given_up.count()
            || self.last_upload.is_some_and(|at| lasts(&at, UPLOAD_LULL));
        // A waiting download starts at once, unless downloads without peers take all the places
        self.held_up_since = if is_moving || waiting == 0 {
            None
        } else {
            self.held_up_since.or(Some(now))
        };
        is_moving
            || self
                .held_up_since
                .is_some_and(|since| lasts(&since, START_WAIT))
    }
}
