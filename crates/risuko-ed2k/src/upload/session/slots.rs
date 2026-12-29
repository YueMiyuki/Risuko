use tokio::time::Instant;

use super::super::queue::{Admission, Waiter};
use super::super::slot::{SessionCmd, Slot, SlotId};
use super::Session;
use crate::protocol::*;

// what one connection does with the upload slot
impl Session {
    pub(super) async fn on_slot_request(&mut self, hash: [u8; 16]) -> bool {
        let Some(file) = self.shareable(&hash) else {
            return self.send(build_no_file(&hash)).await;
        };
        let Some(peer) = &self.peer else {
            return false;
        };
        if file.is_large() && !peer.large_files {
            return true;
        }
        let (user, ext, dial) = (peer.user, peer.ext, peer.dial);
        if let Some(slot) = &self.slot {
            if slot.file.hash() == hash {
                return self.send(build_slot_given()).await;
            }
            self.end_slot();
        }
        let waiter = Waiter {
            user,
            file: hash,
            dial,
            session: Some(self.id),
            seen: Instant::now(),
        };
        let admission = self.shared.queue.lock().request(waiter);
        let ok = match admission {
            Admission::Granted => self.start_slot(hash).await,
            Admission::Queued(rank) if ext => self.send(build_queue_ranking(rank)).await,
            Admission::Queued(_) | Admission::Full => true,
        };
        self.shared.dispatch();
        ok
    }

    pub(super) async fn command(&mut self, cmd: SessionCmd) -> bool {
        let Some(peer) = &self.peer else {
            return false;
        };
        match cmd {
            SessionCmd::Grant(file) => {
                if !self.shared.queue.lock().holds_slot(&peer.user, self.id) {
                    return true;
                }
                self.start_slot(file).await
            }
            SessionCmd::Rotate(id) => self.rotate(id).await,
            SessionCmd::Revoke(id) => self.revoke(id).await,
            SessionCmd::Failed(id) => {
                if !self.is_current_slot(id) {
                    return true;
                }
                self.end_slot();
                false
            }
        }
    }

    fn is_current_slot(&self, id: SlotId) -> bool {
        self.slot.as_ref().is_some_and(|slot| slot.id == id)
    }

    pub(super) async fn check_slot(&mut self, now: Instant) -> bool {
        let (Some(slot), Some(peer)) = (&self.slot, &self.peer) else {
            return true;
        };
        let id = slot.id;
        let (held, expired) = {
            let mut queue = self.shared.queue.lock();
            let held = queue.holds_slot(&peer.user, self.id);
            (held, held && queue.record_sent(&peer.user, 0, now))
        };
        if !held || slot.file.is_withdrawn() || slot.is_stalled(now) {
            return self.revoke(id).await;
        }
        if expired {
            return self.rotate(id).await;
        }
        true
    }

    async fn revoke(&mut self, id: SlotId) -> bool {
        if !self.is_current_slot(id) {
            return true;
        }
        self.end_slot();
        self.send(build_slot_taken()).await
    }

    async fn rotate(&mut self, id: SlotId) -> bool {
        let (Some(slot), Some(peer)) = (&self.slot, &self.peer) else {
            return true;
        };
        if slot.id != id {
            return true;
        }
        let ext = peer.ext;
        let waiter = Waiter {
            user: peer.user,
            file: slot.file.hash(),
            dial: peer.dial,
            session: Some(self.id),
            seen: Instant::now(),
        };
        self.slot = None;
        let rank = self.shared.queue.lock().requeue(waiter);
        self.shared.dispatch();
        if !self.send(build_slot_taken()).await {
            return false;
        }
        match rank {
            Some(rank) if ext => self.send(build_queue_ranking(rank)).await,
            _ => true,
        }
    }

    pub(super) async fn start_slot(&mut self, hash: [u8; 16]) -> bool {
        let Some(file) = self.shareable(&hash) else {
            self.end_slot();
            return self.send(build_no_file(&hash)).await;
        };
        let Some(peer) = &self.peer else {
            return false;
        };
        self.slot = Some(Slot::start(
            self.shared.clone(),
            self.id,
            peer.user,
            file,
            self.out.clone(),
            self.cmd_tx.clone(),
        ));
        self.send(build_slot_given()).await
    }

    pub(super) fn end_slot(&mut self) {
        let Some(peer) = &self.peer else {
            return;
        };
        let held = self.shared.queue.lock().holds_slot(&peer.user, self.id);
        self.slot = None;
        if held && self.shared.queue.lock().release(&peer.user) {
            self.shared.dispatch();
        }
    }

    pub(super) async fn on_request_parts(&mut self, payload: &[u8], wide: bool) -> bool {
        let Some(slot) = &self.slot else {
            return true;
        };
        let Some((hash, ranges)) = parse_request_parts(payload, wide) else {
            return true;
        };
        if hash != slot.file.hash() {
            return true;
        }
        if slot.file.is_withdrawn() {
            return self.revoke(slot.id).await;
        }
        slot.request(ranges);
        true
    }
}
