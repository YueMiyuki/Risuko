use std::path::Path;

use risuko_engine::config::defaults::{system_defaults, user_defaults};
use risuko_engine::engine::options::json_bool;
use serde_json::{json, Map, Value};

use super::{Kind, Setting};
use crate::preferences::{
    doh_server, is_port_list, is_port_value, is_valid_doh_url, resolve_doh_provider,
};

const MAX_SPEED: u64 = 65_535;
const MAX_PBH_SECRET: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    // The field shows its old value again
    Unreadable,
    Problem(&'static str),
}

impl Setting {
    fn stored<'a>(&self, all: &'a Value) -> Option<&'a Value> {
        let older = match self.key {
            "use-remote-file-time" => "remote-time",
            "media-format" => "youtube-format",
            _ => self.key,
        };
        let own = all.get(self.key).filter(|value| !value.is_null());
        own.or_else(|| all.get(older))
    }

    pub fn text(&self, all: &Value) -> String {
        let stored = self.stored(all);
        let plain = || match stored {
            Some(Value::String(text)) if !text.trim().is_empty() || self.fallback.is_empty() => {
                text.clone()
            }
            Some(Value::Number(number)) => number.to_string(),
            Some(Value::Bool(on)) => on.to_string(),
            Some(Value::Array(items)) => {
                let items: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
                items.join(if self.kind == Kind::Extensions {
                    " "
                } else {
                    "\n"
                })
            }
            _ => self.fallback.to_string(),
        };
        match self.kind {
            Kind::Switch => (json_bool(&plain().into()) == Some(true)).to_string(),
            Kind::Either { on, .. } => plain().eq_ignore_ascii_case(on).to_string(),
            Kind::LowestSpeed { .. } => (plain().parse::<u64>().unwrap_or(0) / 1024).to_string(),
            Kind::Speed => {
                let (amount, unit) = split_speed(&plain());
                join_speed(amount, unit)
            }
            Kind::Lines => plain()
                .split(',')
                .map(str::trim)
                .collect::<Vec<_>>()
                .join("\n"),
            Kind::Choice { .. } => match (self.key, plain().as_str()) {
                ("bt-encryption-policy", "prefer")
                    if all.get("bt-force-encryption") == Some(&Value::Bool(true)) =>
                {
                    "require".to_string()
                }
                ("log-level", "verbose" | "silly" | "trace") => "debug".to_string(),
                ("usenet-cleanup-mode", "delete-par2-and-volumes" | "delete-par2-and-archives") => {
                    "delete-par2".to_string()
                }
                ("doh-provider", provider) => {
                    let url = all.get("doh-url").and_then(Value::as_str);
                    resolve_doh_provider(provider, url.unwrap_or_default()).to_string()
                }
                (_, text) => text.to_string(),
            },
            Kind::Language
            | Kind::Number { .. }
            | Kind::Decimal { .. }
            | Kind::Port { .. }
            | Kind::Ports { .. }
            | Kind::Text { .. }
            | Kind::Url { .. }
            | Kind::Secret { .. }
            | Kind::Path { .. }
            | Kind::Folders
            | Kind::Extensions
            | Kind::Own { .. } => plain(),
        }
    }

    fn default_value(&self) -> Option<Value> {
        let named = system_defaults()
            .remove(self.key)
            .or_else(|| user_defaults().remove(self.key));
        named.or_else(|| match self.fallback {
            "" => None,
            text => Some(
                text.parse::<u64>()
                    .map_or_else(|_| json!(text), |number| json!(number)),
            ),
        })
    }

    pub fn parse(&self, text: &str) -> Result<Value, Refused> {
        let trimmed = text.trim();
        let is_blank = trimmed.is_empty();
        match self.kind {
            Kind::Number { .. } | Kind::Port { .. } | Kind::Ports { .. } | Kind::Text { .. }
                if is_blank =>
            {
                Ok(self.default_value().unwrap_or_else(|| json!("")))
            }
            Kind::Switch => Ok(json!(trimmed == "true")),
            Kind::Either { on, off } => Ok(json!(if trimmed == "true" { on } else { off })),
            Kind::Number { min, max, .. } => {
                let number: u64 = trimmed.parse().map_err(|_| Refused::Unreadable)?;
                Ok(json!(number.clamp(min, max)))
            }
            Kind::Decimal { .. } if is_blank => Ok(json!(0)),
            Kind::Decimal { max } => {
                let number: f64 = trimmed
                    .replace(',', ".")
                    .parse()
                    .map_err(|_| Refused::Unreadable)?;
                let number = if number.is_finite() {
                    number.clamp(0., f64::from(max))
                } else {
                    0.
                };
                Ok(if number.fract() == 0. {
                    json!(number as u64)
                } else {
                    json!(number)
                })
            }
            Kind::LowestSpeed { max } => {
                let number: u64 = trimmed.parse().map_err(|_| Refused::Unreadable)?;
                Ok(json!(number.min(max) * 1024))
            }
            Kind::Speed => {
                let (amount, unit) = read_speed(trimmed).ok_or(Refused::Unreadable)?;
                Ok(match join_speed(amount, unit).as_str() {
                    "0" => json!(0),
                    text => json!(text),
                })
            }
            Kind::Port { problem, .. } if !is_port_value(trimmed) => Err(Refused::Problem(problem)),
            Kind::Ports { problem, .. } if !is_port_list(trimmed) => Err(Refused::Problem(problem)),
            Kind::Choice { .. } | Kind::Port { .. } | Kind::Ports { .. } => Ok(trimmed
                .parse::<u64>()
                .map_or_else(|_| json!(trimmed), |number| json!(number))),
            Kind::Lines => Ok(json!(
                entries(text, |c| matches!(c, ',' | '\r' | '\n')).join(",")
            )),
            Kind::Folders => Ok(json!(entries(text, |c| matches!(c, '\r' | '\n')))),
            Kind::Extensions => {
                let mut kept: Vec<String> = Vec::new();
                for part in entries(text, |c| c == ',' || c.is_whitespace()) {
                    let extension = part.trim_start_matches('.').to_ascii_lowercase();
                    if !extension.is_empty() && !kept.contains(&extension) {
                        kept.push(extension);
                    }
                }
                Ok(json!(kept))
            }
            Kind::Secret { .. } if self.key == "pbh-rpc-secret" => {
                Ok(json!(text.chars().take(MAX_PBH_SECRET).collect::<String>()))
            }
            Kind::Secret { .. } => Ok(json!(text)),
            Kind::Path {
                is_folder: true, ..
            } if !is_blank && !Path::new(trimmed).is_absolute() => {
                Err(Refused::Problem("share.folder-not-full"))
            }
            Kind::Url { problem, .. } if !is_valid_doh_url(trimmed) => {
                Err(Refused::Problem(problem))
            }
            Kind::Language
            | Kind::Text { .. }
            | Kind::Url { .. }
            | Kind::Path { .. }
            | Kind::Own { .. } => Ok(json!(trimmed)),
        }
    }

    pub fn patch(&self, value: Value) -> Map<String, Value> {
        let mut patch = Map::new();
        match self.key {
            "media-format" => {
                patch.insert("youtube-format".into(), value.clone());
            }
            "doh-provider" => patch.extend(doh_server(value.as_str().unwrap_or_default())),
            "bt-encryption-policy" => {
                patch.insert("bt-force-encryption".into(), json!(false));
            }
            _ => {}
        }
        patch.insert(self.key.into(), value);
        patch
    }
}

