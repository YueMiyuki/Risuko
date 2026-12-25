use risuko_core::health::{HealthCheck, HealthStatus};
use risuko_core::settings::Setting;

// Checks that only say something real after the slow probes of "Run all"
const PROBED: [&str; 4] = ["trackers", "proxy", "p2p-proxy", "p2p-udp-proxy"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    General,
    Network,
    Bittorrent,
    Disk,
    System,
    Config,
    Logs,
    Tools,
}

impl Group {
    pub const ALL: [Self; 8] = [
        Self::General,
        Self::Network,
        Self::Bittorrent,
        Self::Disk,
        Self::System,
        Self::Config,
        Self::Logs,
        Self::Tools,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Network => "network",
            Self::Bittorrent => "bittorrent",
            Self::Disk => "disk",
            Self::System => "system",
            Self::Config => "config",
            Self::Logs => "logs",
            Self::Tools => "tools",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Run {
    // The timer: shows no spinner and keeps what the probes found
    Quiet,
    Quick,
    Deep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fix {
    Setting(&'static str),
    OpenLogFolder,
    RestartEngine,
}

impl Fix {
    pub fn of(check: &HealthCheck) -> Option<Self> {
        let fix = check.fix.as_ref()?;
        match fix.kind {
            "open-preference" => {
                setting_of(&check.id, fix.target.as_deref().unwrap_or_default()).map(Self::Setting)
            }
            "open-log-dir" => Some(Self::OpenLogFolder),
            "restart-engine" => Some(Self::RestartEngine),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Setting(_) => "health.fixes.open-preference",
            Self::OpenLogFolder => "health.fixes.open-log-dir",
            Self::RestartEngine => "health.fixes.restart-engine",
        }
    }
}

// The core names either a setting or only the old tab it was on
fn setting_of(check: &str, target: &str) -> Option<&'static str> {
    let key = match Setting::find(target) {
        Some(setting) => setting.key,
        None => match check {
            "rpc-secret" => "rpc-secret",
            "ed2k-kad" => "ed2k-enable-kad",
            "listen-port" => "listen-port",
            "dht-listen-port" => "dht-listen-port",
            "proxy" | "p2p-proxy" | "p2p-udp-proxy" => "proxy",
            "download-dir" => "dir",
            recent if recent.starts_with("recent-dir-") => "dir",
            _ => return None,
        },
    };
    Some(key)
}

#[derive(Debug, Default)]
pub struct Answer {
    pub checks: Vec<HealthCheck>,
    pub has_probes: bool,
}

impl Answer {
    pub fn take(&mut self, mut checks: Vec<HealthCheck>, run: Run) {
        match run {
            Run::Deep => self.has_probes = true,
            Run::Quick => self.has_probes = false,
            Run::Quiet if self.has_probes => {
                let probed = checks.iter_mut();
                for check in probed.filter(|check| PROBED.contains(&check.id.as_str())) {
                    if let Some(old) = self.checks.iter().find(|old| old.id == check.id) {
                        *check = old.clone();
                    }
                }
            }
            Run::Quiet => {}
        }
        checks.sort_by_key(|check| rank(check.status));
        self.checks = checks;
    }

    pub fn status(&self) -> HealthStatus {
        self.checks
            .first()
            .map_or(HealthStatus::Ok, |check| check.status)
    }

    pub fn count(&self, status: HealthStatus) -> usize {
        let checks = self.checks.iter();
        checks.filter(|check| check.status == status).count()
    }
}

pub fn status_label(status: HealthStatus) -> &'static str {
    match status {
        HealthStatus::Ok => "health.statuses.ok",
        HealthStatus::Warn => "health.statuses.warn",
        HealthStatus::Fail => "health.statuses.fail",
        HealthStatus::Skipped => "health.statuses.skipped",
    }
}

// Problems come first, the rest keeps its order
pub fn rank(status: HealthStatus) -> u8 {
    match status {
        HealthStatus::Fail => 0,
        HealthStatus::Warn => 1,
        HealthStatus::Ok | HealthStatus::Skipped => 2,
    }
}

#[cfg(test)]
mod tests {
    use risuko_core::health::{HealthCheck, HealthStatus};
    use risuko_core::settings::Setting;

    use super::{setting_of, Answer, Run};

    #[test]
    fn every_fix_leads_to_a_setting_that_exists() {
        for (check, target) in [
            ("rpc-secret", "advanced"),
            ("rpc-secret", "rpc-allow-origin-all"),
            ("rpc-path-confinement", "rpc-allow-any-dir"),
            ("ed2k-kad", "advanced"),
            ("listen-port", "advanced"),
            ("dht-listen-port", "advanced"),
            ("p2p-udp-proxy", "advanced"),
            ("recent-dir-3", "basic"),
        ] {
            let found = setting_of(check, target).and_then(Setting::find);
            assert!(found.is_some(), "{check} {target}");
        }
    }

    fn check(id: &str, status: HealthStatus) -> HealthCheck {
        HealthCheck {
            id: id.to_string(),
            status,
            message: String::new(),
            fix: None,
            details: None,
        }
    }

    #[test]
    fn only_the_timer_keeps_what_the_probes_found() {
        let mut answer = Answer::default();
        answer.take(vec![check("trackers", HealthStatus::Fail)], Run::Deep);
        let quick = vec![
            check("trackers", HealthStatus::Skipped),
            check("dht", HealthStatus::Warn),
        ];
        answer.take(quick.clone(), Run::Quiet);
        assert_eq!(answer.status(), HealthStatus::Fail);
        assert_eq!(answer.count(HealthStatus::Warn), 1);
        answer.take(quick, Run::Quick);
        assert_eq!(answer.status(), HealthStatus::Warn);
    }
}
