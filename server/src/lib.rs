// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

mod store;

use std::collections::HashSet;
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use latchat_wire::proof::Puzzle;
use latchat_wire::{
    Address, BLOB_SIZE, MAX_ACKNOWLEDGED, MAX_KEYS, Outcome, Request, Response,
    read_frame, tls, write_frame,
};
use store::{Delivered, Store, read_number};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::time::{interval, sleep, timeout};
use tokio_rustls::TlsAcceptor;

pub const MAX_BLOBS: usize = 120_000;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const FIRST_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);

pub struct Mailboxes {
    store: Mutex<Store>,
    acceptor: TlsAcceptor,
    // Tells clients that a restart lost their blobs, so they send them again.
    instance: u64,
}

impl Mailboxes {
    pub fn new(max_blobs: usize, effort: u32) -> Result<Self> {
        let (acceptor, _) = tls::create_acceptor()?;
        Ok(Self {
            store: Mutex::new(Store::new(max_blobs, effort)),
            acceptor,
            instance: rand::random(),
        })
    }

    // Blobs that arrive after saving would be lost, so nobody can store any until the
    // result is dropped.
    pub fn save(&self, writer: &mut impl Write) -> Result<impl Sized + '_> {
        let store = self.store();
        writer.write_all(&(BLOB_SIZE as u64).to_le_bytes())?;
        writer.write_all(&self.instance.to_le_bytes())?;
        store.save(writer, Instant::now())?;
        Ok(store)
    }

    pub fn restore(&mut self, reader: &mut impl Read) -> Result<()> {
        if read_number(reader)? != BLOB_SIZE as u64 {
            return Err(Error::from(ErrorKind::InvalidData));
        }
        // The same number tells clients that no blob was lost.
        self.instance = read_number(reader)?;
        self.store().restore(reader, Instant::now())
    }

    pub fn accept_only(&self, expected: HashSet<Address>) {
        self.store().accept_only(expected);
    }

    pub async fn welcome(
        &self,
        stream: impl AsyncRead + AsyncWrite + Unpin,
    ) -> Result<()> {
        let handshake = self.acceptor.accept(stream);
        let stream = timeout(HANDSHAKE_TIMEOUT, handshake).await??;
        let challenge = tls::challenge(stream.get_ref().1)?;
        self.handle(stream, Some(challenge)).await
    }

    pub async fn handle(
        &self,
        mut stream: impl AsyncRead + AsyncWrite + Unpin,
        challenge: Option<[u8; 32]>,
    ) -> Result<()> {
        let mut delivered = Delivered::new();
        let mut number = 0;
        // Strangers could otherwise take all places of a server that has few.
        let mut is_stranger = challenge.is_some() && self.store().is_private();
        loop {
            let patience = if is_stranger {
                FIRST_REQUEST_TIMEOUT
            } else {
                IDLE_TIMEOUT
            };
            let request = timeout(patience, read_frame(&mut stream)).await??;
            if is_stranger && !self.store().expects(&request) {
                return Err(Error::from(ErrorKind::PermissionDenied));
            }
            is_stranger = false;
            let outcome = match request {
                Request::Put {
                    address,
                    proof,
                    blob,
                } => {
                    let puzzle = challenge.map(|challenge| Puzzle {
                        challenge,
                        number,
                        effort: self.store().effort(),
                    });
                    number += 1;
                    if puzzle.is_none_or(|puzzle| puzzle.accepts(&proof)) {
                        self.store().put(address, blob, Instant::now())
                    } else {
                        Outcome::Unpaid
                    }
                }
                Request::Take { keys, acknowledged }
                    if keys.len() <= MAX_KEYS
                        && acknowledged.len() <= MAX_ACKNOWLEDGED =>
                {
                    self.store().take(&keys, &acknowledged, &mut delivered)
                }
                Request::Take { .. } => return Err(Error::from(ErrorKind::InvalidInput)),
            };

            let response = Response {
                instance: self.instance,
                effort: self.store().effort(),
                outcome,
            };
            timeout(WRITE_TIMEOUT, write_frame(&mut stream, &response)).await??;
        }
    }

    pub fn remove_expired(&self) {
        self.store().remove_expired(Instant::now());
    }

    fn store(&self) -> MutexGuard<'_, Store> {
        self.store
            .lock()
            .expect("no code panics while it holds the store")
    }
}

pub async fn serve(listener: Arc<TcpListener>, mailboxes: Arc<Mailboxes>) {
    tokio::spawn(remove_expired(mailboxes.clone()));

    loop {
        let Ok((stream, _)) = listener.accept().await else {
            sleep(Duration::from_millis(100)).await;
            continue;
        };
        let mailboxes = mailboxes.clone();
        tokio::spawn(async move {
            stream.set_nodelay(true)?;
            mailboxes.welcome(stream).await
        });
    }
}

async fn remove_expired(mailboxes: Arc<Mailboxes>) {
    let mut minutes = interval(Duration::from_secs(60));
    loop {
        minutes.tick().await;
        mailboxes.remove_expired();
    }
}

#[cfg(test)]
mod tests {
    use latchat_wire::proof::Proof;
    use latchat_wire::{BLOB_SIZE, address_of};
    use tokio::io::duplex;

    use super::*;

    #[tokio::test]
    async fn only_paid_blobs_are_stored() {
        let mailboxes = Mailboxes::new(1_000, 16).unwrap();
        let (near, far) = duplex(64 * 1024);
        tokio::spawn(async move { mailboxes.welcome(far).await });
        let mut stream = tls::connect(near, None).await.unwrap();
        let puzzle = Puzzle {
            challenge: tls::challenge(stream.get_ref().1).unwrap(),
            number: 1,
            effort: 16,
        };

        let paid = puzzle.solve();
        for (proof, expected) in [
            (Proof::default(), Outcome::Unpaid),
            (paid, Outcome::Stored),
            (paid, Outcome::Unpaid),
        ] {
            let request = Request::Put {
                address: [1; 32],
                proof,
                blob: vec![0; BLOB_SIZE],
            };
            write_frame(&mut stream, &request).await.unwrap();
            let response: Response = read_frame(&mut stream).await.unwrap();
            assert_eq!(response.outcome, expected);
        }
    }

    #[tokio::test]
    async fn private_mailboxes_turn_strangers_away() {
        for (key, is_expected) in [([1; 32], true), ([2; 32], false)] {
            let mailboxes = Mailboxes::new(1_000, 0).unwrap();
            mailboxes.accept_only(HashSet::from([address_of(&[1; 32])]));
            let (near, far) = duplex(64 * 1024);
            tokio::spawn(async move { mailboxes.welcome(far).await });
            let mut stream = tls::connect(near, None).await.unwrap();
            let request = Request::Take {
                keys: vec![key],
                acknowledged: Vec::new(),
            };
            write_frame(&mut stream, &request).await.unwrap();
            let response: Result<Response> = read_frame(&mut stream).await;
            assert_eq!(response.is_ok(), is_expected);
        }
    }
}
