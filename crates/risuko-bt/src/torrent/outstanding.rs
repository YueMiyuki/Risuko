use super::*;

#[derive(Default, Debug)]
pub(super) struct OutstandingRequests {
    pub(super) entries: HashMap<(u32, u32), (u32, Instant)>,
    by_piece: HashMap<u32, u32>,
    pub(super) newest_answered: Option<Instant>,
}

impl OutstandingRequests {
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn insert(&mut self, piece: u32, begin: u32, length: u32) {
        let asked = (length, Instant::now());
        if self.entries.insert((piece, begin), asked).is_none() {
            *self.by_piece.entry(piece).or_insert(0) += 1;
        }
    }

    pub(super) fn contains_chunk(&self, piece: u32, begin: u32) -> bool {
        self.entries.contains_key(&(piece, begin))
    }

    pub(super) fn remove_exact(&mut self, piece: u32, begin: u32, length: u32) -> bool {
        if self.entries.get(&(piece, begin)).map(|asked| asked.0) != Some(length) {
            return false;
        }
        self.entries.remove(&(piece, begin));
        self.dec_piece(piece);
        true
    }

    pub(super) fn answer(&mut self, piece: u32, begin: u32, length: u32) -> bool {
        let asked = self.entries.get(&(piece, begin)).map(|asked| asked.1);
        let is_asked = self.remove_exact(piece, begin, length);
        if is_asked {
            self.newest_answered = self.newest_answered.max(asked);
        }
        is_asked
    }

    // Peers answer in order, so a request well before an answered one was skipped
    pub(super) fn skipped(
        &self,
        now: Instant,
        timeout: Duration,
    ) -> impl Iterator<Item = (u32, u32)> + '_ {
        let newest = self.newest_answered;
        self.entries
            .iter()
            .filter(move |(_, (_, asked))| {
                now.saturating_duration_since(*asked) >= timeout
                    && newest.is_some_and(|newest| *asked + ANSWER_ORDER_SLACK < newest)
            })
            .map(|(block, _)| *block)
    }

    pub(super) fn take_overdue(
        &mut self,
        now: Instant,
        patience: impl Fn((u32, u32)) -> Duration,
    ) -> Vec<(u32, u32, u32)> {
        let overdue: Vec<_> = self
            .entries
            .extract_if(|block, (_, asked)| {
                now.saturating_duration_since(*asked) >= patience(*block)
            })
            .map(|((piece, begin), (length, _))| (piece, begin, length))
            .collect();
        for &(piece, _, _) in &overdue {
            self.dec_piece(piece);
        }
        overdue
    }

    pub(super) fn take_piece(&mut self, piece: u32) -> Vec<(u32, u32, u32)> {
        let Some(count) = self.by_piece.remove(&piece) else {
            return Vec::new();
        };
        let mut removed = Vec::with_capacity(count as usize);
        self.entries.retain(|&(p, b), &mut (l, _)| {
            if p == piece {
                removed.push((p, b, l));
                false
            } else {
                true
            }
        });
        removed
    }

    pub(super) fn drain_all(&mut self) -> Vec<(u32, u32, u32)> {
        self.by_piece.clear();
        self.entries
            .drain()
            .map(|((p, b), (l, _))| (p, b, l))
            .collect()
    }

    #[cfg(test)]
    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.by_piece.clear();
    }

    pub(super) fn dec_piece(&mut self, piece: u32) {
        if let std::collections::hash_map::Entry::Occupied(mut e) = self.by_piece.entry(piece) {
            if *e.get() <= 1 {
                e.remove();
            } else {
                *e.get_mut() -= 1;
            }
        }
    }
}

#[cfg(test)]
impl PartialEq<Vec<(u32, u32, u32)>> for OutstandingRequests {
    fn eq(&self, other: &Vec<(u32, u32, u32)>) -> bool {
        if self.entries.len() != other.len() {
            return false;
        }
        other
            .iter()
            .all(|&(p, b, l)| self.entries.get(&(p, b)).is_some_and(|asked| asked.0 == l))
    }
}

#[derive(Default)]
pub(super) struct CanceledRequests {
    keys: HashSet<(u32, u32, u32)>,
    pub(super) order: VecDeque<(u32, u32, u32)>,
}

impl CanceledRequests {
    pub(super) const MAX: usize = 4096;

    pub(super) fn insert(&mut self, key: (u32, u32, u32)) {
        if self.keys.insert(key) {
            self.order.push_back(key);
        }
        while self.keys.len() > Self::MAX {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.keys.remove(&oldest);
        }
        if self.order.len() > 2 * Self::MAX {
            let keys = &self.keys;
            self.order.retain(|key| keys.contains(key));
        }
    }

    pub(super) fn remove(&mut self, key: &(u32, u32, u32)) -> bool {
        self.keys.remove(key)
    }
}
