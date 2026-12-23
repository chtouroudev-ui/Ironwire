//! Who may ask a server behind the application now: not too many at once, and one client
//! does not take the places of all others.

use ironwire_web::PeerAddr;
use ironwire_web::settings::optional;
use std::collections::HashMap;
use std::hash::Hash;
use std::io;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// How long one waits for its turn.
pub(crate) const PATIENCE: Duration = Duration::from_secs(5);

/// The setting of how many places one address has, 0 for no limit. Behind a
/// proxy, where `MAX_CONNECTIONS_PER_ADDRESS` is 0, no client has an address of
/// its own, so there is none here either.
pub fn per_address(variable: &impl Fn(&str) -> Option<String>, name: &str, default: usize) -> io::Result<usize> {
    let is_behind_proxy = optional::<usize>(variable, "MAX_CONNECTIONS_PER_ADDRESS")? == Some(0);
    Ok(optional(variable, name)?.unwrap_or(if is_behind_proxy { 0 } else { default }))
}

/// The places of each key that somebody uses or waits for, with how many do.
pub(crate) struct Shares<K>(Mutex<HashMap<K, (Arc<Semaphore>, usize)>>);

/// One of them, until it is dropped.
pub(crate) struct Share<K: Hash + Eq> {
    shares: Arc<Shares<K>>,
    key: K,
    place: Option<OwnedSemaphorePermit>,
}

impl<K> Default for Shares<K> {
    fn default() -> Shares<K> {
        Shares(Mutex::default())
    }
}

impl<K: Hash + Eq + Clone> Shares<K> {
    /// Waits for one of the `limit` places of a key.
    pub async fn enter(self: &Arc<Shares<K>>, key: K, limit: usize) -> Share<K> {
        // Before it waits, so that one who gives up is no longer counted.
        let (mut share, places) = self.count(key, limit);
        share.place = places.acquire_owned().await.ok();
        share
    }

    /// One of them, if nobody has to wait for it.
    pub fn try_enter(self: &Arc<Shares<K>>, key: K, limit: usize) -> Option<Share<K>> {
        let (mut share, places) = self.count(key, limit);
        share.place = Some(places.try_acquire_owned().ok()?);
        Some(share)
    }

    /// Without a place yet, but with the places to take one of.
    fn count(self: &Arc<Shares<K>>, key: K, limit: usize) -> (Share<K>, Arc<Semaphore>) {
        let mut all = self.0.lock().unwrap_or_else(|it| it.into_inner());
        let (places, count) = all.entry(key.clone()).or_insert_with(|| (Arc::new(Semaphore::new(limit)), 0));
        *count += 1;
        (Share { shares: self.clone(), key, place: None }, places.clone())
    }
}

impl<K: Hash + Eq> Drop for Share<K> {
    fn drop(&mut self) {
        let mut all = self.shares.0.lock().unwrap_or_else(|it| it.into_inner());
        if let Some((_, count)) = all.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                all.remove(&self.key);
            }
        }
    }
}

/// The places for requests to a server behind, such as a provider or a directory.
pub struct Turns {
    places: Arc<Semaphore>,
    shares: Arc<Shares<IpAddr>>,
    per_address: usize,
}

/// One of these places, until it is dropped.
#[must_use = "the place is free again when this is dropped"]
pub struct Turn {
    _share: Option<Share<IpAddr>>,
    _place: Option<OwnedSemaphorePermit>,
}

impl Turns {
    /// So many places, and so many of them for one address; 0 is no such limit.
    pub fn new(places: usize, per_address: usize) -> Turns {
        Turns { places: Arc::new(Semaphore::new(places)), shares: Arc::default(), per_address }
    }

    /// Waits for a place. `None` if that takes longer than `patience`. Without a `peer`,
    /// only all places together count.
    pub async fn wait(&self, peer: Option<PeerAddr>, patience: Duration) -> Option<Turn> {
        let wait = async {
            // First its own, so that one address has few in the queue of all.
            let share = match peer {
                Some(peer) if self.per_address > 0 => Some(self.shares.enter(peer.network(), self.per_address).await),
                _ => None,
            };
            Turn { _place: self.places.clone().acquire_owned().await.ok(), _share: share }
        };
        tokio::time::timeout(patience, wait).await.ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_address_has_its_places() {
        let shares = Arc::new(Shares::default());
        let soon = Duration::from_millis(20);
        let all = [shares.enter(1, 2).await, shares.enter(1, 2).await];
        // Those that give up leave nothing behind.
        for _ in 0..3 {
            assert!(tokio::time::timeout(soon, shares.enter(1, 2)).await.is_err());
        }
        assert_eq!(shares.0.lock().unwrap()[&1].1, 2);
        drop(shares.enter(2, 2).await);
        assert!(shares.try_enter(1, 2).is_none() && shares.try_enter(2, 2).is_some());
        assert_eq!(shares.0.lock().unwrap().len(), 1);
        let [first, second] = all;
        drop(first);
        let third = tokio::time::timeout(soon, shares.enter(1, 2)).await.unwrap();
        assert!(tokio::time::timeout(soon, shares.enter(1, 2)).await.is_err());
        drop((second, third));
        assert!(shares.0.lock().unwrap().is_empty());
    }

    #[test]
    fn no_places_of_addresses_behind_a_proxy() {
        let read = |given: &[(&str, &str)]| {
            let given: HashMap<&str, &str> = given.iter().copied().collect();
            per_address(&|name: &str| given.get(name).map(|it| it.to_string()), "SIGN_INS_PER_ADDRESS", 4).unwrap()
        };
        assert_eq!(read(&[]), 4);
        assert_eq!(read(&[("MAX_CONNECTIONS_PER_ADDRESS", "50")]), 4);
        assert_eq!(read(&[("MAX_CONNECTIONS_PER_ADDRESS", "0")]), 0);
        assert_eq!(read(&[("MAX_CONNECTIONS_PER_ADDRESS", "0"), ("SIGN_INS_PER_ADDRESS", "9")]), 9);
    }
}
