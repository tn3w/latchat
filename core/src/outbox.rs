use latchat_wire::Address;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};

use crate::content::{
    Content, FRAGMENT_SIZE, Fragment, HANDSHAKE_FRAGMENT_SIZE, Identifier, Message,
};
use crate::database::{Contact, ContactState, contact, devices, settings};
use crate::secret::{Secret, Side};
use crate::signal::{self, Card};
use crate::{Error, Result, now};

const STORED_LIFETIME: i64 = 7 * 24 * 60 * 60 * 1000;
const RECEIPTS_PER_MESSAGE: usize = 200;

pub struct Due {
    pub id: i64,
    pub contact: i64,
    pub server: String,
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
    enqueue(
        connection,
        contact,
        None,
        false,
        &postcard::to_stdvec(card)?,
    )
}

fn enqueue_content(
    connection: &Connection,
    contact: &Contact,
    identifier: Identifier,
    content: Content,
) -> Result<()> {
    let is_receipt = matches!(content, Content::Receipt { .. });
    let message = Message {
        sent_at: now(),
        content,
    };
    let bytes = postcard::to_stdvec(&message)?;
    let size = if signal::carries_handshake(connection, contact.id)? {
        HANDSHAKE_FRAGMENT_SIZE
    } else {
        FRAGMENT_SIZE
    };
    let chunks = bytes.chunks(size);
    let total = chunks.len() as u16;

    for (position, chunk) in (0..).zip(chunks) {
        let fragment = Fragment {
            message: identifier,
            position,
            total,
            bytes: chunk.to_vec(),
        };
        let plain = postcard::to_stdvec(&fragment)?;
        let sealed = signal::encrypt(connection, contact.id, &plain)?;
        enqueue(connection, contact, Some(identifier), is_receipt, &sealed)?;
    }
    Ok(())
}

fn enqueue(
    connection: &Connection,
    contact: &Contact,
    identifier: Option<Identifier>,
    is_receipt: bool,
    plain: &[u8],
) -> Result<()> {
    let reader = contact.side.other();
    let blob = contact.secret.seal(reader, plain).ok_or(Error::TooLarge)?;
    connection.execute(
        "INSERT INTO outbox
         (contact, message, secret, blob, hash, is_receipt, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        params![
            contact.id,
            identifier,
            contact.secret,
            blob,
            hash(&blob),
            is_receipt,
            now(),
        ],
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
    let mut statement = connection.prepare_cached(
        "SELECT id, contact, writes_to FROM (
             SELECT outbox.id, contact, writes_to, row_number()
                 OVER (PARTITION BY contact ORDER BY outbox.id) AS position
             FROM outbox JOIN contacts ON contacts.id = contact
             WHERE stored_at IS NULL OR stored_at < ?
         ) WHERE position <= ? ORDER BY position, id",
    )?;
    let oldest = now() - STORED_LIFETIME;
    let rows = statement.query_map(params![oldest, limit_per_contact as i64], |row| {
        Ok(Due {
            id: row.get(0)?,
            contact: row.get(1)?,
            server: row.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn load(connection: &Connection, id: i64) -> Result<(Address, Vec<u8>)> {
    let (secret, side, blob): (Secret, Side, Vec<u8>) = connection.query_row(
        "SELECT outbox.secret, is_inviter, blob
         FROM outbox JOIN contacts ON contacts.id = contact WHERE outbox.id = ?",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    Ok((secret.write_address(side.other()), blob))
}

pub fn mark_stored(
    connection: &Connection,
    id: i64,
    server: &str,
    instance: u64,
) -> Result<()> {
    let is_current =
        "id = ? AND contact IN (SELECT id FROM contacts WHERE writes_to = ?)";
    connection.execute(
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
    server: &str,
    instance: u64,
) -> Result<()> {
    connection.execute(
        "UPDATE outbox SET stored_at = NULL WHERE instance != ?
         AND contact IN (SELECT id FROM contacts WHERE writes_to = ?)",
        params![instance as i64, server],
    )?;
    Ok(())
}

pub fn move_to(connection: &Connection, contact: i64, server: &str) -> Result<()> {
    connection.execute(
        "UPDATE contacts SET writes_to = ? WHERE id = ?",
        params![server, contact],
    )?;
    connection.execute(
        "UPDATE outbox SET stored_at = NULL WHERE contact = ?",
        [contact],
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
    let mut statement =
        connection.prepare_cached("DELETE FROM outbox WHERE contact = ? AND hash = ?")?;
    for hash in hashes {
        if !is_shown {
            hide.execute(params![contact, hash])?;
        }
        statement.execute(params![contact, hash])?;
    }
    Ok(())
}

pub fn send_receipts(connection: &Connection) -> Result<()> {
    let is_shown = settings(connection)?.in_effect().confirms_delivery;
    let mut statement = connection.prepare_cached(
        "SELECT contact, hash FROM receipts JOIN contacts ON contacts.id = contact
         WHERE state = 'connected' ORDER BY contact",
    )?;
    let receipts: Vec<(i64, Identifier)> = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;

    for of_contact in receipts.chunk_by(|first, second| first.0 == second.0) {
        for chunk in of_contact.chunks(RECEIPTS_PER_MESSAGE) {
            let hashes = chunk.iter().map(|(_, hash)| *hash).collect();
            send(
                connection,
                chunk[0].0,
                Content::Receipt { hashes, is_shown },
            )?;
        }
    }
    connection.execute("DELETE FROM receipts", [])?;
    Ok(())
}
