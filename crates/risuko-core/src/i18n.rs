use std::collections::HashMap;
use std::fmt::Display;
use std::io::Read;
use std::sync::{Arc, Mutex, OnceLock};

use flate2::read::ZlibDecoder;

include!(concat!(env!("OUT_DIR"), "/locales_gen.rs"));

pub const REFERENCE_LOCALE: &str = "en-US";

type LocaleMap = Arc<HashMap<String, String>>;

static LOCALE_CACHE: OnceLock<Mutex<HashMap<&'static str, LocaleMap>>> = OnceLock::new();
static SYSTEM_LOCALE_HINT: OnceLock<Mutex<Option<String>>> = OnceLock::new();

pub fn set_system_locale_hint(tag: &str) {
    let trimmed = tag.trim();
    if trimmed.is_empty() {
        return;
    }
    let slot = SYSTEM_LOCALE_HINT.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(trimmed.to_string());
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocaleOption {
    pub tag: &'static str,
    pub native_label: &'static str,
}

pub const AVAILABLE_LOCALES: &[LocaleOption] = &[
    LocaleOption {
        tag: "ar",
        native_label: "العربية",
    },
    LocaleOption {
        tag: "bg",
        native_label: "Български",
    },
    LocaleOption {
        tag: "ca",
        native_label: "Català",
    },
    LocaleOption {
        tag: "de",
        native_label: "Deutsch",
    },
    LocaleOption {
        tag: "el",
        native_label: "Ελληνικά",
    },
    LocaleOption {
        tag: "en-US",
        native_label: "English",
    },
    LocaleOption {
        tag: "es",
        native_label: "Español",
    },
    LocaleOption {
        tag: "fa",
        native_label: "فارسی",
    },
    LocaleOption {
        tag: "fr",
        native_label: "Français",
    },
    LocaleOption {
        tag: "hu",
        native_label: "Magyar",
    },
    LocaleOption {
        tag: "id",
        native_label: "Bahasa Indonesia",
    },
    LocaleOption {
        tag: "it",
        native_label: "Italiano",
    },
    LocaleOption {
        tag: "ja",
        native_label: "日本語",
    },
    LocaleOption {
        tag: "ko",
        native_label: "한국어",
    },
    LocaleOption {
        tag: "nb",
        native_label: "Norsk bokmål",
    },
    LocaleOption {
        tag: "nl",
        native_label: "Nederlands",
    },
    LocaleOption {
        tag: "pl",
        native_label: "Polski",
    },
    LocaleOption {
        tag: "pt-BR",
        native_label: "Português (Brasil)",
    },
    LocaleOption {
        tag: "ro",
        native_label: "Română",
    },
    LocaleOption {
        tag: "ru",
        native_label: "Русский",
    },
    LocaleOption {
        tag: "th",
        native_label: "ไทย",
    },
    LocaleOption {
        tag: "tr",
        native_label: "Türkçe",
    },
    LocaleOption {
        tag: "uk",
        native_label: "Українська",
    },
    LocaleOption {
        tag: "vi",
        native_label: "Tiếng Việt",
    },
    LocaleOption {
        tag: "zh-CN",
        native_label: "简体中文",
    },
    LocaleOption {
        tag: "zh-TW",
        native_label: "繁體中文",
    },
];

pub fn is_rtl(locale: &str) -> bool {
    let lower = locale.trim().to_ascii_lowercase();
    lower == "ar" || lower.starts_with("ar-") || lower == "fa" || lower.starts_with("fa-")
}

pub fn ltr_value(locale: &str, value: &str) -> String {
    if is_rtl(locale) {
        format!("\u{200E}{value}")
    } else {
        value.to_string()
    }
}

pub fn match_supported_locale(raw: &str) -> &'static str {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        if let Some(hint) = SYSTEM_LOCALE_HINT
            .get()
            .and_then(|m| m.lock().ok())
            .and_then(|g| g.clone())
        {
            return match_tag(&hint);
        }
        let detected = sys_locale::get_locale().unwrap_or_else(|| REFERENCE_LOCALE.to_string());
        return match_tag(&detected);
    }
    match_tag(trimmed)
}

