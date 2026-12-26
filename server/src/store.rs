// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Result, Write};
use std::time::{Duration, Instant};

use latchat_wire::{Address, BLOB_SIZE, Outcome, ReadKey, Request, address_of};

const LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const MAX_BLOBS_PER_MAILBOX: usize = 2_000;
// One mailbox must not fill a small server.
const MAILBOX_SHARE: usize = 20;
const MAX_UNACKNOWLEDGED: usize = 1_000;
const EFFORT_DOUBLINGS: usize = 8;

struct Stored {
    id: u64,
    expires: Instant,
    blob: Box<[u8]>,
}

pub type Delivered = HashMap<u64, Address>;

// Never written to disk, so there is nothing to seize.
pub struct Store {
    capacity: usize,
    effort: u32,
    mailboxes: HashMap<Address, VecDeque<Stored>>,
    blobs: usize,
    expected: Option<HashSet<Address>>,
}

impl Store {
    pub fn new(capacity: usize, effort: u32) -> Self {
        Self {
            capacity,
            effort,
            mailboxes: HashMap::new(),
            blobs: 0,
            expected: None,
        }
    }

    pub fn accept_only(&mut self, expected: HashSet<Address>) {
        self.expected = Some(expected);
    }

    pub fn is_private(&self) -> bool {
        self.expected.is_some()
    }

    pub fn expects(&self, request: &Request) -> bool {
        let is_expected = |address: &Address| {
            self.expected
                .as_ref()
                .is_none_or(|expected| expected.contains(address))
        };
        match request {
            Request::Put { address, .. } => is_expected(address),
            Request::Take { keys, .. } => {
                keys.iter().any(|key| is_expected(&address_of(key)))
            }
        }
    }

    pub fn effort(&self) -> u32 {
        // Flooding has to become expensive before the server is full.
        self.effort << (EFFORT_DOUBLINGS * self.blobs / self.capacity)
    }

    pub fn put(&mut self, address: Address, blob: Vec<u8>, now: Instant) -> Outcome {
        let is_expected = self
            .expected
            .as_ref()
            .is_none_or(|expected| expected.contains(&address));
        if !is_expected || self.blobs >= self.capacity || blob.len() != BLOB_SIZE {
            return Outcome::Full;
        }

        let mailbox = self.mailboxes.entry(address).or_default();
        let limit = MAX_BLOBS_PER_MAILBOX.min(self.capacity.div_ceil(MAILBOX_SHARE));
        if mailbox.len() >= limit {
            return Outcome::Full;
        }

        self.insert(address, blob.into(), now + LIFETIME);
        Outcome::Stored
    }

    fn insert(&mut self, address: Address, blob: Box<[u8]>, expires: Instant) {
        self.mailboxes
            .entry(address)
            .or_default()
            .push_back(Stored {
                id: rand::random(),
                expires,
                blob,
            });
        self.blobs += 1;
    }

    pub fn save(&self, writer: &mut impl Write, now: Instant) -> Result<()> {
        writer.write_all(&(self.blobs as u64).to_le_bytes())?;
        for (address, mailbox) in &self.mailboxes {
            for stored in mailbox {
                let lifetime = stored.expires.saturating_duration_since(now).as_millis();
                writer.write_all(address)?;
                writer.write_all(&(lifetime as u64).to_le_bytes())?;
                writer.write_all(&stored.blob)?;
            }
        }
        Ok(())
    }

