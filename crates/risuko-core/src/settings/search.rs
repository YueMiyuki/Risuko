use super::{Kind, Setting, SECTIONS};
use crate::i18n::I18n;
use crate::utils::fold::folded;

fn words_of(setting: &Setting, i18n: &I18n) -> String {
    let mut words = String::new();
    let mut add = |key: &str| {
        for text in [
            i18n.raw(key).unwrap_or(key),
            i18n.fallback_raw(key).unwrap_or_default(),
        ] {
            words.push_str(text);
            words.push(' ');
        }
    };
    add(setting.label);
    setting.words.iter().for_each(|key| add(key));
    if !setting.hint.is_empty() {
        add(setting.hint);
    }
    if let Kind::Choice { options } = setting.kind {
        options.iter().for_each(|(_, label)| add(label));
    }
    words.push_str(&setting.key.replace('-', " "));
    folded(&words)
}

// The best matches first: the label itself, then its start, then any place in it, then hints and options
pub fn search(query: &str, i18n: &I18n) -> Vec<&'static Setting> {
    let query = folded(query);
    if query.is_empty() {
        return Vec::new();
    }
    let all = SECTIONS.iter().flat_map(|section| section.settings);
    let mut hits: Vec<(u8, &'static Setting)> = all
        .filter(|setting| setting.is_here())
        .filter_map(|setting| {
            let words = words_of(setting, i18n);
            if !query.split(' ').all(|term| words.contains(term)) {
                return None;
            }
            let label = folded(&i18n.t(setting.label));
            let rank = match label.find(&query) {
                Some(0) if label.len() == query.len() => 0,
                Some(0) => 1,
                Some(_) => 2,
                None => 3,
            };
            Some((rank, setting))
        })
        .collect();
    hits.sort_by_key(|(rank, _)| *rank);
    hits.into_iter().map(|(_, setting)| setting).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(query: &str, locale: &str) -> Vec<&'static str> {
        search(query, &I18n::new(locale))
            .into_iter()
            .map(|setting| setting.key)
            .collect()
    }

    #[test]
    fn finds_labels_options_and_english_names_in_any_language() {
        assert_eq!(
            keys("auto update", "en-US").first(),
            Some(&"auto-check-update")
        );
        assert!(keys("catppuccin", "en-US").contains(&"theme"));
        assert!(keys("longer each", "en-US").contains(&"auto-retry-strategy"));
        assert!(keys("proxy bypass", "zh-CN").contains(&"proxy"));
        assert_eq!(keys("catppuccin retry", "en-US").len(), 0);
    }
}