fn entries(text: &str, ends: impl Fn(char) -> bool) -> Vec<&str> {
    text.split(ends)
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .collect()
}

// Speeds are stored as "10M", "500K" or a plain number of bytes
pub fn split_speed(text: &str) -> (u64, char) {
    read_speed(text).unwrap_or((0, 'M'))
}

// What stands beside the gauge: the limit for downloads, or else the one for uploads
pub fn speed_limit(all: &Value) -> Option<String> {
    let limit = |key, mark: &str| {
        let (amount, unit) = split_speed(&Setting::find(key)?.text(all));
        (amount > 0).then(|| format!("{mark}{amount} {unit}B/s"))
    };
    limit("max-overall-download-limit", "").or_else(|| limit("max-overall-upload-limit", "↑ "))
}

fn read_speed(text: &str) -> Option<(u64, char)> {
    let text = text.trim().to_ascii_uppercase();
    let number = text.trim_end_matches(|c: char| !c.is_ascii_digit());
    if number.is_empty() {
        let is_blank = text.chars().all(|c| "KMGB/S ".contains(c));
        return is_blank.then_some((0, 'M'));
    }
    let amount: f64 = number.trim().replace(',', ".").parse().ok()?;
    let is_whole = amount.fract() == 0.;
    let kib = |count: f64| (count.ceil() as u64, 'K');
    let mib = |count: f64| (count.ceil() as u64, 'M');
    (amount >= 0.).then(|| match text[number.len()..].trim_start().chars().next() {
        Some('G') => mib(amount * 1024.),
        Some('M') if is_whole || amount * 1024. > MAX_SPEED as f64 => mib(amount),
        Some('M') => kib(amount * 1024.),
        Some('K') => kib(amount),
        _ if amount % 1_048_576. == 0. => mib(amount / 1_048_576.),
        _ => kib(amount / 1024.),
    })
}

