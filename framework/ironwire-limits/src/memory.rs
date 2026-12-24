//! Who has sent how much, in the memory of this instance.

use crate::rate::Rate;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

/// A client: a hash, so that all are as long, whatever they call themselves.
pub(crate) type Id = [u8; 16];

/// The first time to look for clients that need no entry.
const FEW: usize = 1024;

pub(crate) struct Memory {
    begin: Instant,
    /// How many clients at most.
    room: usize,
    clients: Mutex<Clients>,
}

struct Clients {
    /// Until when each is busy: `Rate::take`. One that no longer is needs no entry.
    busy: HashMap<Id, u64>,
    /// With so many, look for those.
    clean_at: usize,
}

impl Memory {
    pub fn new(room: usize) -> Memory {
        assert!(room >= FEW, "a limit needs room for {FEW} clients");
        Memory { begin: Instant::now(), room, clients: Mutex::new(Clients { busy: HashMap::new(), clean_at: FEW }) }
    }

    fn clients(&self) -> MutexGuard<'_, Clients> {
        self.clients.lock().unwrap_or_else(|it| it.into_inner())
    }

    /// Counts a request, or says how long to wait, in microseconds.
    pub fn take(&self, id: Id, rate: Rate) -> Result<(), u64> {
        let mut clients = self.clients();
        // Under the lock, so that it never goes back.
        let now = self.begin.elapsed().as_micros() as u64;
        if clients.busy.len() >= clients.clean_at && !clients.busy.contains_key(&id) {
            clients.clean(now, self.room);
        }
        let busy = clients.busy.get(&id).copied().unwrap_or(0);
        clients.busy.insert(id, rate.take(busy, now)?);
        Ok(())
    }
}

impl Clients {
    /// Takes away who is not busy. If that is not enough, also half of the others, those who
    /// have sent the least: they can send all at once again, and those who sent too much not.
    fn clean(&mut self, now: u64, room: usize) {
        self.busy.retain(|_, busy| *busy > now);
        let keep = room / 2;
        if self.busy.len() > keep {
            let mut all: Vec<u64> = self.busy.values().copied().collect();
            let (_, &mut least, more) = all.select_nth_unstable(self.busy.len() - keep);
            // Of those with exactly that much, only as many as there is room for.
            let mut equal = keep - more.iter().filter(|it| **it > least).count();
            self.busy.retain(|_, busy| {
                if *busy == least && equal > 0 {
                    equal -= 1;
                    return true;
                }
                *busy > least
            });
            tracing::warn!(clients = self.busy.len(), "a limit has too many clients, and forgot some");
        }
        self.clean_at = (self.busy.len() * 2).clamp(FEW, room);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(number: u128) -> Id {
        number.to_be_bytes()
    }

    #[test]
    fn there_is_no_room_for_all() {
        let (memory, rate) = (Memory::new(5000), Rate::per_hour(10));
        for _ in 0..10 {
            memory.take(id(0), rate).unwrap();
        }
        for number in 1..100_000 {
            memory.take(id(number), rate).unwrap();
            assert!(memory.clients().busy.len() <= 5000);
        }
        assert!(memory.clients().busy.len() >= 2500);
        assert!(memory.take(id(0), rate).is_err(), "who sent too much is not forgotten");
    }

    #[test]
    fn many_with_the_same_time() {
        let mut clients = Clients { busy: (0..5000).map(|it| (id(it), 7)).collect(), clean_at: 0 };
        clients.clean(0, 5000);
        assert_eq!((clients.busy.len(), clients.clean_at), (2500, 5000));
    }

    #[test]
    fn who_is_quiet_needs_no_room() {
        let (memory, rate) = (Memory::new(1 << 20), Rate::per_second(1_000_000));
        for number in 0..50_000 {
            memory.take(id(number), rate).unwrap();
            if number % 1000 == 0 {
                std::thread::sleep(std::time::Duration::from_micros(10));
            }
        }
        assert!(memory.clients().busy.len() <= 2 * FEW, "{}", memory.clients().busy.len());
    }
}
