use std::collections::HashSet;
use std::sync::{Arc, Weak};

use risuko_util::sync::Mutex;
use sha1::{Digest, Sha1};

use super::{MAX_INFLIGHT_METADATA, MAX_INFLIGHT_PIECE_LAYERS, META_PIECE_SIZE};
use crate::core::hash::sha256;
use crate::core::{Id20, TorrentInfoHashes};

pub(super) fn info_matches_magnet(info_bytes: &[u8], want: TorrentInfoHashes) -> bool {
    let sha1_ok = want.v1.is_none_or(|v1| {
        Id20::from_slice(Sha1::digest(info_bytes).as_slice()).is_ok_and(|h| h == v1)
    });
    sha1_ok && want.v2.is_none_or(|v2| sha256(info_bytes) == v2)
}

pub(super) struct ByteBudget {
    pub(super) limit: usize,
    pub(super) used: Mutex<usize>,
}

impl ByteBudget {
    pub(super) fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            limit,
            used: Mutex::new(0),
        })
    }

    pub(super) fn reserve(&self, bytes: usize) -> bool {
        let mut used = self.used.lock();
        match used.checked_add(bytes) {
            Some(total) if total <= self.limit => {
                *used = total;
                true
            }
            _ => false,
        }
    }

    pub(super) fn release(&self, bytes: usize) {
        let mut used = self.used.lock();
        *used = used.saturating_sub(bytes);
    }

    pub(super) fn available(&self) -> usize {
        self.limit.saturating_sub(*self.used.lock())
    }
}

pub(super) struct Assembly {
    pub(super) size: usize,
    state: Mutex<AssemblyState>,
}

pub(super) struct AssemblyState {
    pieces: Vec<Option<Vec<u8>>>,
    claimed: Vec<u8>,
    reserved: ReservedBytes,
}

impl Assembly {
    pub(super) fn new(size: usize, budget: Arc<ByteBudget>) -> Self {
        let n = size.div_ceil(META_PIECE_SIZE);
        Self {
            size,
            state: Mutex::new(AssemblyState {
                pieces: vec![None; n],
                claimed: vec![0; n],
                reserved: ReservedBytes::new(budget),
            }),
        }
    }

    pub(super) fn num_pieces(&self) -> usize {
        self.size.div_ceil(META_PIECE_SIZE)
    }

    pub(super) fn piece_len(&self, idx: usize) -> usize {
        if idx + 1 == self.num_pieces() {
            self.size - idx * META_PIECE_SIZE
        } else {
            META_PIECE_SIZE
        }
    }

    pub(super) fn missing_all_in(&self, set: &HashSet<usize>) -> bool {
        let st = self.state.lock();
        st.pieces
            .iter()
            .enumerate()
            .all(|(i, p)| p.is_some() || set.contains(&i))
    }

    pub(super) fn is_complete(&self) -> bool {
        self.state.lock().pieces.iter().all(Option::is_some)
    }

    pub(super) fn claim(&self, n: usize, skip: &HashSet<usize>) -> Vec<usize> {
        let mut st = self.state.lock();
        let mut out = Vec::new();
        for want_unclaimed in [true, false] {
            for idx in 0..st.pieces.len() {
                if out.len() >= n {
                    break;
                }
                if st.pieces[idx].is_none()
                    && !skip.contains(&idx)
                    && !out.contains(&idx)
                    && (st.claimed[idx] == 0) == want_unclaimed
                {
                    out.push(idx);
                }
            }
        }
        for &idx in &out {
            st.claimed[idx] = st.claimed[idx].saturating_add(1);
        }
        out
    }

    pub(super) fn unclaim(&self, idx: usize) {
        let mut st = self.state.lock();
        if let Some(c) = st.claimed.get_mut(idx) {
            *c = c.saturating_sub(1);
        }
    }

    pub(super) fn store(&self, idx: usize, block: &[u8]) -> bool {
        let mut st = self.state.lock();
        let AssemblyState {
            pieces, reserved, ..
        } = &mut *st;
        match pieces.get_mut(idx) {
            Some(slot) if slot.is_none() => {
                if !reserved.reserve(block.len()) {
                    return false;
                }
                *slot = Some(block.to_vec());
                true
            }
            _ => true,
        }
    }