pub fn join_speed(amount: u64, unit: char) -> String {
    match amount.min(MAX_SPEED) {
        0 => "0".to_string(),
        amount => format!("{amount}{unit}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::I18n;
    use crate::settings::SECTIONS;
    use risuko_engine::config::keys::scope_of;

    fn setting(key: &str) -> &'static Setting {
        Setting::find(key).expect(key)
    }

    #[test]
    fn the_table_names_only_known_keys_and_strings() {
        let i18n = I18n::new("en-US");
        for setting in SECTIONS.iter().flat_map(|section| section.settings) {
            let key = setting.key;
            assert!(i18n.raw(setting.label).is_some(), "label of {key}");
            assert!(
                setting.hint.is_empty() || i18n.raw(setting.hint).is_some(),
                "hint of {key}"
            );
            let is_known = scope_of(key).is_some();
            assert!(
                is_known || matches!(setting.kind, Kind::Own { .. }),
                "{key}"
            );
            for (other, _) in setting.when {
                assert!(Setting::find(other).is_some(), "{key} depends on {other}");
            }
        }
    }

    #[test]
    fn typed_texts_become_stored_values() {
        for (key, text, value) in [
            ("split", "999", json!(128)),
            ("split", "", json!(16)),
            ("connect-timeout", " ", json!(60)),
            ("seed-ratio", "1,5", json!(1.5)),
            ("seed-ratio", "2.0", json!(2)),
            ("seed-ratio", "", json!(0)),
            ("lowest-speed-limit", "10", json!(10_240)),
            ("max-overall-download-limit", "10 MB/s", json!("10M")),
            ("max-overall-download-limit", "1.5M", json!("1536K")),
            ("max-overall-download-limit", "2G", json!("2048M")),
            ("max-overall-download-limit", "K", json!(0)),
            ("listen-port", "6881-6889, 7000", json!("6881-6889, 7000")),
            ("listen-port", "6881", json!(6881)),
            ("run-mode", "2", json!(2)),
            ("rpc-host", "0.0.0.0", json!("0.0.0.0")),
            ("engine-mode", "true", json!("LIMIT")),
            ("ed2k-server", "a:1\n\n b:2,c:3", json!("a:1,b:2,c:3")),
            ("slsk-share-dirs", "/a, b\n/c", json!(["/a, b", "/c"])),
            (
                "clipboard-watch-extensions",
                ".ZIP iso,zip",
                json!(["zip", "iso"]),
            ),
        ] {
            assert_eq!(setting(key).parse(text), Ok(value), "{key} {text}");
        }
        for (key, text) in [("split", "many"), ("max-overall-download-limit", "fastM")] {
            assert_eq!(setting(key).parse(text), Err(Refused::Unreadable));
        }
        let problem = Refused::Problem("preferences.listen-port-invalid");
        assert_eq!(setting("listen-port").parse("70000"), Err(problem));
    }

    #[test]
    fn stored_values_become_field_texts() {
        let all = json!({
            "remote-time": "yes",
            "bt-encryption-policy": "prefer",
            "bt-force-encryption": true,
            "lowest-speed-limit": 10240,
            "max-overall-upload-limit": 1_048_576,
            "log-level": "silly",
            "ed2k-server": "a:1,b:2",
            "engine-mode": "MAX",
            "slsk-share-dirs": ["/a", "/b"],
        });
        for (key, text) in [
            ("use-remote-file-time", "true"),
            ("bt-encryption-policy", "require"),
            ("lowest-speed-limit", "10"),
            ("max-overall-upload-limit", "1M"),
            ("log-level", "debug"),
            ("ed2k-server", "a:1\nb:2"),
            ("engine-mode", "false"),
            ("slsk-share-dirs", "/a\n/b"),
            ("connect-timeout", "60"),
            ("uri-selector", "feedback"),
        ] {
            assert_eq!(setting(key).text(&all), text, "{key}");
        }
        let google = setting("doh-provider").patch(json!("google"));
        assert_eq!(google["doh-url"], "https://dns.google/dns-query");
        let own = setting("doh-provider").patch(json!("custom"));
        assert_eq!(setting("doh-provider").text(&Value::Object(own)), "custom");
        assert!(!setting("max-overall-upload-limit").is_shown(&all));
        assert!(setting("bt-listen-v6").is_shown(&all));
    }
}
