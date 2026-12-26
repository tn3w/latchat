// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use std::time::SystemTime;

use async_trait::async_trait;
use futures::FutureExt;
use libsignal_protocol::{
    CiphertextMessage, CiphertextMessageType, DeviceId, Direction, Fingerprint,
    GenericSignedPreKey, IdentityChange, IdentityKey, IdentityKeyPair, IdentityKeyStore,
    KeyPair, KyberPreKeyId, KyberPreKeyRecord, KyberPreKeyStore, PreKeyBundle, PreKeyId,
    PreKeyRecord, PreKeySignalMessage, PreKeyStore, ProtocolAddress, PublicKey,
    SessionRecord, SessionStore, SessionUsabilityRequirements, SignalMessage,
    SignalProtocolError, SignedPreKeyId, SignedPreKeyRecord, SignedPreKeyStore,
    Timestamp, initiate_session, kem, message_decrypt, message_encrypt,
};
use rand::rngs::OsRng;
use rand::{Rng, TryRngCore, rand_core::UnwrapErr};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::content::Standing;
use crate::database::{setting, store_setting};
use crate::{Error, Result, now};

pub const STORAGE: &str = "storage";

const FINGERPRINT_VERSION: u32 = 2;
const FINGERPRINT_ITERATIONS: u32 = 5200;

type SignalResult<T> = std::result::Result<T, SignalProtocolError>;

#[derive(Deserialize, Serialize)]
pub struct Card {
    pub name: String,
    pub identity: Vec<u8>,
    pub standing: Standing,
    registration: u32,
    pre_key: (u32, Vec<u8>),
    signed_pre_key: (u32, Vec<u8>, Vec<u8>),
    kyber_pre_key: (u32, Vec<u8>, Vec<u8>),
}

pub fn create_identity(connection: &Connection) -> Result<()> {
    let identity = IdentityKeyPair::generate(&mut random());
    let registration: u32 = random().random_range(1..0x3fff);
    store_setting(connection, "identity", &identity.serialize())?;
    store_setting(connection, "registration", &registration.to_be_bytes())
}

fn own_key_pair(connection: &Connection) -> Result<IdentityKeyPair> {
    let bytes = setting(connection, "identity")?.ok_or(Error::Storage)?;
    Ok(IdentityKeyPair::try_from(bytes.as_slice())?)
}

pub fn own_identity(connection: &Connection) -> Result<Vec<u8>> {
    let pair = own_key_pair(connection)?;
    Ok(pair.identity_key().serialize().into())
}

pub fn endorse(connection: &Connection, identity: &[u8]) -> Result<Vec<u8>> {
    let identity = IdentityKey::decode(identity)?;
    let own = own_key_pair(connection)?;
    Ok(own
        .sign_alternate_identity(&identity, &mut random())?
        .into())
}

pub fn is_endorsed(identity: &[u8], by: &[u8], endorsement: &[u8]) -> Result<bool> {
    let endorsed = IdentityKey::decode(identity)?;
    Ok(IdentityKey::decode(by)?.verify_alternate_identity(&endorsed, endorsement)?)
}

