// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use std::time::Duration;

use latchat_wire::Address;
use rand::seq::IndexedRandom;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::content::{
    Content, FRAGMENT_SIZE, Fragment, HANDSHAKE_FRAGMENT_SIZE, Identifier, MAX_ENTRIES,
    Message,
};
use crate::database::{
    Contact, ContactState, DAY, UNDELIVERED_LIFETIME, contact, devices, query_all,
    settings, shared_conversation,
};
use crate::secret::{Secret, Side};
use crate::signal::{self, Card};
use crate::{Error, Result, now};

// Servers forget blobs after this time, so they have to be sent again.
const STORED_LIFETIME: i64 = 7 * DAY;
const BULK_FRAGMENTS: usize = 8;
// More late contacts at once wait longer, or an attacker with many names could see all
// the time whether the phone is online.
const MAX_LATE_CONTACTS: usize = 4;
const LATE_RESEND: Duration = Duration::from_secs(60 * 60);
const SECRET_LIFETIME: i64 = UNDELIVERED_LIFETIME;

pub struct Due {
    pub id: i64,
    pub contact: i64,
    pub server: String,
    pub is_bulk: bool,
}

pub fn send(connection: &Connection, id: i64, content: Content) -> Result<()> {
    send_as(connection, id, rand::random(), content)
}

pub fn send_as(
    connection: &Connection,
    id: i64,
    identifier: Identifier,
    content: Content,
) -> Result<()> {
    let contact = contact(connection, id)?;
    if contact.state != ContactState::Connected {
        return Err(Error::NotConnected);
    }
    enqueue_content(connection, &contact, identifier, content)
}

pub fn send_to_devices(
    connection: &Connection,
    conversation: Option<i64>,
    identifier: Identifier,
    content: &Content,
) -> Result<()> {
    for device in devices(connection, conversation)? {
        send_as(connection, device.id, identifier, content.clone())?;
    }
    Ok(())
}

pub fn send_hello(
    connection: &Connection,
    contact: &Contact,
    content: Content,
) -> Result<()> {
    enqueue_content(connection, contact, rand::random(), content)
}

pub fn send_card(connection: &Connection, contact: &Contact, card: &Card) -> Result<()> {
    let bytes = postcard::to_stdvec(card)?;
    enqueue(connection, contact, None, Kind::Message, &bytes)
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Message,
    Bulk,
    Receipt,
}

fn enqueue_content(
    connection: &Connection,
    contact: &Contact,
    identifier: Identifier,
    content: Content,
) -> Result<()> {
    let is_receipt = matches!(content, Content::Receipt { .. });
    let shows_time = matches!(
        content,
        Content::Text { .. } | Content::Response { .. } | Content::Call(_)
    );
    let sequence = connection.query_row(
        "UPDATE contacts SET sequence = sequence + 1 WHERE id = ? RETURNING sequence",
        [contact.id],
        |row| row.get(0),
    )?;
    let message = Message {
        // Other times would tell contacts when the user is active.
        sent_at: if shows_time { now() } else { 0 },
        sequence,
        content,
    };
    let mut bytes = postcard::to_stdvec(&message)?;
    bytes.resize(padded_length(bytes.len()), 0);
    let size = if signal::carries_handshake(connection, contact.id)? {
        HANDSHAKE_FRAGMENT_SIZE
    } else {
        FRAGMENT_SIZE
    };
    let chunks = bytes.chunks(size);
    let kind = if is_receipt {
        Kind::Receipt
    } else if chunks.len() > BULK_FRAGMENTS {
        Kind::Bulk
    } else {
        Kind::Message
    };
    let total = chunks.len() as u16;

    for (position, chunk) in (0..).zip(chunks) {
        let fragment = Fragment {
            message: identifier,
            position,
            total,
            bytes: chunk.to_vec(),
        };
        let plain = postcard::to_stdvec(&fragment)?;
        if kind == Kind::Bulk {
            enqueue_plain(connection, contact, identifier, &plain)?;
            continue;
        }
        let sealed = signal::encrypt(connection, contact.id, &plain)?;
        enqueue(connection, contact, Some(identifier), kind, &sealed)?;
    }
    Ok(())
}

// Padmé padding hides the length of messages at a small cost.
fn padded_length(length: usize) -> usize {
    let exponent = length.max(2).ilog2();
    let precision = exponent.ilog2() + 1;
    length.next_multiple_of(1 << (exponent - precision))
}

