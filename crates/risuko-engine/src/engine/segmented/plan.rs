use super::RangeSet;

const FIRST_CLAIM: u64 = 512 * 1024;
const MIN_CLAIM: u64 = 256 * 1024;
const CLAIM_SECONDS: u64 = 15;

pub(crate) struct Plan {
    size: u64,
    done: RangeSet,
    busy: Vec<(u64, u64)>,
    grain: u64,
}

impl Plan {
    pub(crate) fn new(size: u64, done: RangeSet) -> Self {
        Self {
            size,
            done,
            busy: Vec::new(),
            grain: 1,
        }
    }

    pub(crate) fn set_grain(&mut self, block: u64) {
        self.grain = block.max(1);
    }

    pub(crate) fn done(&self) -> &RangeSet {
        &self.done
    }

    pub(crate) fn find(
        &self,
        max: u64,
        available: Option<&RangeSet>,
        at: Option<u64>,
    ) -> Option<(u64, u64)> {
        let mut taken = self.done.clone();
        for &(a, b) in &self.busy {
            taken.insert(a, b);
        }
        // ending on a hash block leaves one sender to blame for it
        let cut = |from: u64, limit: u64| {
            let end = limit.min(from + max);
            let aligned = end - end % self.grain;
            if end < limit && aligned > from {
                aligned
            } else {
                end
            }
        };
        for (gap_start, gap_end) in taken.gaps(self.size) {
            let start = match at {
                Some(pos) if pos >= gap_start && pos < gap_end => pos,
                Some(_) => continue,
                None => gap_start,
            };
            let Some(ranges) = available else {
                return Some((start, cut(start, gap_end)));
            };
            for &(a, b) in ranges.pairs() {
                let from = start.max(a);
                let to = gap_end.min(b);
                if from >= to {
                    continue;
                }
                if at.is_some() && from != start {
                    break;
                }
                return Some((from, cut(from, to)));
            }
        }
        None
    }

    pub(crate) fn claim(
        &mut self,
        max: u64,
        available: Option<&RangeSet>,
        at: Option<u64>,
    ) -> Option<(u64, u64)> {
        let found = self.find(max, available, at)?;
        self.busy.push(found);
        Some(found)
    }

    pub(crate) fn claim_paced(
        &mut self,
        rate: Option<u64>,
        max: u64,
        available: Option<&RangeSet>,
        at: Option<u64>,
    ) -> Option<(u64, u64)> {
        let want = rate.map_or(FIRST_CLAIM, |rate| {
            rate.saturating_mul(CLAIM_SECONDS).max(MIN_CLAIM)
        });
        let want = (want - want % self.grain).max(self.grain);
        self.claim(want.min(max), available, at)
    }

    pub(crate) fn settle(&mut self, claim: (u64, u64), received: u64) {
        if let Some(index) = self.busy.iter().position(|held| *held == claim) {
            self.busy.swap_remove(index);
        }
        self.done
            .insert(claim.0, claim.0 + received.min(claim.1 - claim.0));
    }

    pub(crate) fn clear(&mut self) {
        self.done = RangeSet::default();
    }

    pub(crate) fn unsettle(&mut self, start: u64, end: u64) {
        self.done.remove(start, end);
    }

    pub(crate) fn complete(&self) -> bool {
        self.done.total() >= self.size
    }

    pub(crate) fn restart_alone(&mut self, claim: (u64, u64), max: u64) -> Option<(u64, u64)> {
        if self.busy.len() != 1 || self.busy[0] != claim {
            return None;
        }
        self.done = RangeSet::default();
        let fresh = (0, self.size.min(max));
        self.busy[0] = fresh;
        Some(fresh)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_byte_range_taken_back_is_claimed_again() {
        let mut plan = Plan::new(100, RangeSet::default());
        let claim = plan.claim(100, None, None).unwrap();
        plan.settle(claim, 100);
        assert!(plan.complete());
        plan.unsettle(40, 60);
        assert!(!plan.complete());
        assert_eq!(plan.claim(100, None, None), Some((40, 60)));
    }

    #[test]
    fn claims_skip_finished_and_held_bytes_and_respect_what_a_source_has() {
        let mut plan = Plan::new(100, RangeSet::default());
        plan.done.insert(0, 10);
        assert_eq!(plan.claim(20, None, None), Some((10, 30)));
        assert_eq!(plan.claim(20, None, None), Some((30, 50)));
        let mut partial = RangeSet::default();
        partial.insert(60, 70);
        assert_eq!(plan.claim(20, Some(&partial), None), Some((60, 70)));
        assert_eq!(plan.claim(20, Some(&partial), None), None);
        assert_eq!(plan.claim(20, None, Some(0)), None);
        assert_eq!(plan.claim(20, None, Some(50)), Some((50, 60)));
        plan.settle((10, 30), 5);
        assert_eq!(plan.done.pairs(), [(0, 15)]);
        assert_eq!(plan.claim(100, None, None), Some((15, 30)));
        assert!(!plan.complete());
    }

    #[test]
    fn a_whole_file_reply_restarts_only_when_nothing_else_is_in_flight() {
        let mut plan = Plan::new(100, RangeSet::default());
        plan.done.insert(0, 40);
        let mine = plan.claim(20, None, None).unwrap();
        let other = plan.claim(20, None, None).unwrap();
        assert_eq!(plan.restart_alone(mine, 20), None);
        plan.settle(other, 20);
        assert_eq!(plan.restart_alone(mine, 20), Some((0, 20)));
        assert!(plan.done.is_empty());
    }

    #[test]
    fn a_claim_is_sized_to_what_the_source_delivers() {
        const MIB: u64 = 1 << 20;
        let first = |rate, grain| {
            let mut plan = Plan::new(64 * MIB, RangeSet::default());
            plan.set_grain(grain);
            plan.claim_paced(rate, 4 * MIB, None, None).unwrap().1
        };
        assert_eq!(first(None, 1), MIB / 2);
        assert_eq!(first(Some(5_000), 1), MIB / 4);
        assert_eq!(first(Some(100_000), 1), 1_500_000);
        assert_eq!(first(Some(u64::MAX), 1), 4 * MIB);
        assert_eq!(first(Some(5_000), MIB), MIB);
        assert_eq!(first(Some(100_000), MIB), MIB);
        assert_eq!(first(None, 8 * MIB), 4 * MIB);
    }

    #[test]
    fn a_claim_ends_on_a_hash_block_where_it_can() {
        let mut plan = Plan::new(100, RangeSet::default());
        plan.done.insert(0, 5);
        plan.set_grain(16);
        assert_eq!(plan.claim(40, None, None), Some((5, 32)));
        assert_eq!(plan.claim(40, None, None), Some((32, 64)));
        assert_eq!(plan.claim(8, None, None), Some((64, 72)));
        assert_eq!(plan.claim(40, None, None), Some((72, 100)));
    }
}