pub fn create_card(
    connection: &Connection,
    contact: i64,
    name: String,
    standing: Standing,
) -> Result<Card> {
    let mut random = random();
    let identity = own_key_pair(connection)?;
    let id: u32 = random.random_range(1..0xff_ffff);
    let time = Timestamp::from_epoch_millis(now() as u64);

    let pre_key = KeyPair::generate(&mut random);
    let signed = KeyPair::generate(&mut random);
    let kyber = kem::KeyPair::generate(kem::KeyType::Kyber1024, &mut random);

    let signed_public = signed.public_key.serialize().to_vec();
    let signed_signature = identity
        .private_key()
        .calculate_signature(&signed_public, &mut random)?;
    let kyber_public = kyber.public_key.serialize().to_vec();
    let kyber_signature = identity
        .private_key()
        .calculate_signature(&kyber_public, &mut random)?;

    let pre_key_record = PreKeyRecord::new(id.into(), &pre_key);
    let signed_record =
        SignedPreKeyRecord::new(id.into(), time, &signed, &signed_signature);
    let kyber_record = KyberPreKeyRecord::new(id.into(), time, &kyber, &kyber_signature);
    let records = [
        ("one-time", pre_key_record.serialize()?),
        ("signed", signed_record.serialize()?),
        ("kyber", kyber_record.serialize()?),
    ];
    for (kind, record) in records {
        connection.execute(
            "INSERT INTO pre_keys (kind, id, contact, record) VALUES (?, ?, ?, ?)",
            params![kind, id, contact, record],
        )?;
    }

    Ok(Card {
        name,
        identity: identity.identity_key().serialize().to_vec(),
        standing,
        registration: registration(connection)?,
        pre_key: (id, pre_key.public_key.serialize().to_vec()),
        signed_pre_key: (id, signed_public, signed_signature.to_vec()),
        kyber_pre_key: (id, kyber_public, kyber_signature.to_vec()),
    })
}

pub fn start_session(connection: &Connection, contact: i64, card: &Card) -> Result<()> {
    let (pre_key_id, pre_key) = &card.pre_key;
    let (signed_id, signed_key, signed_signature) = &card.signed_pre_key;
    let (kyber_id, kyber_key, kyber_signature) = &card.kyber_pre_key;
    let bundle = PreKeyBundle::new(
        card.registration,
        device(),
        Some(((*pre_key_id).into(), PublicKey::deserialize(pre_key)?)),
        (*signed_id).into(),
        PublicKey::deserialize(signed_key)?,
        signed_signature.clone(),
        (*kyber_id).into(),
        kem::PublicKey::deserialize(kyber_key)?,
        kyber_signature.clone(),
        IdentityKey::decode(&card.identity)?,
    )?;

    finish(initiate_session(
        &address_of(contact),
        &own_address(),
        &mut SignalStore(connection, contact),
        &mut SignalStore(connection, contact),
        &bundle,
        SystemTime::now(),
        &mut random(),
    ))?;
    Ok(())
}

pub fn carries_handshake(connection: &Connection, contact: i64) -> Result<bool> {
    let session =
        finish(SignalStore(connection, contact).load_session(&address_of(contact)))?;
    let session = session.ok_or(Error::NotConnected)?;
    Ok(session.get_kyber_ciphertext()?.is_some())
}

pub fn encrypt(connection: &Connection, contact: i64, plain: &[u8]) -> Result<Vec<u8>> {
    let message = finish(message_encrypt(
        plain,
        &address_of(contact),
        &own_address(),
        &mut SignalStore(connection, contact),
        &mut SignalStore(connection, contact),
        // Unanswered sessions would otherwise expire after 30 days, and one silent
        // contact could then block messages to whole groups and the removal of devices.
        SystemTime::UNIX_EPOCH,
        &mut random(),
    ))?;
    require_post_quantum(connection, contact)?;
    Ok([&[message.message_type() as u8], message.serialize()].concat())
}

pub fn decrypt(connection: &Connection, contact: i64, sealed: &[u8]) -> Result<Vec<u8>> {
    let (kind, bytes) = sealed.split_first().ok_or(Error::InvalidMessage)?;
    let message = match CiphertextMessageType::try_from(*kind) {
        Ok(CiphertextMessageType::PreKey) => {
            CiphertextMessage::PreKeySignalMessage(PreKeySignalMessage::try_from(bytes)?)
        }
        Ok(CiphertextMessageType::Whisper) => {
            CiphertextMessage::SignalMessage(SignalMessage::try_from(bytes)?)
        }
        _ => return Err(Error::InvalidMessage),
    };

    let plain = finish(message_decrypt(
        &message,
        &address_of(contact),
        &own_address(),
        &mut SignalStore(connection, contact),
        &mut SignalStore(connection, contact),
        &mut SignalStore(connection, contact),
        &SignalStore(connection, contact),
        &mut SignalStore(connection, contact),
        &mut random(),
    ))?;
    require_post_quantum(connection, contact)?;
    Ok(plain)
}