    pub(super) fn assemble(&self) -> Option<Vec<u8>> {
        let st = self.state.lock();
        let mut out = Vec::with_capacity(self.size);
        for p in &st.pieces {
            out.extend_from_slice(p.as_ref()?);
        }
        Some(out)
    }

    pub(super) fn reset(&self) {
        let mut st = self.state.lock();
        st.pieces.iter_mut().for_each(|p| *p = None);
        let held = st.reserved.held;
        st.reserved.release(held);
    }

    pub(super) fn evictable_bytes(&self) -> usize {
        let held = self.state.lock().reserved.held;
        if held >= self.size {
            0
        } else {
            held
        }
    }
}

pub(super) enum Assembled {
    Incomplete,
    Mismatch,
    Verified(Vec<u8>),
}

pub(super) fn assemble_checked(assembly: &Assembly, want: TorrentInfoHashes) -> Assembled {
    match assembly.assemble() {
        None => Assembled::Incomplete,
        Some(bytes) if bytes.len() == assembly.size && info_matches_magnet(&bytes, want) => {
            Assembled::Verified(bytes)
        }
        Some(_) => Assembled::Mismatch,
    }
}

pub(super) struct Claims {
    pub(super) assembly: Arc<Assembly>,
    pub(super) mine: HashSet<usize>,
}

impl Claims {
    pub(super) fn release(&mut self, idx: usize) {
        if self.mine.remove(&idx) {
            self.assembly.unclaim(idx);
        }
    }
}

impl Drop for Claims {
    fn drop(&mut self) {
        for idx in self.mine.drain() {
            self.assembly.unclaim(idx);
        }
    }
}

pub(super) struct MetadataShare {
    current: Mutex<Option<Arc<Assembly>>>,
    live: Mutex<Vec<Weak<Assembly>>>,
    pub(super) budget: Arc<ByteBudget>,
    pub(super) layer_budget: Arc<ByteBudget>,
}

impl Default for MetadataShare {
    fn default() -> Self {
        Self::with_budget(MAX_INFLIGHT_METADATA)
    }
}

impl MetadataShare {
    pub(super) fn with_budget(limit: usize) -> Self {
        Self {
            current: Mutex::default(),
            live: Mutex::default(),
            budget: ByteBudget::new(limit),
            layer_budget: ByteBudget::new(MAX_INFLIGHT_PIECE_LAYERS),
        }
    }

    pub(super) fn private_assembly(&self, size: usize) -> Arc<Assembly> {
        let assembly = Arc::new(Assembly::new(size, self.budget.clone()));
        let mut live = self.live.lock();
        live.retain(|other| other.strong_count() > 0);
        live.push(Arc::downgrade(&assembly));
        assembly
    }

    pub(super) fn attach(&self, size: usize) -> Arc<Assembly> {
        let mut cur = self.current.lock();
        match cur.as_ref() {
            Some(a) if a.size == size => a.clone(),
            Some(_) => self.private_assembly(size),
            None => {
                let a = self.private_assembly(size);
                *cur = Some(a.clone());
                a
            }
        }
    }

    pub(super) fn heaviest_other(&self, requester: &Assembly) -> Option<Arc<Assembly>> {
        self.live
            .lock()
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|other| !std::ptr::eq(Arc::as_ptr(other), requester))
            .map(|other| (other.evictable_bytes(), other))
            .filter(|(held, _)| *held > 0)
            .max_by_key(|(held, _)| *held)
            .map(|(_, other)| other)
    }

    pub(super) fn store(&self, assembly: &Assembly, idx: usize, block: &[u8]) -> bool {
        while !assembly.store(idx, block) {
            let Some(victim) = self.heaviest_other(assembly) else {
                return false;
            };
            victim.reset();
        }
        true
    }
}

pub(super) struct ReservedBytes {
    pub(super) budget: Arc<ByteBudget>,
    pub(super) held: usize,
}

impl ReservedBytes {
    pub(super) fn new(budget: Arc<ByteBudget>) -> Self {
        Self { budget, held: 0 }
    }

    pub(super) fn reserve(&mut self, bytes: usize) -> bool {
        let granted = self.budget.reserve(bytes);
        if granted {
            self.held += bytes;
        }
        granted
    }

    pub(super) fn release(&mut self, bytes: usize) {
        let bytes = bytes.min(self.held);
        self.budget.release(bytes);
        self.held -= bytes;
    }
}

impl Drop for ReservedBytes {
    fn drop(&mut self) {
        self.budget.release(self.held);
    }
}