fn enqueue(
    connection: &Connection,
    contact: &Contact,
    identifier: Option<Identifier>,
    kind: Kind,
    plain: &[u8],
) -> Result<()> {
    let reader = contact.side.other();
    let blob = contact.secret.seal(reader, plain).ok_or(Error::TooLarge)?;
    connection.execute(
        "INSERT INTO outbox
         (contact, message, secret, blob, hash, is_receipt, is_bulk, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            contact.id,
            identifier,
            contact.secret,
            blob,
            hash(&blob),
            kind == Kind::Receipt,
            kind == Kind::Bulk,
            now(),
        ],
    )?;
    Ok(())
}

// Signal keeps the keys of the last five turns only. Texts overtake files, so parts that
// were encrypted long before they leave could not be read any more.
fn enqueue_plain(
    connection: &Connection,
    contact: &Contact,
    identifier: Identifier,
    plain: &[u8],
) -> Result<()> {
    connection.execute(
        "INSERT INTO outbox
         (contact, message, secret, plain, is_receipt, is_bulk, created_at)
         VALUES (?, ?, ?, ?, FALSE, TRUE, ?)",
        params![contact.id, identifier, contact.secret, plain, now()],
    )?;
    Ok(())
}

pub fn hash(blob: &[u8]) -> Identifier {
    let digest: [u8; 32] = Sha256::digest(blob).into();
    *digest
        .first_chunk()
        .expect("a digest is longer than an identifier")
}

pub fn due(connection: &Connection, limit_per_contact: usize) -> Result<Vec<Due>> {
    // Files and offline contacts must not hold up the other messages.
    let statement = "SELECT id, contact, writes_to, is_bulk FROM (
             SELECT outbox.id, contact, writes_to, is_bulk, row_number()
                 OVER (PARTITION BY contact ORDER BY is_bulk, outbox.id) AS position
             FROM outbox JOIN contacts ON contacts.id = contact
             WHERE stored_at IS NULL OR stored_at < ?
         ) WHERE position <= ? ORDER BY is_bulk, position, random()";
    let values = [now() - STORED_LIFETIME, limit_per_contact as i64];
    query_all(connection, statement, values, |row| {
        Ok(Due {
            id: row.get(0)?,
            contact: row.get(1)?,
            server: row.get(2)?,
            is_bulk: row.get(3)?,
        })
    })
}

pub fn load(connection: &Connection, id: i64) -> Result<(Address, Vec<u8>)> {
    let (contact, secret, side, content, is_encrypted): (
        i64,
        Secret,
        Side,
        Vec<u8>,
        bool,
    ) = connection.query_row(
        "SELECT contact, outbox.secret, is_inviter, coalesce(blob, plain),
                 blob IS NOT NULL
             FROM outbox JOIN contacts ON contacts.id = contact WHERE outbox.id = ?",
        [id],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )?;
    let reader = side.other();
    let address = secret.write_address(reader);
    if is_encrypted {
        return Ok((address, content));
    }

    let sealed = signal::encrypt(connection, contact, &content)?;
    let blob = secret.seal(reader, &sealed).ok_or(Error::TooLarge)?;
    connection.execute(
        "UPDATE outbox SET plain = NULL, blob = ?, hash = ? WHERE id = ?",
        params![blob, hash(&blob), id],
    )?;
    Ok((address, blob))
}

pub fn mark_stored(
    connection: &Connection,
    id: i64,
    server: &str,
    instance: u64,
) -> Result<()> {
    // The contact may have moved to another server in the meantime.
    let is_current =
        "id = ? AND contact IN (SELECT id FROM contacts WHERE writes_to = ?)";
    connection.execute(
        // Nobody confirms receipts, so there is nothing to wait for.
        &format!("DELETE FROM outbox WHERE is_receipt AND {is_current}"),
        params![id, server],
    )?;
    connection.execute(
        &format!("UPDATE outbox SET instance = ?, stored_at = ? WHERE {is_current}"),
        params![instance as i64, now(), id, server],
    )?;
    Ok(())
}

pub fn resend_after_restart(
    connection: &Connection,
    contact: i64,
    server: &str,
    instance: u64,
    delay: Duration,
) -> Result<()> {
    let resent_at = now() + delay.as_millis() as i64;
    connection.execute(
        "UPDATE outbox SET stored_at = ?, instance = ? WHERE instance != ?
         AND contact IN (SELECT id FROM contacts WHERE id = ? AND writes_to = ?)",
        params![
            resent_at - STORED_LIFETIME,
            instance as i64,
            instance as i64,
            contact,
            server
        ],
    )?;
    Ok(())
}