pub fn safety_number(own: &[Vec<u8>], other: &[Vec<u8>]) -> Result<String> {
    let first_key = |identities: &[Vec<u8>]| -> Result<IdentityKey> {
        let first = identities.first().ok_or(Error::NotConnected)?;
        Ok(IdentityKey::decode(first)?)
    };
    let fingerprint = Fingerprint::new(
        FINGERPRINT_VERSION,
        FINGERPRINT_ITERATIONS,
        &own.concat(),
        &first_key(own)?,
        &other.concat(),
        &first_key(other)?,
    )
    .map_err(|_| Error::InvalidMessage)?;
    fingerprint
        .display_string()
        .map_err(|_| Error::InvalidMessage)
}

// Checked in both directions, so no contact can downgrade a session.
fn require_post_quantum(connection: &Connection, contact: i64) -> Result<()> {
    let session =
        finish(SignalStore(connection, contact).load_session(&address_of(contact)))?;
    let requirements = SessionUsabilityRequirements::EstablishedWithPqxdh
        | SessionUsabilityRequirements::Spqr;
    let is_usable = session.is_some_and(|session| {
        session
            .has_usable_sender_chain(SystemTime::now(), requirements)
            .unwrap_or(false)
    });
    is_usable.then_some(()).ok_or(Error::NotPostQuantum)
}

fn finish<T>(work: impl Future<Output = SignalResult<T>>) -> SignalResult<T> {
    work.now_or_never()
        .expect("the database answers synchronously")
}

fn random() -> UnwrapErr<OsRng> {
    OsRng.unwrap_err()
}

fn device() -> DeviceId {
    DeviceId::new(1).expect("1 is a valid device")
}

fn address_of(contact: i64) -> ProtocolAddress {
    ProtocolAddress::new(contact.to_string(), device())
}

fn own_address() -> ProtocolAddress {
    ProtocolAddress::new("self".into(), device())
}

fn registration(connection: &Connection) -> Result<u32> {
    let bytes = setting(connection, "registration")?.ok_or(Error::Storage)?;
    Ok(u32::from_be_bytes(
        bytes.try_into().map_err(|_| Error::Storage)?,
    ))
}

struct SignalStore<'a>(&'a Connection, i64);

impl SignalStore<'_> {
    fn pre_key(&self, kind: &str, id: u32) -> SignalResult<Option<Vec<u8>>> {
        self.0
            .query_row(
                "SELECT record FROM pre_keys WHERE kind = ? AND id = ? AND contact = ?",
                params![kind, id, self.1],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage_error)
    }
}

fn storage_error(error: impl std::error::Error) -> SignalProtocolError {
    SignalProtocolError::InvalidState(STORAGE, error.to_string())
}

#[async_trait(?Send)]
impl IdentityKeyStore for SignalStore<'_> {
    async fn get_identity_key_pair(&self) -> SignalResult<IdentityKeyPair> {
        own_key_pair(self.0).map_err(storage_error)
    }

    async fn get_local_registration_id(&self) -> SignalResult<u32> {
        registration(self.0).map_err(storage_error)
    }

    async fn save_identity(
        &mut self,
        address: &ProtocolAddress,
        identity: &IdentityKey,
    ) -> SignalResult<IdentityChange> {
        self.0
            .execute(
                "UPDATE contacts SET identity = ? WHERE id = ? AND identity IS NULL",
                params![identity.serialize(), address.name()],
            )
            .map_err(storage_error)?;
        Ok(IdentityChange::NewOrUnchanged)
    }

    async fn is_trusted_identity(
        &self,
        address: &ProtocolAddress,
        identity: &IdentityKey,
        _direction: Direction,
    ) -> SignalResult<bool> {
        let known = self.get_identity(address).await?;
        Ok(known.is_none_or(|known| known == *identity))
    }

    async fn get_identity(
        &self,
        address: &ProtocolAddress,
    ) -> SignalResult<Option<IdentityKey>> {
        let identity: Option<Vec<u8>> = self
            .0
            .query_row(
                "SELECT identity FROM contacts WHERE id = ?",
                [address.name()],
                |row| row.get(0),
            )
            .map_err(storage_error)?;
        identity
            .map(|bytes| IdentityKey::decode(&bytes))
            .transpose()
    }
}

