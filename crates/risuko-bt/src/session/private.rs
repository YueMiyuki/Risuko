use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use risuko_util::sync::Mutex;

use crate::core::Id20;
use crate::dht::Dht;

#[derive(Default)]
struct Owners {
    count: usize,
    dhts: Vec<std::sync::Weak<Dht>>,
}

// Process-wide: the DHT is shared between sessions, so a hash stays private until
// its last torrent anywhere is gone
static OWNERS: LazyLock<Mutex<HashMap<Id20, Owners>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn hide(owners: &mut Owners, hash: Id20, dht: &Arc<Dht>) {
    let weak = Arc::downgrade(dht);
    if !owners.dhts.iter().any(|known| known.ptr_eq(&weak)) {
        owners.dhts.push(weak);
    }
    dht.set_private(hash, true);
}

pub(super) struct PrivateClaim(Vec<Id20>);

impl PrivateClaim {
    pub(super) fn new(dht: Option<&Arc<Dht>>, hashes: Vec<Id20>) -> Self {
        let mut all = OWNERS.lock();
        for hash in &hashes {
            let owners = all.entry(*hash).or_default();
            owners.count += 1;
            if let Some(dht) = dht {
                hide(owners, *hash, dht);
            }
        }
        Self(hashes)
    }

    pub(super) fn mark(&self, dht: &Arc<Dht>) {
        let mut all = OWNERS.lock();
        for hash in &self.0 {
            if let Some(owners) = all.get_mut(hash) {
                hide(owners, *hash, dht);
            }
        }
    }
}

impl Drop for PrivateClaim {
    fn drop(&mut self) {
        let mut all = OWNERS.lock();
        for hash in &self.0 {
            let Some(owners) = all.get_mut(hash) else {
                continue;
            };
            owners.count -= 1;
            if owners.count > 0 {
                continue;
            }
            for dht in all.remove(hash).into_iter().flat_map(|o| o.dhts) {
                if let Some(dht) = dht.upgrade() {
                    dht.set_private(*hash, false);
                }
            }
        }
    }
}