fn match_tag(raw: &str) -> &'static str {
    let normalized = raw.trim().replace('_', "-");
    let lower = normalized.to_ascii_lowercase();
    for opt in AVAILABLE_LOCALES {
        if opt.tag.eq_ignore_ascii_case(&normalized) {
            return opt.tag;
        }
    }
    if lower.starts_with("zh") {
        if lower.contains("hant")
            || lower.contains("-tw")
            || lower.contains("-hk")
            || lower.contains("-mo")
        {
            return "zh-TW";
        }
        return "zh-CN";
    }
    if lower.starts_with("pt") {
        return "pt-BR";
    }
    if lower == "no" || lower.starts_with("no-") {
        return "nb";
    }
    if lower.starts_with("en") {
        return "en-US";
    }
    if let Some(primary) = lower.split('-').next() {
        for opt in AVAILABLE_LOCALES {
            if opt.tag.eq_ignore_ascii_case(primary) {
                return opt.tag;
            }
        }
    }
    REFERENCE_LOCALE
}

fn inflate(blob: &[u8]) -> Option<String> {
    let mut out = String::new();
    ZlibDecoder::new(blob).read_to_string(&mut out).ok()?;
    Some(out)
}

fn load_locale_map(tag: &'static str) -> Option<LocaleMap> {
    let cache = LOCALE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(found) = guard.get(tag) {
            return Some(Arc::clone(found));
        }
    }
    let idx = LOCALE_BLOBS.binary_search_by_key(&tag, |(t, _)| *t).ok()?;
    let keys = inflate(LOCALE_KEYS)?;
    let values = inflate(LOCALE_BLOBS[idx].1)?;
    let parsed: HashMap<String, String> = keys
        .split('\0')
        .zip(values.split('\0'))
        .filter(|(_, value)| *value != MISSING_VALUE)
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
    let arc = Arc::new(parsed);
    if let Ok(mut guard) = cache.lock() {
        guard.insert(tag, Arc::clone(&arc));
    }
    Some(arc)
}

#[derive(Debug, Clone)]
pub struct I18n {
    locale: &'static str,
    primary: LocaleMap,
    fallback: LocaleMap,
}

impl Default for I18n {
    fn default() -> Self {
        Self::new(REFERENCE_LOCALE)
    }
}

impl I18n {
    pub fn new(requested: &str) -> Self {
        let locale = match_supported_locale(requested);
        let fallback =
            load_locale_map(REFERENCE_LOCALE).unwrap_or_else(|| Arc::new(HashMap::new()));
        let primary = if locale == REFERENCE_LOCALE {
            Arc::clone(&fallback)
        } else {
            load_locale_map(locale).unwrap_or_else(|| Arc::clone(&fallback))
        };
        Self {
            locale,
            primary,
            fallback,
        }
    }

