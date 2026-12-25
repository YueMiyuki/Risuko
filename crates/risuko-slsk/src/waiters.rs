use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Mutex, MutexGuard, PoisonError};

use tokio::sync::oneshot;

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// Requests that a later message from the server or a peer answers
pub(crate) struct Waiters<K, V>(Mutex<HashMap<K, oneshot::Sender<V>>>);

impl<K, V> Default for Waiters<K, V> {
    fn default() -> Self {
        Self(Mutex::new(HashMap::new()))
    }
}

pub(crate) struct Waiting<'a, K: Eq + Hash, V> {
    waiters: &'a Waiters<K, V>,
    key: K,
    pub answer: oneshot::Receiver<V>,
}

impl<K: Eq + Hash, V> Drop for Waiting<'_, K, V> {
    fn drop(&mut self) {
        lock(&self.waiters.0).remove(&self.key);
    }
}

impl<K: Eq + Hash + Clone, V> Waiters<K, V> {
    pub fn wait(&self, key: K) -> Waiting<'_, K, V> {
        let (tx, answer) = oneshot::channel();
        lock(&self.0).insert(key.clone(), tx);
        Waiting {
            waiters: self,
            key,
            answer,
        }
    }

    pub fn answer(&self, key: &K, value: V) -> bool {
        lock(&self.0)
            .remove(key)
            .is_some_and(|tx| tx.send(value).is_ok())
    }

    pub fn answer_all(&self, matches: impl Fn(&K) -> bool, value: V)
    where
        V: Copy,
    {
        for (_, tx) in lock(&self.0).extract_if(|key, _| matches(key)) {
            let _ = tx.send(value);
        }
    }

    pub fn is_waiting(&self, matches: impl Fn(&K) -> bool) -> bool {
        lock(&self.0).keys().any(matches)
    }

    pub fn forget(&self, key: &K) {
        lock(&self.0).remove(key);
    }

    pub fn clear(&self) {
        lock(&self.0).clear();
    }
}
