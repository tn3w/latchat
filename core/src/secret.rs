// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use latchat_wire::{Address, BLOB_SIZE, ReadKey, address_of};
use rusqlite::types::{FromSql, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use sha2::Sha256;

const NONCE_SIZE: usize = 24;
const TAG_SIZE: usize = 16;
const PLAIN_SIZE: usize = BLOB_SIZE - NONCE_SIZE - TAG_SIZE;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Side {
    Inviter,
    Joiner,
}

impl Side {
    pub fn other(self) -> Side {
        match self {
            Side::Inviter => Side::Joiner,
            Side::Joiner => Side::Inviter,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Side::Inviter => "inviter",
            Side::Joiner => "joiner",
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Secret(pub [u8; 32]);

impl Secret {
    pub fn random() -> Self {
        Self(rand::random())
    }

    pub fn write_address(&self, reader: Side) -> Address {
        address_of(&self.read_key(reader))
    }

    pub fn read_key(&self, reader: Side) -> ReadKey {
        self.derive(&format!("latchat mailbox {}", reader.label()))
    }

    pub fn seal(&self, reader: Side, plain: &[u8]) -> Option<Vec<u8>> {
        let mut padded = vec![0; PLAIN_SIZE];
        postcard::to_slice(plain, &mut padded).ok()?;

        let nonce: [u8; NONCE_SIZE] = rand::random();
        let sealed = self
            .cipher(reader)
            .encrypt(&XNonce::from(nonce), &*padded)
            .ok()?;
        Some([&nonce, &*sealed].concat())
    }

    pub fn open(&self, reader: Side, blob: &[u8]) -> Option<Vec<u8>> {
        let (nonce, sealed) = blob.split_first_chunk::<NONCE_SIZE>()?;
        let padded = self
            .cipher(reader)
            .decrypt(&XNonce::from(*nonce), sealed)
            .ok()?;
        let (plain, _padding) = postcard::take_from_bytes(&padded).ok()?;
        Some(plain)
    }

    pub fn decoy_keys(&self, reader: &str) -> impl Iterator<Item = ReadKey> {
        (0..).map(move |number: u32| {
            self.derive(&format!("latchat decoy {reader} {number}"))
        })
    }

    fn cipher(&self, reader: Side) -> XChaCha20Poly1305 {
        let key = self.derive(&format!("latchat seal {}", reader.label()));
        XChaCha20Poly1305::new(&Key::from(key))
    }

    fn derive(&self, purpose: &str) -> [u8; 32] {
        let mut key = [0; 32];
        Hkdf::<Sha256>::new(None, &self.0)
            .expand(purpose.as_bytes(), &mut key)
            .expect("32 bytes are a valid HKDF length");
        key
    }
}

impl ToSql for Secret {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        self.0.to_sql()
    }
}

impl FromSql for Secret {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        FromSql::column_result(value).map(Self)
    }
}

impl ToSql for Side {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok((*self == Side::Inviter).into())
    }
}

impl FromSql for Side {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let is_inviter = bool::column_result(value)?;
        Ok(if is_inviter {
            Side::Inviter
        } else {
            Side::Joiner
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blobs_have_one_size_and_open_only_with_the_same_secret_and_side() {
        let secret = Secret::random();
        let short = secret.seal(Side::Joiner, b"hi").unwrap();
        let long = secret.seal(Side::Joiner, &[7; PLAIN_SIZE - 2]).unwrap();

        assert_eq!(short.len(), BLOB_SIZE);
        assert_eq!(long.len(), BLOB_SIZE);
        assert_eq!(secret.open(Side::Joiner, &short).unwrap(), b"hi");
        assert_eq!(secret.open(Side::Inviter, &short), None);
        assert_eq!(Secret::random().open(Side::Joiner, &short), None);
        assert_eq!(secret.seal(Side::Joiner, &[7; PLAIN_SIZE]), None);
    }

    #[test]
    fn readers_find_what_writers_address() {
        let secret = Secret::random();
        let key = secret.read_key(Side::Joiner);
        assert_eq!(address_of(&key), secret.write_address(Side::Joiner));
        assert_ne!(key, secret.read_key(Side::Inviter));
        assert_ne!(key, Secret::random().read_key(Side::Joiner));
    }
}
