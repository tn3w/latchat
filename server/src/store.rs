use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use latchat_wire::{Address, BLOB_SIZE, Outcome, ReadKey, address_of};

const LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const MAX_BLOBS_PER_MAILBOX: usize = 1_000;

struct Stored {
    id: u64,
    expires: Instant,
    blob: Box<[u8]>,
}

pub type Delivered = HashMap<u64, Address>;

pub struct Store {
    capacity: usize,
    mailboxes: HashMap<Address, VecDeque<Stored>>,
    blobs: usize,
}

impl Store {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            mailboxes: HashMap::new(),
            blobs: 0,
        }
    }

    pub fn put(&mut self, address: Address, blob: Vec<u8>, now: Instant) -> Outcome {
        if self.blobs >= self.capacity || blob.len() != BLOB_SIZE {
            return Outcome::Full;
        }

        let mailbox = self.mailboxes.entry(address).or_default();
        if mailbox.len() >= MAX_BLOBS_PER_MAILBOX {
            return Outcome::Full;
        }

        mailbox.push_back(Stored {
            id: rand::random(),
            expires: now + LIFETIME,
            blob: blob.into(),
        });
        self.blobs += 1;
        Outcome::Stored
    }

    pub fn take(
        &mut self,
        keys: &[ReadKey],
        acknowledged: &[u64],
        delivered: &mut Delivered,
    ) -> Outcome {
        for id in acknowledged {
            if let Some(address) = delivered.remove(id) {
                self.retain(&address, |stored| stored.id != *id);
            }
        }

        let addresses: Vec<Address> = keys.iter().map(address_of).collect();
        let mut waiting = addresses
            .iter()
            .filter_map(|address| Some((address, self.mailboxes.get(address)?)))
            .flat_map(|(address, mailbox)| {
                mailbox.iter().map(move |stored| (address, stored))
            })
            .filter(|(_, stored)| !delivered.contains_key(&stored.id));
        let Some((address, stored)) = waiting.next() else {
            return Outcome::Empty;
        };

        let outcome = Outcome::Blob {
            id: stored.id,
            address: *address,
            remaining: waiting.count() as u32,
            blob: stored.blob.to_vec(),
        };
        delivered.insert(stored.id, *address);
        outcome
    }

    pub fn remove_expired(&mut self, now: Instant) {
        let addresses: Vec<Address> = self.mailboxes.keys().copied().collect();
        for address in addresses {
            self.retain(&address, |stored| stored.expires > now);
        }
    }

    fn retain(&mut self, address: &Address, keep: impl Fn(&Stored) -> bool) {
        let Some(mailbox) = self.mailboxes.get_mut(address) else {
            return;
        };

        let before = mailbox.len();
        mailbox.retain(keep);
        self.blobs -= before - mailbox.len();

        if mailbox.is_empty() {
            self.mailboxes.remove(address);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: ReadKey = [1; 32];
    const CAPACITY: usize = 2_000;

    fn blob(fill: u8) -> Vec<u8> {
        vec![fill; BLOB_SIZE]
    }

    fn id_of(outcome: Outcome) -> u64 {
        match outcome {
            Outcome::Blob { id, .. } => id,
            other => panic!("expected a blob, got {other:?}"),
        }
    }

    #[test]
    fn delivers_in_order_and_deletes_only_after_acknowledgement() {
        let mut store = Store::new(CAPACITY);
        let now = Instant::now();
        store.put(address_of(&KEY), blob(1), now);
        store.put(address_of(&KEY), blob(2), now);

        let mut connection = Delivered::new();
        let first = id_of(store.take(&[KEY], &[], &mut connection));
        let second = id_of(store.take(&[KEY], &[], &mut connection));
        assert_ne!(first, second);
        assert_eq!(
            store.take(&[KEY], &[first], &mut connection),
            Outcome::Empty
        );

        let mut reconnected = Delivered::new();
        assert_eq!(id_of(store.take(&[KEY], &[], &mut reconnected)), second);
        store.take(&[KEY], &[second], &mut reconnected);
        assert_eq!(store.blobs, 0);
        assert!(store.mailboxes.is_empty());
    }

    #[test]
    fn acknowledges_mailboxes_that_are_no_longer_read() {
        let mut store = Store::new(CAPACITY);
        store.put(address_of(&KEY), blob(1), Instant::now());

        let mut connection = Delivered::new();
        let id = id_of(store.take(&[KEY], &[], &mut connection));
        store.take(&[], &[id], &mut connection);
        assert_eq!(store.blobs, 0);
    }

    #[test]
    fn the_address_alone_cannot_read_or_delete() {
        let mut store = Store::new(CAPACITY);
        let address = address_of(&KEY);
        store.put(address, blob(1), Instant::now());

        let mut connection = Delivered::new();
        let id = id_of(store.take(&[KEY], &[], &mut connection));
        assert_eq!(
            store.take(&[address], &[id], &mut Delivered::new()),
            Outcome::Empty
        );
        assert_eq!(store.blobs, 1);
    }

    #[test]
    fn refuses_wrong_sizes_and_full_mailboxes() {
        let mut store = Store::new(CAPACITY);
        let now = Instant::now();
        assert_eq!(store.put([0; 32], vec![0; 5], now), Outcome::Full);

        for _ in 0..MAX_BLOBS_PER_MAILBOX {
            assert_eq!(store.put([0; 32], blob(0), now), Outcome::Stored);
        }
        assert_eq!(store.put([0; 32], blob(0), now), Outcome::Full);
    }

    #[test]
    fn forgets_expired_blobs() {
        let mut store = Store::new(CAPACITY);
        let now = Instant::now();
        store.put([0; 32], blob(0), now);
        store.remove_expired(now + LIFETIME);
        assert!(store.mailboxes.is_empty());
        assert_eq!(store.blobs, 0);
    }
}
