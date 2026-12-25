pub(super) fn insert_range(ranges: &mut Vec<(u64, u64)>, s: u64, e: u64) -> u64 {
    if let Some(last) = ranges.last_mut() {
        if s == last.1 {
            last.1 = e;
            return e - s;
        }
        if s > last.1 {
            ranges.push((s, e));
            return e - s;
        }
    } else {
        ranges.push((s, e));
        return e - s;
    }
    let pos = ranges.partition_point(|&(_, b)| b < s);
    if pos < ranges.len() && ranges[pos].0 > e {
        ranges.insert(pos, (s, e));
        return e - s;
    }
    let mut ns = s;
    let mut ne = e;
    let mut overlap = 0u64;
    let mut end_idx = pos;
    while end_idx < ranges.len() && ranges[end_idx].0 <= e {
        let (a, b) = ranges[end_idx];
        overlap += b.min(e).saturating_sub(a.max(s));
        ns = ns.min(a);
        ne = ne.max(b);
        end_idx += 1;
    }
    ranges[pos] = (ns, ne);
    if end_idx > pos + 1 {
        ranges.drain(pos + 1..end_idx);
    }
    (e - s) - overlap
}

pub(super) fn covers(ranges: &[(u64, u64)], s: u64, e: u64) -> bool {
    let pos = ranges.partition_point(|&(_, b)| b < e);
    ranges.get(pos).is_some_and(|&(a, b)| a <= s && b >= e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_range_counts_only_new_bytes() {
        let mut ranges = Vec::new();
        assert_eq!(insert_range(&mut ranges, 10, 20), 10);
        assert_eq!(insert_range(&mut ranges, 30, 40), 10);
        assert_eq!(insert_range(&mut ranges, 0, 5), 5);
        assert_eq!(insert_range(&mut ranges, 15, 35), 10);
        assert_eq!(ranges, [(0, 5), (10, 40)]);
        assert!(covers(&ranges, 12, 40));
        assert!(!covers(&ranges, 4, 11));
    }
}