    pub fn locale(&self) -> &'static str {
        self.locale
    }

    pub fn is_rtl(&self) -> bool {
        is_rtl(self.locale)
    }

    pub fn raw(&self, key: &str) -> Option<&str> {
        let found = self.primary.get(key).or_else(|| self.fallback.get(key));
        found.map(String::as_str)
    }

    pub fn fallback_raw(&self, key: &str) -> Option<&str> {
        self.fallback.get(key).map(String::as_str)
    }

    pub fn t(&self, key: &str) -> String {
        self.raw(key).unwrap_or(key).to_string()
    }

    // A text for one thing has its own key, in the languages that need one
    fn counted(&self, key: &str, args: &[(&str, &str)]) -> Option<&str> {
        let one = args.iter().any(|(_, value)| *value == "1");
        let one = one.then(|| format!("{key}_one"));
        let mut maps = [&self.primary, &self.fallback].into_iter();
        let found = maps.find_map(|map| {
            let text = one.as_ref().and_then(|one| map.get(one));
            text.or_else(|| map.get(key))
        });
        found.map(String::as_str)
    }

    pub fn t_args(&self, key: &str, args: &[(&str, &str)]) -> String {
        let mut out = self.counted(key, args).unwrap_or(key).to_string();
        for (name, value) in args {
            // Right-to-left text turns "6.68 MB" around without the marks, and "3/5" with them
            let is_number = value.bytes().all(|b| b.is_ascii_digit());
            let marked = (self.is_rtl() && !is_number).then(|| format!("\u{2068}{value}\u{2069}"));
            let value = marked.as_deref().unwrap_or(value);
            out = out.replace(&format!("{{{{{name}}}}}"), value);
        }
        out
    }

    // Facts beside each other, the first of them where reading starts
    pub fn line<T: Display>(&self, facts: impl IntoIterator<Item = T>) -> String {
        let is_rtl = self.is_rtl();
        let facts = facts.into_iter().map(|fact| {
            if is_rtl {
                format!("\u{2068}{fact}\u{2069}")
            } else {
                fact.to_string()
            }
        });
        let line = facts.collect::<Vec<_>>().join("  ·  ");
        if is_rtl {
            format!("\u{200F}{line}")
        } else {
            line
        }
    }

    pub fn export_bundle(&self) -> HashMap<String, String> {
        let mut out = (*self.fallback).clone();
        out.retain(|key, _| {
            let counted = key.strip_suffix("_one");
            counted.is_none_or(|key| !self.primary.contains_key(key))
        });
        out.extend(self.primary.iter().map(|(k, v)| (k.clone(), v.clone())));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_all_26_locales() {
        assert_eq!(LOCALE_BLOBS.len(), 26);
        assert_eq!(AVAILABLE_LOCALES.len(), 26);
        for opt in AVAILABLE_LOCALES {
            let map = load_locale_map(opt.tag).expect("decompress locale");
            assert!(!map.is_empty(), "empty locale {}", opt.tag);
        }
    }

    fn source_strings(prefix: &str, value: &serde_json::Value, out: &mut HashMap<String, String>) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, child) in map {
                    source_strings(&format!("{prefix}.{key}"), child, out);
                }
            }
            serde_json::Value::String(text) => {
                out.insert(prefix.to_owned(), text.clone());
            }
            _ => {}
        }
    }

    #[test]
    fn every_locale_matches_its_source_files() {
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src/shared/locales");
        for opt in AVAILABLE_LOCALES {
            let mut expected = HashMap::new();
            for entry in std::fs::read_dir(root.join(opt.tag)).expect("read locale dir") {
                let path = entry.expect("locale entry").path();
                if path.extension().is_none_or(|ext| ext != "json") {
                    continue;
                }
                let area = path.file_stem().and_then(|s| s.to_str()).expect("area");
                let raw = std::fs::read_to_string(&path).expect("read locale json");
                let parsed = serde_json::from_str(&raw).expect("parse locale json");
                source_strings(area, &parsed, &mut expected);
            }
            let loaded = load_locale_map(opt.tag).expect("decompress locale");
            assert_eq!(*loaded, expected, "{}", opt.tag);
        }
    }

    #[test]
    fn resolves_chinese_and_rtl_variants() {
        assert_eq!(match_tag("zh-Hant-HK"), "zh-TW");
        assert_eq!(match_tag("zh_TW"), "zh-TW");
        assert_eq!(match_tag("zh-Hans-CN"), "zh-CN");
        assert_eq!(match_tag("zh"), "zh-CN");
        assert_eq!(match_tag("no"), "nb");
        assert_eq!(match_tag("no-NO"), "nb");
        assert_eq!(match_tag("ar-SA"), "ar");
        assert!(is_rtl("ar"));
        assert!(is_rtl("fa"));
        assert!(!is_rtl("en-US"));
        assert_eq!(ltr_value("ar", "2.1 GB"), "\u{200E}2.1 GB");
    }

    #[test]
    fn interpolates_placeholders_and_falls_back_to_english() {
        let en = I18n::new("en-US");
        let zh = I18n::new("zh-CN");
        assert_eq!(en.t("task.all"), "All");
        assert_eq!(en.t("app.yes"), "Yes");
        assert_ne!(en.t("app.yes"), zh.t("app.yes"));
        let sample = en.t_args("task.download-complete-message", &[("taskName", "a.zip")]);
        assert!(sample.contains("a.zip"));
        assert_ne!(sample, "task.download-complete-message");
        let args = [("taskName", "a.zip")];
        let arabic = I18n::new("ar").t_args("task.download-complete-message", &args);
        assert!(arabic.contains("\u{2068}a.zip\u{2069}"));
        assert!(!sample.contains('\u{2068}'));
        assert!(I18n::new("ar")
            .line(["45.7%", "a"])
            .starts_with("\u{200F}\u{2068}45.7%"));
        let counts = [("ok", "3"), ("total", "5")];
        let arabic = I18n::new("ar").t_args("task.batch-partial-success", &counts);
        assert!(arabic.contains('3') && arabic.contains('5'), "{arabic}");
        assert!(!arabic.contains('\u{2068}'), "{arabic}");
    }

    #[test]
    fn one_thing_is_not_spoken_of_as_many() {
        let files =
            |locale: &str, count| I18n::new(locale).t_args("share.n-files", &[("count", count)]);
        assert_eq!(files("en-US", "1"), "1 file");
        assert_eq!(files("en-US", "21"), "21 files");
        assert_eq!(files("de", "1"), "1 Datei");
        // Japanese has one form, and the English one must not take its place
        assert!(
            files("ja", "1").contains("ファイル"),
            "{}",
            files("ja", "1")
        );
        let bundle = I18n::new("ja").export_bundle();
        assert!(!bundle.contains_key("share.n-files_one"));
        assert!(I18n::new("en-US")
            .export_bundle()
            .contains_key("share.n-files_one"));
    }
}
