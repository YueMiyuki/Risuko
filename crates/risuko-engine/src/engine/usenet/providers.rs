use std::collections::HashMap;
use std::time::{Duration, Instant};

use risuko_util::sync::Mutex;

use super::error::NntpError;
use super::profile::{validate_provider_profile, UsenetProviderProfile};

const HEALTH_COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub(super) struct Providers {
    profiles: Vec<UsenetProviderProfile>,
    cooling: Mutex<HashMap<String, Instant>>,
    cursor: Mutex<usize>,
}

impl Providers {
    pub(super) fn new(mut profiles: Vec<UsenetProviderProfile>) -> Result<Self, String> {
        profiles.retain(|profile| profile.enabled && profile.deleted_at.is_none());
        profiles.iter().try_for_each(validate_provider_profile)?;
        profiles.sort_by_key(|profile| profile.priority);
        Ok(Self {
            profiles,
            cooling: Mutex::default(),
            cursor: Mutex::default(),
        })
    }

    pub(super) fn all(&self) -> &[UsenetProviderProfile] {
        &self.profiles
    }

    fn is_cooling(&self, id: &str) -> bool {
        self.cooling
            .lock()
            .get(id)
            .is_some_and(|until| *until > Instant::now())
    }

    pub(super) fn cooling_down(&self) -> Vec<&UsenetProviderProfile> {
        (self.profiles.iter())
            .filter(|profile| self.is_cooling(&profile.id))
            .collect()
    }

    // By priority, equals taking turns, the preferred one first among its equals
    pub(super) fn ordered(&self, preferred: Option<&str>) -> Vec<&UsenetProviderProfile> {
        let healthy: Vec<&UsenetProviderProfile> = (self.profiles.iter())
            .filter(|profile| !self.is_cooling(&profile.id))
            .collect();
        if healthy.is_empty() {
            return self.profiles.iter().collect();
        }
        let turn = *self.cursor.lock();
        let mut ordered: Vec<&UsenetProviderProfile> = Vec::with_capacity(healthy.len());
        for group in healthy.chunk_by(|a, b| a.priority == b.priority) {
            let (before, after) = group.split_at(turn % group.len());
            ordered.extend(after.iter().chain(before));
        }
        let top = ordered[0].priority;
        let preferred = preferred.and_then(|id| ordered.iter().position(|p| p.id == id));
        if let Some(at) = preferred.filter(|&at| ordered[at].priority == top) {
            ordered.swap(0, at);
        }
        ordered
    }

    pub(super) fn mark_success(&self, id: &str) {
        self.cooling.lock().remove(id);
        *self.cursor.lock() += 1;
    }

    pub(super) fn mark_failure(&self, id: &str, error: &NntpError) {
        let is_about_the_article = matches!(
            error,
            NntpError::ArticleUnavailable { .. }
                | NntpError::ArticleCorrupt { .. }
                | NntpError::CapacityUnavailable
        );
        if !is_about_the_article && !error.is_permanent() {
            let until = Instant::now() + HEALTH_COOLDOWN;
            self.cooling.lock().insert(id.to_string(), until);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::usenet::testing::profile;

    fn ids(profiles: Vec<&UsenetProviderProfile>) -> Vec<&str> {
        profiles.into_iter().map(|p| p.id.as_str()).collect()
    }

    #[test]
    fn equal_priority_profiles_rotate_and_lower_priority_wins() {
        let providers = Providers::new(vec![
            profile("c", 1, 1),
            profile("a", 1, 0),
            profile("b", 1, 0),
        ])
        .unwrap();
        assert_eq!(ids(providers.ordered(None)), ["a", "b", "c"]);
        providers.mark_success("a");
        assert_eq!(ids(providers.ordered(None)), ["b", "a", "c"]);
        assert_eq!(ids(providers.ordered(Some("a"))), ["a", "b", "c"]);
        assert_eq!(ids(providers.ordered(Some("c"))), ["b", "a", "c"]);
    }

    #[test]
    fn inactive_profiles_are_ignored_but_enabled_broken_ones_are_refused() {
        let mut disabled = profile("disabled", 1, 0);
        disabled.enabled = false;
        disabled.host.clear();
        let mut deleted = profile("deleted", 1, 0);
        deleted.deleted_at = Some(1);
        deleted.host.clear();
        let providers = Providers::new(vec![disabled, deleted, profile("a", 1, 0)]).unwrap();
        assert_eq!(ids(providers.ordered(None)), ["a"]);

        let mut broken = profile("broken", 1, 0);
        broken.host.clear();
        assert!(Providers::new(vec![broken]).is_err());
    }

    #[test]
    fn only_a_server_fault_cools_a_provider_down() {
        let providers = Providers::new(vec![profile("a", 1, 0), profile("b", 1, 0)]).unwrap();
        providers.mark_failure(
            "a",
            &NntpError::ArticleCorrupt {
                message: "bad".into(),
            },
        );
        assert!(providers.cooling_down().is_empty());
        providers.mark_failure("a", &NntpError::Io("reset".into()));
        assert_eq!(ids(providers.cooling_down()), ["a"]);
        assert_eq!(ids(providers.ordered(None)), ["b"]);
        providers.mark_failure("b", &NntpError::Timeout);
        assert_eq!(ids(providers.ordered(None)), ["a", "b"]);
    }
}