    pub fn restore(&mut self, reader: &mut impl Read, now: Instant) -> Result<()> {
        for _ in 0..read_number(reader)? {
            let mut address = Address::default();
            reader.read_exact(&mut address)?;
            let lifetime = Duration::from_millis(read_number(reader)?).min(LIFETIME);
            let mut blob = vec![0; BLOB_SIZE];
            reader.read_exact(&mut blob)?;
            self.insert(address, blob.into(), now + lifetime);
        }
        Ok(())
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

        // Every request looks past these blobs, which would slow down all others.
        if delivered.len() >= MAX_UNACKNOWLEDGED {
            return Outcome::Empty;
        }

        let addresses: HashSet<Address> = keys.iter().map(address_of).collect();
        let oldest = addresses
            .into_iter()
            .filter_map(|address| {
                let mut mailbox = self.mailboxes.get(&address)?.iter();
                let stored =
                    mailbox.find(|stored| !delivered.contains_key(&stored.id))?;
                Some((address, stored))
            })
            .min_by_key(|(_, stored)| stored.expires);
        let Some((address, stored)) = oldest else {
            return Outcome::Empty;
        };

        let outcome = Outcome::Blob {
            id: stored.id,
            address,
            blob: stored.blob.to_vec(),
        };
        delivered.insert(stored.id, address);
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

pub fn read_number(reader: &mut impl Read) -> Result<u64> {
    let mut bytes = [0; 8];
    reader.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: ReadKey = [1; 32];
    const CAPACITY: usize = 4_000;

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
        let mut store = Store::new(CAPACITY, 1);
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
        let mut store = Store::new(CAPACITY, 1);
        store.put(address_of(&KEY), blob(1), Instant::now());

        let mut connection = Delivered::new();
        let id = id_of(store.take(&[KEY], &[], &mut connection));
        store.take(&[], &[id], &mut connection);
        assert_eq!(store.blobs, 0);
    }

    #[test]
    fn the_address_alone_cannot_read_or_delete() {
        let mut store = Store::new(CAPACITY, 1);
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
        let mut store = Store::new(CAPACITY, 1);
        let now = Instant::now();
        assert_eq!(store.put([0; 32], vec![0; 5], now), Outcome::Full);

        for _ in 0..CAPACITY / MAILBOX_SHARE {
            assert_eq!(store.put([0; 32], blob(0), now), Outcome::Stored);
        }
        assert_eq!(store.put([0; 32], blob(0), now), Outcome::Full);
    }

    #[test]
    fn hands_out_the_oldest_blob_of_all_mailboxes() {
        let mut store = Store::new(CAPACITY, 1);
        let now = Instant::now();
        let other: ReadKey = [2; 32];
        store.put(address_of(&KEY), blob(2), now + Duration::from_secs(1));
        store.put(address_of(&other), blob(1), now);

        let first = id_of(store.take(&[KEY, other], &[], &mut Delivered::new()));
        assert_eq!(
            first,
            id_of(store.take(&[other], &[], &mut Delivered::new()))
        );
    }

    #[test]
    fn a_fuller_store_asks_for_more_effort() {
        let mut store = Store::new(8, 16);
        let efforts = [1, 2, 3].map(|number| {
            store.put([number; 32], blob(0), Instant::now());
            store.effort()
        });
        assert_eq!(efforts, [32, 64, 128]);
    }

    #[test]
    fn accepts_only_expected_addresses() {
        let mut store = Store::new(CAPACITY, 1);
        store.accept_only(HashSet::from([[1; 32]]));
        let now = Instant::now();
        assert_eq!(store.put([1; 32], blob(0), now), Outcome::Stored);
        assert_eq!(store.put([2; 32], blob(0), now), Outcome::Full);
    }

    #[test]
    fn a_restored_store_has_the_same_blobs_in_the_same_order() {
        let mut store = Store::new(CAPACITY, 1);
        let now = Instant::now();
        store.put(address_of(&KEY), blob(1), now);
        store.put(address_of(&KEY), blob(2), now);
        let mut saved = Vec::new();
        store.save(&mut saved, now).unwrap();

        let mut restored = Store::new(CAPACITY, 1);
        restored.restore(&mut saved.as_slice(), now).unwrap();
        assert_eq!(restored.blobs, 2);
        let mut connection = Delivered::new();
        for fill in [1, 2] {
            let taken = restored.take(&[KEY], &[], &mut connection);
            assert!(matches!(taken, Outcome::Blob { blob: found, .. }
                if found == blob(fill)));
        }

        restored.remove_expired(now + LIFETIME);
        assert_eq!(restored.blobs, 0);
    }

    #[test]
    fn forgets_expired_blobs() {
        let mut store = Store::new(CAPACITY, 1);
        let now = Instant::now();
        store.put([0; 32], blob(0), now);
        store.remove_expired(now + LIFETIME);
        assert!(store.mailboxes.is_empty());
        assert_eq!(store.blobs, 0);
    }
}
