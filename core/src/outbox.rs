use latchat_wire::Address;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};

use crate::content::{Content, FRAGMENT_SIZE, Fragment, Identifier, Message};
use crate::database::{Contact, contact};
use crate::secret::{Secret, Side};
use crate::signal::{self, Card};
use crate::{ConversationState, Error, Result, now};

const STORED_LIFETIME: i64 = 7 * 24 * 60 * 60 * 1000;
const RECEIPTS_PER_MESSAGE: usize = 300;

pub struct Due {
    pub id: i64,
    pub contact: i64,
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
    if contact.state != ConversationState::Connected {
        return Err(Error::NotConnected);
    }
    enqueue_content(connection, &contact, identifier, content)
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
    let is_receipt = matches!(content, Content::Receipt(_));
    let message = Message {
        sent_at: now(),
        content,
    };
    let bytes = postcard::to_stdvec(&message)?;
    let chunks = bytes.chunks(FRAGMENT_SIZE);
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
        "INSERT INTO outbox (contact, message, secret, blob, hash, is_receipt)
         VALUES (?, ?, ?, ?, ?, ?)",
        params![
            contact.id,
            identifier,
            contact.secret,
            blob,
            hash(&blob),
            is_receipt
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

pub fn due(
    connection: &Connection,
    instance: Option<u64>,
    limit: usize,
) -> Result<Vec<Due>> {
    let mut statement = connection.prepare_cached(
        "SELECT id, contact FROM outbox
         WHERE stored_at IS NULL OR stored_at < ? OR instance != ?
         ORDER BY id LIMIT ?",
    )?;
    let oldest = now() - STORED_LIFETIME;
    let instance = instance.map(|instance| instance as i64);
    let rows = statement.query_map(params![oldest, instance, limit as i64], |row| {
        Ok(Due {
            id: row.get(0)?,
            contact: row.get(1)?,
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

pub fn mark_stored(connection: &Connection, id: i64, instance: u64) -> Result<()> {
    connection.execute("DELETE FROM outbox WHERE id = ? AND is_receipt", [id])?;
    connection.execute(
        "UPDATE outbox SET instance = ?, stored_at = ? WHERE id = ?",
        params![instance as i64, now(), id],
    )?;
    Ok(())
}

pub fn confirm(
    connection: &Connection,
    contact: i64,
    hashes: &[Identifier],
) -> Result<()> {
    let mut statement =
        connection.prepare_cached("DELETE FROM outbox WHERE contact = ? AND hash = ?")?;
    for hash in hashes {
        statement.execute(params![contact, hash])?;
    }
    Ok(())
}

pub fn send_receipts(connection: &Connection) -> Result<()> {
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
            send(connection, chunk[0].0, Content::Receipt(hashes))?;
        }
    }
    connection.execute("DELETE FROM receipts", [])?;
    Ok(())
}
