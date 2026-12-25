use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TaskRoutingRule {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    pub pattern: String,
    pub dir: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutingDecision {
    pub tag: Option<String>,
    pub dir: String,
}

// Each rule on its own, so that a broken one does not switch off all others
pub(crate) fn parse_rules(rules: &Value) -> Vec<TaskRoutingRule> {
    let mut parsed: Vec<TaskRoutingRule> = rules
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(index, rule)| {
            let mut rule = TaskRoutingRule::deserialize(rule)
                .inspect_err(|e| tracing::debug!("Skipping task routing rule {}: {e}", index + 1))
                .ok()?;
            let trimmed = rule.id.trim();
            if trimmed.len() != rule.id.len() {
                rule.id = trimmed.to_string();
            }
            Some(rule)
        })
        .collect();
    let mut used: std::collections::HashSet<String> = parsed
        .iter()
        .filter(|rule| !rule.id.is_empty())
        .map(|rule| rule.id.clone())
        .collect();
    let mut next = 1usize;
    for rule in &mut parsed {
        if rule.id.is_empty() {
            let id = loop {
                let candidate = format!("rule-{next}");
                next += 1;
                if used.insert(candidate.clone()) {
                    break candidate;
                }
            };
            rule.id = id;
        }
    }
    parsed
}

pub fn resolve_routing(
    rules: &[TaskRoutingRule],
    filename: &str,
    default_dir: &str,
    file_category_dirs: &std::collections::HashMap<String, String>,
) -> RoutingDecision {
    for rule in rules {
        if !rule.enabled {
            continue;
        }
        if glob_matches(&rule.pattern, filename) && !rule.dir.trim().is_empty() {
            return RoutingDecision {
                tag: Some(rule.label.trim().to_string()).filter(|label| !label.is_empty()),
                dir: rule.dir.trim().to_string(),
            };
        }
    }

    if let Some(category) = super::upload::resolve_category(filename) {
        if let Some(cat_dir) = file_category_dirs.get(&category) {
            if !cat_dir.trim().is_empty() {
                return RoutingDecision {
                    tag: Some(category),
                    dir: cat_dir.trim().to_string(),
                };
            }
        }
    }

    RoutingDecision {
        tag: None,
        dir: default_dir.to_string(),
    }
}

pub(crate) fn strip_part_suffix(filename: &str) -> &str {
    filename
        .strip_suffix(".part")
        .filter(|stem| !stem.is_empty())
        .unwrap_or(filename)
}

fn glob_matches(pattern: &str, text: &str) -> bool {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return false;
    }

    let pat_chars: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let txt_chars: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let Some(tokens) = parse_glob_tokens(&pat_chars) else {
        return false;
    };
    match_glob_tokens(&tokens, &txt_chars)
}

