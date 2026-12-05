pub fn build_outs(count: usize, out: &str) -> Vec<String> {
    if count == 0 || out.is_empty() {
        return Vec::new();
    }
    if count == 1 {
        return vec![out.to_string()];
    }
    let Some((open, close)) = find_pattern_span(out) else {
        return Vec::new();
    };
    let rule = out[open + 1..close].trim();
    if rule.is_empty() {
        return Vec::new();
    }

    let (init, step, width) = parse_rule(rule);
    let prefix = &out[..open];
    let suffix = &out[close + 1..];

    let mut result = Vec::with_capacity(count);
    for i in 0..count {
        let idx = i64::try_from(i).unwrap_or(i64::MAX);
        let value = init.saturating_add(step.saturating_mul(idx));
        let formatted = if value < 0 {
            format!(
                "-{:0width$}",
                value.unsigned_abs(),
                width = width.saturating_sub(1)
            )
        } else {
            format!("{value:0width$}")
        };
        result.push(format!("{prefix}{formatted}{suffix}"));
    }
    result
}

fn find_pattern_span(out: &str) -> Option<(usize, usize)> {
    let bytes = out.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'(' {
            let Some(rel_close) = out[idx + 1..].find(')') else {
                break;
            };
            let close = idx + 1 + rel_close;
            let inner = &out[idx + 1..close];
            if let Some(nested) = inner.find('(') {
                idx = idx + 1 + nested;
                continue;
            }
            if inner.contains('+') || inner.contains('-') {
                return Some((idx, close));
            }
            idx = close + 1;
            continue;
        }
        idx += 1;
    }
    None
}

fn split_rule_op(rule: &str) -> Option<(&str, char, &str)> {
    let trimmed = rule.trim();
    if trimmed.is_empty() {
        return None;
    }
    let start = if trimmed.starts_with(['+', '-']) {
        1
    } else {
        0
    };
    if let Some(rel) = trimmed[start..].find('+') {
        let pos = start + rel;
        return Some((trimmed[..pos].trim(), '+', trimmed[pos + 1..].trim()));
    }
    if let Some(rel) = trimmed[start..].find('-') {
        let pos = start + rel;
        return Some((trimmed[..pos].trim(), '-', trimmed[pos + 1..].trim()));
    }
    if let Some((left, right)) = trimmed.split_once('+') {
        return Some((left.trim(), '+', right.trim()));
    }
    if let Some((left, right)) = trimmed.split_once('-') {
        return Some((left.trim(), '-', right.trim()));
    }
    None
}

fn parse_rule(rule: &str) -> (i64, i64, usize) {
    let Some((left, op, right)) = split_rule_op(rule) else {
        return (1, 1, 1);
    };
    let width = left.len().max(1);
    let init = left.parse::<i64>().unwrap_or(1);
    let step = right.parse::<i64>().ok().filter(|v| *v != 0).unwrap_or(1);
    let signed_step = if op == '-' {
        step.saturating_neg()
    } else {
        step
    };
    (init, signed_step, width)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_ascending_and_descending_padded_names() {
        assert_eq!(
            build_outs(3, "ep-(01+1).mp4"),
            vec!["ep-01.mp4", "ep-02.mp4", "ep-03.mp4"]
        );
        assert_eq!(
            build_outs(3, "part-(10-2).bin"),
            vec!["part-10.bin", "part-08.bin", "part-06.bin"]
        );
        assert_eq!(build_outs(1, "single.zip"), vec!["single.zip"]);
        assert!(build_outs(3, "no-pattern.zip").is_empty());
    }

    #[test]
    fn handles_prior_parens_whitespace_and_i64_min_without_panic() {
        assert_eq!(
            build_outs(3, "(2020)_(01+1).mp4"),
            vec!["(2020)_01.mp4", "(2020)_02.mp4", "(2020)_03.mp4"]
        );
        assert_eq!(
            build_outs(3, "ep-(5 + 1).mkv"),
            vec!["ep-5.mkv", "ep-6.mkv", "ep-7.mkv"]
        );
        let min_step = build_outs(3, &format!("f-(0-{}).bin", i64::MIN));
        assert_eq!(min_step.len(), 3);
        let min_init = build_outs(3, &format!("f-({}-1).bin", i64::MIN));
        assert_eq!(min_init.len(), 3);
    }
}
