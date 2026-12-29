use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RuleMatch {
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub min_size: Option<u64>,
    #[serde(default)]
    pub max_size: Option<u64>,
    #[serde(default)]
    pub task_kinds: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadRule {
    pub id: String,
    pub label: String,
    pub sink_id: String,
    #[serde(default)]
    pub r#match: RuleMatch,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

pub struct RuleInput<'a> {
    pub file_path: &'a Path,
    pub size: u64,
    pub category: Option<&'a str>,
    pub task_kind: &'a str,
}

impl UploadRule {
    pub fn matches(&self, input: &RuleInput<'_>) -> bool {
        if !self.enabled {
            return false;
        }
        let m = &self.r#match;

        if let Some(min) = m.min_size {
            if input.size < min {
                return false;
            }
        }
        if let Some(max) = m.max_size {
            if input.size > max {
                return false;
            }
        }

        if !m.task_kinds.is_empty()
            && !m
                .task_kinds
                .iter()
                .any(|k| k.eq_ignore_ascii_case(input.task_kind))
        {
            return false;
        }

        if !m.categories.is_empty() {
            match input.category {
                Some(c) if m.categories.iter().any(|x| x.eq_ignore_ascii_case(c)) => {}
                _ => return false,
            }
        }

        if !m.extensions.is_empty() {
            let ext = input
                .file_path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase());
            match ext {
                Some(e) if m.extensions.iter().any(|x| x.eq_ignore_ascii_case(&e)) => {}
                _ => return false,
            }
        }

        true
    }
}

pub fn select_rule_sink<'a>(rules: &'a [UploadRule], input: &RuleInput<'_>) -> Option<&'a str> {
    rules
        .iter()
        .find(|r| r.matches(input))
        .map(|r| r.sink_id.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(sink: &str, m: RuleMatch) -> UploadRule {
        UploadRule {
            id: sink.into(),
            label: sink.into(),
            sink_id: sink.into(),
            r#match: m,
            enabled: true,
        }
    }

    fn input(path: &str, size: u64) -> RuleInput<'_> {
        RuleInput {
            file_path: Path::new(path),
            size,
            category: None,
            task_kind: "Http",
        }
    }

    #[test]
    fn the_first_enabled_rule_that_matches_wins() {
        let mp4 = RuleMatch {
            extensions: vec!["mp4".into()],
            ..Default::default()
        };
        let mut off = rule("off", RuleMatch::default());
        off.enabled = false;
        let rules = [off, rule("video", mp4), rule("rest", RuleMatch::default())];
        assert_eq!(select_rule_sink(&rules, &input("a.MP4", 1)), Some("video"));
        assert_eq!(select_rule_sink(&rules, &input("a.mkv", 1)), Some("rest"));
    }

    #[test]
    fn size_bounds_are_inclusive() {
        let bounds = RuleMatch {
            min_size: Some(10),
            max_size: Some(20),
            ..Default::default()
        };
        let rule = rule("s", bounds);
        for (size, expected) in [(9, false), (10, true), (20, true), (21, false)] {
            assert_eq!(rule.matches(&input("x", size)), expected, "size {size}");
        }
    }
}