enum GlobToken {
    Star,
    Any,
    Literal(char),
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

fn parse_glob_tokens(pat: &[char]) -> Option<Vec<GlobToken>> {
    let mut tokens = Vec::with_capacity(pat.len());
    let mut i = 0usize;
    while i < pat.len() {
        match pat[i] {
            '*' => {
                if !matches!(tokens.last(), Some(GlobToken::Star)) {
                    tokens.push(GlobToken::Star);
                }
                i += 1;
            }
            '?' => {
                tokens.push(GlobToken::Any);
                i += 1;
            }
            '[' => {
                i += 1;
                if i >= pat.len() {
                    return None;
                }
                let negated = if pat[i] == '!' {
                    i += 1;
                    true
                } else {
                    false
                };
                let mut ranges = Vec::new();
                let mut closed = false;
                while i < pat.len() {
                    if pat[i] == ']' && !ranges.is_empty() {
                        i += 1;
                        closed = true;
                        break;
                    }
                    let start = pat[i];
                    if i + 2 < pat.len() && pat[i + 1] == '-' && pat[i + 2] != ']' {
                        let end = pat[i + 2];
                        if start > end {
                            return None;
                        }
                        ranges.push((start, end));
                        i += 3;
                    } else {
                        ranges.push((start, start));
                        i += 1;
                    }
                }
                if !closed {
                    return None;
                }
                tokens.push(GlobToken::Class { negated, ranges });
            }
            c => {
                tokens.push(GlobToken::Literal(c));
                i += 1;
            }
        }
    }
    Some(tokens)
}

fn match_glob_tokens(tokens: &[GlobToken], text: &[char]) -> bool {
    let (mut ti, mut si) = (0usize, 0usize);
    let mut star_ti: Option<usize> = None;
    let mut star_si = 0usize;

    while si < text.len() {
        if ti < tokens.len() {
            match &tokens[ti] {
                GlobToken::Star => {
                    star_ti = Some(ti);
                    star_si = si;
                    ti += 1;
                    continue;
                }
                GlobToken::Any => {
                    ti += 1;
                    si += 1;
                    continue;
                }
                GlobToken::Literal(c) if *c == text[si] => {
                    ti += 1;
                    si += 1;
                    continue;
                }
                GlobToken::Class { negated, ranges } => {
                    let ch = text[si];
                    let hit = ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&ch));
                    if hit != *negated {
                        ti += 1;
                        si += 1;
                        continue;
                    }
                }
                _ => {}
            }
        }
        if let Some(st) = star_ti {
            star_si += 1;
            si = star_si;
            ti = st + 1;
        } else {
            return false;
        }
    }
    while ti < tokens.len() && matches!(tokens[ti], GlobToken::Star) {
        ti += 1;
    }
    ti == tokens.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn rule(id: &str, label: &str, pattern: &str, dir: &str, enabled: bool) -> TaskRoutingRule {
        TaskRoutingRule {
            id: id.into(),
            label: label.into(),
            pattern: pattern.into(),
            dir: dir.into(),
            enabled,
        }
    }

    #[test]
    fn rules_saved_without_an_id_apply_and_a_broken_rule_is_skipped() {
        let saved = serde_json::json!([
            { "pattern": "*.mkv", "label": "Movies", "dir": "/Movies", "enabled": true },
            { "pattern": "*.iso" },
            { "id": "own", "pattern": "*.mp3", "dir": "/Music" },
        ]);
        let rules = parse_rules(&saved);
        let ids: Vec<&str> = rules.iter().map(|rule| rule.id.as_str()).collect();
        assert_eq!(ids, ["rule-1", "own"]);
        let movie = resolve_routing(&rules, "film.mkv", "/Downloads", &HashMap::new());
        assert_eq!(movie.dir, "/Movies");
        assert_eq!(movie.tag.as_deref(), Some("Movies"));
        let song = resolve_routing(&rules, "song.mp3", "/Downloads", &HashMap::new());
        assert_eq!(song.dir, "/Music");
        assert_eq!(song.tag, None);
        assert!(parse_rules(&Value::Null).is_empty());
    }

    #[test]
    fn parse_rules_trims_ids_and_avoids_fallback_collisions() {
        let saved = serde_json::json!([
            { "pattern": "*.mkv", "dir": "/Movies" },
            { "id": "  rule-1  ", "pattern": "*.mp3", "dir": "/Music" },
            { "id": "   ", "pattern": "*.zip", "dir": "/Archives" },
            { "id": "rule-2", "pattern": "*.iso", "dir": "/Images" },
            { "pattern": "*.pdf", "dir": "/Docs" },
        ]);
        let rules = parse_rules(&saved);
        let ids: Vec<&str> = rules.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["rule-3", "rule-1", "rule-4", "rule-2", "rule-5"]);
    }

    #[test]
    fn custom_rule_wins_over_default() {
        let rules = vec![rule("r1", "Movies", "*.mkv", "/Movies", true)];
        let cats = HashMap::new();
        let dec = resolve_routing(&rules, "movie.mkv", "/Downloads", &cats);
        assert_eq!(dec.tag, Some("Movies".into()));
        assert_eq!(dec.dir, "/Movies");
    }

    #[test]
    fn category_fallback_when_no_rule_matches() {
        let rules: Vec<TaskRoutingRule> = vec![];
        let mut cats = HashMap::new();
        cats.insert("music".into(), "/Music".into());
        let dec = resolve_routing(&rules, "song.mp3", "/Downloads", &cats);
        assert_eq!(dec.tag, Some("music".into()));
        assert_eq!(dec.dir, "/Music");
    }

    #[test]
    fn default_when_nothing_matches() {
        let rules: Vec<TaskRoutingRule> = vec![];
        let cats = HashMap::new();
        let dec = resolve_routing(&rules, "unknown.xyz", "/Downloads", &cats);
        assert_eq!(dec.tag, None);
        assert_eq!(dec.dir, "/Downloads");
    }

    #[test]
    fn first_match_wins() {
        let rules = vec![
            rule("r1", "Movies", "*.mkv", "/Movies", true),
            rule("r2", "Video", "*.mkv", "/Video", true),
        ];
        let cats = HashMap::new();
        let dec = resolve_routing(&rules, "movie.mkv", "/Downloads", &cats);
        assert_eq!(dec.tag, Some("Movies".into()));
        assert_eq!(dec.dir, "/Movies");
    }

    #[test]
    fn part_suffix_is_stripped_only_on_request() {
        let rules = vec![rule("r1", "Movies", "*.mkv", "/Movies", true)];
        let mut cats = HashMap::new();
        cats.insert("music".into(), "/Music".into());
        let dec = resolve_routing(
            &rules,
            strip_part_suffix("movie.mkv.part"),
            "/Downloads",
            &cats,
        );
        assert_eq!(dec.dir, "/Movies");
        let dec = resolve_routing(&[], strip_part_suffix("song.mp3.part"), "/Downloads", &cats);
        assert_eq!(dec.dir, "/Music");
        assert_eq!(strip_part_suffix(".part"), ".part");
        let rules = vec![rule("r2", "Parts", "*.part", "/Parts", true)];
        let dec = resolve_routing(&rules, "movie.mkv.part", "/Downloads", &cats);
        assert_eq!(dec.dir, "/Parts");
    }

    #[test]
    fn disabled_rule_skipped() {
        let rules = vec![rule("r1", "Movies", "*.mkv", "/Movies", false)];
        let cats = HashMap::new();
        let dec = resolve_routing(&rules, "movie.mkv", "/Downloads", &cats);
        assert_eq!(dec.tag, None);
        assert_eq!(dec.dir, "/Downloads");
    }

    #[test]
    fn custom_rule_wins_over_category() {
        let rules = vec![rule("r1", "ISO", "*.iso", "/ISO", true)];
        let mut cats = HashMap::new();
        cats.insert("compressed".into(), "/Compressed".into());
        let dec = resolve_routing(&rules, "image.iso", "/Downloads", &cats);
        assert_eq!(dec.tag, Some("ISO".into()));
        assert_eq!(dec.dir, "/ISO");
    }

    #[test]
    fn glob_prefix_match() {
        let rules = vec![rule("r1", "Movie", "*movie*", "/Movies", true)];
        let cats = HashMap::new();
        let dec = resolve_routing(&rules, "my-movie-file.txt", "/Downloads", &cats);
        assert_eq!(dec.tag, Some("Movie".into()));
        assert_eq!(dec.dir, "/Movies");
    }

    #[test]
    fn invalid_glob_pattern_is_skipped() {
        let rules = vec![rule("r1", "Bad", "[invalid", "/Bad", true)];
        let cats = HashMap::new();
        let dec = resolve_routing(&rules, "file.txt", "/Downloads", &cats);
        assert_eq!(dec.tag, None);
        assert_eq!(dec.dir, "/Downloads");
    }

    #[test]
    fn glob_match_is_case_insensitive() {
        let rules = vec![rule("r1", "Movie", "*.mkv", "/Movies", true)];
        let cats = HashMap::new();
        let dec = resolve_routing(&rules, "My.Video.MKV", "/Downloads", &cats);
        assert_eq!(dec.tag, Some("Movie".into()));
        assert_eq!(dec.dir, "/Movies");
    }
}
