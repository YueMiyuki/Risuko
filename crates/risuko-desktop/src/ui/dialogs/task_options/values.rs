use std::collections::BTreeMap;

use risuko_core::parsers::values::{is_checksum, speed_limit};
use risuko_core::utils::seeding_rule::{SeedingRule, SeedingState};
use serde_json::{Map, Value};

const MAX_CONNECTIONS: u64 = 128;
const MAX_SEED_RATIO: f64 = 100.0;
const MAX_SEED_MINUTES: u64 = 525_600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Field {
    Connections,
    DownloadLimit,
    UploadLimit,
    Proxy,
    UserAgent,
    Referer,
    Cookie,
    Authorization,
    Checksum,
    SeedRatio,
    SeedMinutes,
}

impl Field {
    pub const ALL: [Self; 11] = [
        Self::Connections,
        Self::DownloadLimit,
        Self::UploadLimit,
        Self::Proxy,
        Self::UserAgent,
        Self::Referer,
        Self::Cookie,
        Self::Authorization,
        Self::Checksum,
        Self::SeedRatio,
        Self::SeedMinutes,
    ];

    // The name of the option of the engine
    pub fn option(self) -> &'static str {
        match self {
            Self::Connections => "split",
            Self::DownloadLimit => "max-download-limit",
            Self::UploadLimit => "max-upload-limit",
            Self::Proxy => "all-proxy",
            Self::UserAgent => "user-agent",
            Self::Referer => "referer",
            Self::Cookie => "cookie",
            Self::Authorization => "authorization",
            Self::Checksum => "checksum",
            Self::SeedRatio => "seed-ratio",
            Self::SeedMinutes => "seed-time",
        }
    }

    fn is_readable(self, text: &str) -> bool {
        if text.is_empty() {
            return true;
        }
        match self {
            Self::Connections => text.parse::<u64>().is_ok_and(|n| n > 0),
            Self::DownloadLimit | Self::UploadLimit => speed_limit(text).is_some(),
            Self::Checksum => is_checksum(text),
            Self::SeedRatio | Self::SeedMinutes => {
                text.parse::<f64>().is_ok_and(|n| n.is_finite() && n >= 0.0)
            }
            Self::Proxy | Self::UserAgent | Self::Referer | Self::Cookie | Self::Authorization => {
                true
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Seeding {
    #[default]
    Global,
    Forever,
    Limits,
    Never,
    // Values from before there were rules; the global setting applies until one is chosen
    Leftover,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Values {
    texts: BTreeMap<Field, String>,
    pub seeding: Seeding,
    // Header lines the form has no field for
    other_headers: Vec<String>,
}

fn text_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.trim().to_string(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    }
}

fn header_lines(value: Option<&Value>) -> Vec<String> {
    let lines: Vec<&str> = match value {
        Some(Value::Array(lines)) => lines.iter().filter_map(Value::as_str).collect(),
        Some(Value::String(text)) => text.lines().collect(),
        _ => Vec::new(),
    };
    let lines = lines.into_iter().map(str::trim);
    lines
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

fn header_of<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let (key, value) = line.split_once(':')?;
    let is_it = key.trim().eq_ignore_ascii_case(name);
    is_it.then(|| value.trim())
}

impl Values {
    pub fn get(&self, field: Field) -> &str {
        self.texts.get(&field).map_or("", String::as_str)
    }

    pub fn set(&mut self, field: Field, text: &str) {
        let text = text.replace(['\r', '\n'], " ").trim().to_string();
        if text.is_empty() {
            self.texts.remove(&field);
        } else {
            self.texts.insert(field, text);
        }
    }

    pub fn from_options(options: &Map<String, Value>) -> (Self, SeedingState) {
        let mut values = Self::default();
        for field in Field::ALL {
            let mut text = text_of(options.get(field.option()));
            if matches!(field, Field::DownloadLimit | Field::UploadLimit) && text == "0" {
                text.clear();
            }
            values.set(field, &text);
        }
        for line in header_lines(options.get("header")) {
            let named = [
                (Field::Cookie, "cookie"),
                (Field::Authorization, "authorization"),
                (Field::UserAgent, "user-agent"),
                (Field::Referer, "referer"),
            ];
            let known = named
                .into_iter()
                .find_map(|(field, name)| Some((field, header_of(&line, name)?)));
            match known {
                // The header is what is sent for the user agent; the option is for the rest
                Some((Field::UserAgent, value)) => values.set(Field::UserAgent, value),
                Some((field, value)) if values.get(field).is_empty() => values.set(field, value),
                Some(_) => {}
                None => values.other_headers.push(line),
            }
        }
        let state = SeedingRule::state_from_options(options);
        values.seeding = match state.rule {
            _ if state.leftover => Seeding::Leftover,
            SeedingRule::FollowGlobal => Seeding::Global,
            SeedingRule::Forever => Seeding::Forever,
            SeedingRule::CustomLimits { .. } => Seeding::Limits,
            SeedingRule::NoSeed => Seeding::Never,
        };
        if values.seeding == Seeding::Limits {
            values.set(Field::SeedRatio, &state.ratio.to_string());
            values.set(Field::SeedMinutes, &state.minutes.to_string());
        } else {
            values.set(Field::SeedRatio, "");
            values.set(Field::SeedMinutes, "");
        }
        (values, state)
    }

    pub fn ratio(&self) -> f64 {
        let ratio = self.get(Field::SeedRatio).parse::<f64>().ok();
        let ratio = ratio.filter(|ratio| ratio.is_finite() && *ratio > 0.0);
        ratio.map_or(0.0, |ratio| ratio.min(MAX_SEED_RATIO))
    }

    pub fn minutes(&self) -> u64 {
        let minutes = self.get(Field::SeedMinutes).parse::<f64>().ok();
        let minutes = minutes.filter(|minutes| minutes.is_finite() && *minutes > 0.0);
        minutes.map_or(0, |minutes| (minutes.round() as u64).min(MAX_SEED_MINUTES))
    }

    pub fn lacks_limits(&self) -> bool {
        self.seeding == Seeding::Limits && self.ratio() == 0.0 && self.minutes() == 0
    }

    pub fn is_unreadable(&self, field: Field) -> bool {
        let is_seed = matches!(field, Field::SeedRatio | Field::SeedMinutes);
        let is_used = !is_seed || self.seeding == Seeding::Limits;
        is_used && !field.is_readable(self.get(field))
    }

    pub fn is_valid(&self) -> bool {
        !self.lacks_limits() && !Field::ALL.iter().any(|field| self.is_unreadable(*field))
    }

    fn rule(&self) -> Option<SeedingRule> {
        match self.seeding {
            Seeding::Global => Some(SeedingRule::FollowGlobal),
            Seeding::Forever => Some(SeedingRule::Forever),
            Seeding::Limits => Some(SeedingRule::CustomLimits {
                seed_ratio: self.ratio(),
                seed_time_minutes: self.minutes(),
            }),
            Seeding::Never => Some(SeedingRule::NoSeed),
            Seeding::Leftover => None,
        }
    }

    fn connections(&self) -> Option<String> {
        let number = self.get(Field::Connections).parse::<u64>().ok()?;
        (number > 0).then(|| number.min(MAX_CONNECTIONS).to_string())
    }

    fn headers(&self, fields: &[(Field, &str)]) -> Vec<Value> {
        let named = fields.iter().filter_map(|(field, name)| {
            let value = self.get(*field);
            (!value.is_empty()).then(|| format!("{name}: {value}"))
        });
        let others = self.other_headers.iter().cloned();
        others.chain(named).map(Value::String).collect()
    }

    // What a new task is told; an empty field leaves the engine its default
    pub fn add_to(&self, options: &mut Map<String, Value>) {
        if let Some(connections) = self.connections() {
            options.insert("split".into(), connections.into());
        }
        let plain = [
            Field::DownloadLimit,
            Field::UploadLimit,
            Field::Proxy,
            Field::UserAgent,
            Field::Referer,
            // yt-dlp reads the cookie only from the option
            Field::Cookie,
            Field::Checksum,
        ];
        for field in plain {
            if !self.get(field).is_empty() {
                options.insert(field.option().into(), self.get(field).into());
            }
        }
        let headers = self.headers(&[
            (Field::Cookie, "Cookie"),
            (Field::Authorization, "Authorization"),
        ]);
        if !headers.is_empty() {
            options.insert("header".into(), headers.into());
        }
        if self.seeding != Seeding::Global {
            if let Some(rule) = self.rule() {
                rule.apply_to_options(options);
            }
        }
    }

    fn is_seeding_changed(&self, before: &Self) -> bool {
        self.seeding != before.seeding
            || self.seeding == Seeding::Limits
                && ((self.ratio() - before.ratio()).abs() > 1e-6
                    || self.minutes() != before.minutes())
    }

    // Only what differs; an emptied field takes the option back
    pub fn changes(&self, before: &Self, options: &mut Map<String, Value>) {
        let differs = |field: Field| self.get(field) != before.get(field);
        if let Some(connections) = self.connections() {
            if before.connections().as_ref() != Some(&connections) {
                options.insert("split".into(), connections.into());
            }
        }
        for field in [Field::DownloadLimit, Field::UploadLimit] {
            if differs(field) {
                let limit = Some(self.get(field)).filter(|limit| !limit.is_empty());
                options.insert(field.option().into(), limit.unwrap_or("0").into());
            }
        }
        for field in [Field::Proxy, Field::Referer, Field::UserAgent] {
            if differs(field) {
                options.insert(field.option().into(), self.get(field).into());
            }
        }
        if differs(Field::Checksum) {
            let checksum = Some(self.get(Field::Checksum)).filter(|sum| !sum.is_empty());
            options.insert("checksum".into(), checksum.map_or(Value::Null, Value::from));
        }
        let in_header = [
            Field::Cookie,
            Field::Authorization,
            Field::UserAgent,
            Field::Referer,
        ];
        if in_header.into_iter().any(differs) {
            let headers = self.headers(&[
                (Field::UserAgent, "User-Agent"),
                (Field::Referer, "Referer"),
                (Field::Cookie, "Cookie"),
                (Field::Authorization, "Authorization"),
            ]);
            options.insert("header".into(), headers.into());
        }
        if differs(Field::Cookie) {
            let cookie = Some(self.get(Field::Cookie)).filter(|cookie| !cookie.is_empty());
            options.insert("cookie".into(), cookie.map_or(Value::Null, Value::from));
        }
        if self.is_seeding_changed(before) {
            if let Some(rule) = self.rule() {
                rule.apply_to_options(options);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn map(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    fn values(options: Value) -> Values {
        Values::from_options(&map(options)).0
    }

    fn changes(before: &Values, after: &Values) -> Value {
        let mut options = Map::new();
        after.changes(before, &mut options);
        Value::Object(options)
    }

    #[test]
    fn a_value_the_engine_cannot_read_is_marked() {
        let mut typed = Values::default();
        typed.set(Field::DownloadLimit, "500KB");
        typed.set(Field::Connections, "many");
        assert!(typed.is_unreadable(Field::DownloadLimit));
        assert!(typed.is_unreadable(Field::Connections));
        assert!(!typed.is_valid());
        typed.set(Field::DownloadLimit, "500K");
        typed.set(Field::Connections, "4");
        assert!(typed.is_valid());
        typed.seeding = Seeding::Limits;
        assert!(!typed.is_valid());
    }

    #[test]
    fn only_changes_are_sent_and_other_headers_stay() {
        let before = values(json!({
            "split": "16",
            "max-download-limit": "0",
            "header": ["X-Token: 1", "Cookie: a=1", "User-Agent: old"],
        }));
        assert_eq!(changes(&before, &before), json!({}));
        let mut after = before.clone();
        after.set(Field::Cookie, "");
        after.set(Field::DownloadLimit, "1M");
        assert_eq!(
            changes(&before, &after),
            json!({
                "max-download-limit": "1M",
                "header": ["X-Token: 1", "User-Agent: old"],
                "cookie": null,
            })
        );
    }

    #[test]
    fn a_new_task_gets_its_checksum_and_the_cookie_yt_dlp_reads() {
        let mut typed = Values::default();
        typed.set(Field::Checksum, "md5:0");
        typed.set(Field::Cookie, "a=1");
        let mut options = Map::new();
        typed.add_to(&mut options);
        assert_eq!(options["checksum"], "md5:0");
        assert_eq!(options["cookie"], "a=1");
    }

    #[test]
    fn leftover_seeding_values_change_only_when_a_rule_is_chosen() {
        let before = values(json!({ "seed-ratio": "2" }));
        assert_eq!(before.seeding, Seeding::Leftover);
        assert_eq!(changes(&before, &before), json!({}));
        let mut after = before.clone();
        after.seeding = Seeding::Global;
        let cleared = json!({ "keep-seeding": null, "seed-ratio": null, "seed-time": null });
        assert_eq!(changes(&before, &after), cleared);
    }
}
