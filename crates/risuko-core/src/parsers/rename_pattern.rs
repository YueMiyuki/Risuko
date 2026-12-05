pub fn build_outs(count: usize, out: &str) -> Vec<String> {
    if count == 0 || out.is_empty() {
        return Vec::new();
    }
    if count == 1 {
        return vec![out.to_string()];
    }
    let Some(open) = out.find('(') else {
        return Vec::new();
    };
    let Some(rel_close) = out[open + 1..].find(')') else {
        return Vec::new();
    };
    let close = open + 1 + rel_close;
    let rule = &out[open + 1..close];
    if rule.is_empty() {
        return Vec::new();
    }

    let (init, step, width) = parse_rule(rule);
    let prefix = &out[..open];
    let suffix = &out[close + 1..];

    let mut result = Vec::with_capacity(count);
    for i in 0..count {
        let value = init + step * (i as i64);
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

fn parse_rule(rule: &str) -> (i64, i64, usize) {
    if let Some((left, right)) = rule.split_once('+') {
        let width = left.len().max(1);
        let init = left.parse::<i64>().unwrap_or(1);
        let step = right.parse::<i64>().ok().filter(|v| *v != 0).unwrap_or(1);
        return (init, step, width);
    }
    if let Some((left, right)) = rule.split_once('-') {
        let width = left.len().max(1);
        let init = left.parse::<i64>().unwrap_or(1);
        let step = right.parse::<i64>().ok().filter(|v| *v != 0).unwrap_or(1);
        return (init, -step, width);
    }
    (1, 1, 1)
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
}
