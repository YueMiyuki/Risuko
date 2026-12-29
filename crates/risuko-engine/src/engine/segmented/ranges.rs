#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct RangeSet(Vec<(u64, u64)>);

impl RangeSet {
    pub(crate) fn insert(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let mut merged = (start, end);
        let mut placed = false;
        let mut out = Vec::with_capacity(self.0.len() + 1);
        for &(a, b) in &self.0 {
            if b < merged.0 {
                out.push((a, b));
            } else if a > merged.1 {
                if !placed {
                    out.push(merged);
                    placed = true;
                }
                out.push((a, b));
            } else {
                merged = (merged.0.min(a), merged.1.max(b));
            }
        }
        if !placed {
            out.push(merged);
        }
        self.0 = out;
    }

    pub(crate) fn remove(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let mut out = Vec::with_capacity(self.0.len() + 1);
        for &(a, b) in &self.0 {
            if b <= start || a >= end {
                out.push((a, b));
                continue;
            }
            if a < start {
                out.push((a, start));
            }
            if b > end {
                out.push((end, b));
            }
        }
        self.0 = out;
    }

    pub(crate) fn overlaps(&self, start: u64, end: u64) -> bool {
        self.0.iter().any(|&(a, b)| a < end && start < b)
    }

    pub(crate) fn covers(&self, start: u64, end: u64) -> bool {
        start >= end || self.0.iter().any(|&(a, b)| a <= start && end <= b)
    }

    pub(crate) fn total(&self) -> u64 {
        self.0.iter().map(|(a, b)| b - a).sum()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn pairs(&self) -> &[(u64, u64)] {
        &self.0
    }

    pub(super) fn gaps(&self, size: u64) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        let mut pos = 0;
        for &(a, b) in &self.0 {
            if pos >= size {
                break;
            }
            if a > pos {
                out.push((pos, a.min(size)));
            }
            pos = pos.max(b);
        }
        if pos < size {
            out.push((pos, size));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_merge_and_report_their_gaps() {
        let mut set = RangeSet::default();
        set.insert(10, 20);
        set.insert(30, 40);
        set.insert(20, 30);
        set.insert(5, 5);
        assert_eq!(set.0, vec![(10, 40)]);
        set.insert(0, 4);
        assert_eq!(set.0, vec![(0, 4), (10, 40)]);
        assert_eq!(set.total(), 34);
        assert_eq!(set.gaps(50), vec![(4, 10), (40, 50)]);
        assert_eq!(RangeSet::default().gaps(8), vec![(0, 8)]);
        assert_eq!(set.gaps(40), vec![(4, 10)]);
    }

    #[test]
    fn ranges_can_be_taken_back_and_asked_about() {
        let mut set = RangeSet::default();
        set.insert(0, 100);
        set.remove(20, 30);
        set.remove(90, 200);
        set.remove(50, 50);
        assert_eq!(set.0, vec![(0, 20), (30, 90)]);
        assert!(set.covers(30, 90) && set.covers(5, 5) && set.covers(0, 20));
        assert!(!set.covers(10, 40) && !set.covers(89, 91));
        set.remove(0, 1000);
        assert!(set.is_empty());
    }
}
