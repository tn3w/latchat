// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use rusqlite::{Connection, params};

use crate::content::{Content, Identifier};
use crate::database::{Contact, shared_conversation};
use crate::{Error, Result, now, outbox, responses, share_with_others, signal};

const MAX_EARLY_DELETIONS: i64 = 64;

pub fn delete(connection: &Connection, message: i64) -> Result<()> {
    let (conversation, target) = responses::target(connection, message)?;
    let content = Content::Delete {
        conversation: Some(shared_conversation(connection, conversation)?.identifier),
        author: target.author.clone(),
        message: target.message,
    };
    outbox::send_to_devices(connection, None, rand::random(), &content)?;
    remove(connection, conversation, &target.author, target.message)?;
    Ok(())
}

pub fn receive(
    connection: &Connection,
    sender: &Contact,
    conversation: i64,
    author: &[u8],
    message: Identifier,
) -> Result<bool> {
    let is_author = sender.identity.as_deref() == Some(author);
    if !is_author && !sender.is_own_device() {
        return Err(Error::InvalidMessage);
    }
    remove(connection, conversation, author, message)
}

pub fn is_deleted(
    connection: &Connection,
    conversation: i64,
    author: &[u8],
    message: Identifier,
) -> Result<bool> {
    let statement = "SELECT EXISTS (SELECT 1 FROM deletions
         WHERE conversation = ? AND author = ? AND message = ?)";
    let values = params![conversation, author, message];
    Ok(connection.query_row(statement, values, |row| row.get(0))?)
}

// The other parts of a file can still arrive after its deletion.
pub fn is_partly_deleted(
    connection: &Connection,
    contact: i64,
    message: Identifier,
) -> Result<bool> {
    let statement = "SELECT EXISTS (SELECT 1 FROM deletions
         JOIN contacts ON identity = author WHERE contacts.id = ? AND message = ?)";
    let values = params![contact, message];
    Ok(connection.query_row(statement, values, |row| row.get(0))?)
}

fn remove(
    connection: &Connection,
    conversation: i64,
    author: &[u8],
    message: Identifier,
) -> Result<bool> {
    let deleted = connection.execute(
        "DELETE FROM messages WHERE conversation = ? AND author = ? AND identifier = ?",
        params![conversation, author, message],
    )?;
    if author == signal::own_identity(connection)? {
        connection.execute("DELETE FROM outbox WHERE message = ?", [message])?;
        // Others only believe the device that wrote the message.
        share_with_others(connection, conversation, rand::random(), |identifier| {
            Content::Delete {
                conversation: identifier,
                author: author.to_vec(),
                message,
            }
        })?;
        return Ok(deleted > 0);
    }
    connection.execute(
        "DELETE FROM fragments WHERE message = ?1
         AND contact IN (SELECT id FROM contacts WHERE identity = ?2)",
        params![message, author],
    )?;
    if deleted > 0 {
        return Ok(true);
    }
    // Deletions can overtake their message.
    connection.execute(
        "INSERT OR IGNORE INTO deletions (conversation, author, message, received_at)
         SELECT ?1, ?2, ?3, ?4 WHERE ?5 >
             (SELECT count(*) FROM deletions WHERE conversation = ?1 AND author = ?2)",
        params![conversation, author, message, now(), MAX_EARLY_DELETIONS],
    )?;
    Ok(false)
}