#[async_trait(?Send)]
impl PreKeyStore for SignalStore<'_> {
    async fn get_pre_key(&self, id: PreKeyId) -> SignalResult<PreKeyRecord> {
        let record = self.pre_key("one-time", id.into())?;
        PreKeyRecord::deserialize(&record.ok_or(SignalProtocolError::InvalidPreKeyId)?)
    }

    async fn save_pre_key(&mut self, _: PreKeyId, _: &PreKeyRecord) -> SignalResult<()> {
        unreachable!("pre-keys are only created with a card")
    }

    async fn remove_pre_key(&mut self, id: PreKeyId) -> SignalResult<()> {
        self.0
            .execute(
                "DELETE FROM pre_keys WHERE kind = 'one-time' AND id = ?",
                [u32::from(id)],
            )
            .map_err(storage_error)?;
        Ok(())
    }
}

#[async_trait(?Send)]
impl SignedPreKeyStore for SignalStore<'_> {
    async fn get_signed_pre_key(
        &self,
        id: SignedPreKeyId,
    ) -> SignalResult<SignedPreKeyRecord> {
        let record = self.pre_key("signed", id.into())?;
        SignedPreKeyRecord::deserialize(
            &record.ok_or(SignalProtocolError::InvalidSignedPreKeyId)?,
        )
    }

    async fn save_signed_pre_key(
        &mut self,
        _: SignedPreKeyId,
        _: &SignedPreKeyRecord,
    ) -> SignalResult<()> {
        unreachable!("pre-keys are only created with a card")
    }
}

#[async_trait(?Send)]
impl KyberPreKeyStore for SignalStore<'_> {
    async fn get_kyber_pre_key(
        &self,
        id: KyberPreKeyId,
    ) -> SignalResult<KyberPreKeyRecord> {
        let record = self.pre_key("kyber", id.into())?;
        KyberPreKeyRecord::deserialize(
            &record.ok_or(SignalProtocolError::InvalidKyberPreKeyId)?,
        )
    }

    async fn save_kyber_pre_key(
        &mut self,
        _: KyberPreKeyId,
        _: &KyberPreKeyRecord,
    ) -> SignalResult<()> {
        unreachable!("pre-keys are only created with a card")
    }

    async fn mark_kyber_pre_key_used(
        &mut self,
        id: KyberPreKeyId,
        _: SignedPreKeyId,
        _: &PublicKey,
    ) -> SignalResult<()> {
        self.0
            .execute(
                // A card serves one contact, so its signed key is not needed again.
                "DELETE FROM pre_keys WHERE kind IN ('kyber', 'signed') AND id = ?",
                [u32::from(id)],
            )
            .map_err(storage_error)?;
        Ok(())
    }
}

#[async_trait(?Send)]
impl SessionStore for SignalStore<'_> {
    async fn load_session(
        &self,
        address: &ProtocolAddress,
    ) -> SignalResult<Option<SessionRecord>> {
        let record: Option<Vec<u8>> = self
            .0
            .query_row(
                "SELECT record FROM sessions WHERE contact = ?",
                [address.name()],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage_error)?;
        record
            .map(|bytes| SessionRecord::deserialize(&bytes))
            .transpose()
    }

    async fn store_session(
        &mut self,
        address: &ProtocolAddress,
        record: &SessionRecord,
    ) -> SignalResult<()> {
        self.0
            .execute(
                "REPLACE INTO sessions (contact, record) VALUES (?, ?)",
                params![address.name(), record.serialize()?],
            )
            .map_err(storage_error)?;
        Ok(())
    }
}