pub fn renew_secret(connection: &Connection) -> Result<()> {
    let statement = "SELECT id FROM contacts WHERE state = 'connected' AND is_inviter
         AND renewed_at < ? AND id NOT IN (SELECT contact FROM outbox) LIMIT 1";
    let oldest = now() - SECRET_LIFETIME;
    let found = connection.query_row(statement, [oldest], |row| row.get(0));
    let Some(id) = found.optional()? else {
        return Ok(());
    };
    let secret = Secret::random();
    send(connection, id, Content::Renew { secret: secret.0 })?;
    replace_secret(connection, &contact(connection, id)?, &secret)
}

pub fn replace_secret(
    connection: &Connection,
    contact: &Contact,
    secret: &Secret,
) -> Result<()> {
    connection.execute(
        "UPDATE contacts SET old_secret = secret, secret = ?, renewed_at = ?
         WHERE id = ?",
        params![secret, now(), contact.id],
    )?;
    Ok(())
}

pub fn move_to(connection: &Connection, contact: i64, server: &str) -> Result<()> {
    connection.execute(
        "UPDATE contacts SET writes_to = ? WHERE id = ?",
        params![server, contact],
    )?;
    let resent_at = if is_late(connection, &self::contact(connection, contact)?)? {
        now()
            + LATE_RESEND
                .mul_f64(rand::random_range(1.0..3.0))
                .as_millis() as i64
    } else {
        now()
    };
    connection.execute(
        // A contact who moves again and again must not get an answer sooner.
        "UPDATE outbox SET stored_at = min(stored_at, ?)
         WHERE contact = ? AND stored_at NOT NULL",
        [resent_at - STORED_LIFETIME - 1, contact],
    )?;
    Ok(())
}

pub fn confirm(
    connection: &Connection,
    contact: i64,
    hashes: &[Identifier],
    is_shown: bool,
) -> Result<()> {
    let mut hide = connection.prepare_cached(
        "UPDATE messages SET hides_delivery = 1 WHERE sender IS NULL AND identifier IN
         (SELECT message FROM outbox WHERE contact = ? AND hash = ?)",
    )?;
    let mut delete =
        connection.prepare_cached("DELETE FROM outbox WHERE contact = ? AND hash = ?")?;
    for hash in hashes {
        if !is_shown {
            hide.execute(params![contact, hash])?;
        }
        delete.execute(params![contact, hash])?;
    }
    Ok(())
}

pub fn send_prompt_receipts(connection: &Connection) -> Result<()> {
    for contact in unconfirmed(connection, now())? {
        if !is_late(connection, &contact)? {
            send_receipts(connection, contact.id, now())?;
        }
    }
    Ok(())
}

// The minimum age keeps somebody who sends many messages from getting an answer soon.
pub fn send_late_receipts(
    connection: &Connection,
    chance: f64,
    minimum_age: Duration,
) -> Result<()> {
    let newest = now() - minimum_age.as_millis() as i64;
    let mut waiting = Vec::new();
    for contact in unconfirmed(connection, newest)? {
        if is_late(connection, &contact)? {
            waiting.push(contact.id);
        }
    }
    let chance = chance * waiting.len().min(MAX_LATE_CONTACTS) as f64;
    match waiting.choose(&mut rand::rng()) {
        Some(contact) if rand::random_bool(chance) => {
            send_receipts(connection, *contact, newest)
        }
        _ => Ok(()),
    }
}

// A prompt receipt would tell strangers in a group, and everybody from whom the user
// hides the delivery, that the phone is online.
fn is_late(connection: &Connection, contact: &Contact) -> Result<bool> {
    let Some(conversation) = contact.conversation else {
        return Ok(false);
    };
    Ok(!settings(connection)?.in_effect().confirms_delivery
        || shared_conversation(connection, conversation)?.is_hidden)
}

fn unconfirmed(connection: &Connection, newest: i64) -> Result<Vec<Contact>> {
    let statement = "SELECT id FROM contacts WHERE state = 'connected'
         AND id IN (SELECT contact FROM receipts WHERE received_at <= ?)";
    let ids: Vec<i64> = query_all(connection, statement, [newest], |row| row.get(0))?;
    ids.into_iter().map(|id| contact(connection, id)).collect()
}

fn send_receipts(connection: &Connection, contact: i64, newest: i64) -> Result<()> {
    let is_shown = settings(connection)?.in_effect().confirms_delivery;
    let statement =
        "DELETE FROM receipts WHERE contact = ? AND received_at <= ? RETURNING hash";
    let hashes: Vec<Identifier> =
        query_all(connection, statement, [contact, newest], |row| row.get(0))?;
    for chunk in hashes.chunks(MAX_ENTRIES) {
        let hashes = chunk.to_vec();
        send(connection, contact, Content::Receipt { hashes, is_shown })?;
    }
    Ok(())
}
