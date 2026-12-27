// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use rusqlite::{Connection, params};

use crate::content::{Content, Target};
use crate::database::{Contact, shared_conversation};
use crate::{Error, Result, now, outbox, responses, share_with_others, signal};

const MAX_EARLY_DELETIONS: i64 = 64;

pub fn delete(connection: &Connection, message: i64) -> Result<()> {
    let (conversation, target) = responses::target(connection, message)?;
    let content = Content::Delete {
        conversation: Some(shared_conversation(connection, conversation)?.identifier),
        target: target.clone(),
    };
    outbox::send_to_devices(connection, None, rand::random(), &content)?;
    remove(connection, conversation, &target)
}

pub fn receive(
    connection: &Connection,
    sender: &Contact,
    conversation: i64,
    target: &Target,
) -> Result<()> {
    let is_author = sender.identity.as_ref() == Some(&target.author);
    if !is_author && !sender.is_own_device() {
        return Err(Error::InvalidMessage);
    }
    remove(connection, conversation, target)
}

pub fn is_deleted(
    connection: &Connection,
    conversation: i64,
    target: &Target,
) -> Result<bool> {
    let statement = "SELECT EXISTS (SELECT 1 FROM deletions
         WHERE conversation = ? AND author = ? AND message = ?)";
    let values = params![conversation, target.author, target.message];
    Ok(connection.query_row(statement, values, |row| row.get(0))?)
}

fn remove(connection: &Connection, conversation: i64, target: &Target) -> Result<()> {
    let deleted = connection.execute(
        "DELETE FROM messages WHERE conversation = ? AND author = ? AND identifier = ?",
        params![conversation, target.author, target.message],
    )?;
    if target.author == signal::own_identity(connection)? {
        connection.execute("DELETE FROM outbox WHERE message = ?", [target.message])?;
        // Others only believe the device that wrote the message.
        return share_with_others(
            connection,
            conversation,
            rand::random(),
            |identifier| Content::Delete {
                conversation: identifier,
                target: target.clone(),
            },
        );
    }
    if deleted > 0 {
        return Ok(());
    }
    // Deletions can overtake their message.
    connection.execute(
        "INSERT OR IGNORE INTO deletions (conversation, author, message, received_at)
         SELECT ?1, ?2, ?3, ?4 WHERE ?5 >
             (SELECT count(*) FROM deletions WHERE conversation = ?1 AND author = ?2)",
        params![
            conversation,
            target.author,
            target.message,
            now(),
            MAX_EARLY_DELETIONS,
        ],
    )?;
    Ok(())
}
