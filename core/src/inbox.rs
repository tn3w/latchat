use libsignal_protocol::SignalProtocolError;
use rusqlite::{Connection, params};

use crate::content::{CallOffer, Content, Fragment, Identifier, MAX_FRAGMENTS, Message};
use crate::database::{
    Contact, NewMessage, connect_contact, contact, own_name, store_message,
};
use crate::secret::Secret;
use crate::signal::{self, Card};
use crate::{ConversationState, Error, Result, groups, now, outbox};

pub enum Event {
    Changed,
    Message {
        conversation: i64,
        sender: String,
        text: String,
    },
    Call {
        contact: i64,
        sent_at: i64,
        offer: CallOffer,
    },
    CallEnded {
        contact: i64,
        call: Identifier,
    },
}

pub fn receive(connection: &Connection, id: i64, blob: &[u8]) -> Result<Option<Event>> {
    let contact = contact(connection, id)?;
    let Some(sealed) = contact.secret.open(contact.side, blob) else {
        return Ok(None);
    };
    if contact.state == ConversationState::Joining {
        join(connection, &contact, &sealed)?;
        return Ok(Some(Event::Changed));
    }

    let decrypted = signal::decrypt(connection, id, &sealed);
    let is_duplicate = matches!(
        decrypted,
        Err(Error::Signal(SignalProtocolError::DuplicatedMessage(..)))
    );
    if is_duplicate || decrypted.is_ok() {
        connection.execute(
            "INSERT OR IGNORE INTO receipts (contact, hash) VALUES (?, ?)",
            params![id, outbox::hash(blob)],
        )?;
    }
    if is_duplicate {
        return Ok(None);
    }

    let fragment: Fragment = postcard::from_bytes(&decrypted?)?;
    let identifier = fragment.message;
    let Some(bytes) = assemble(connection, id, fragment)? else {
        return Ok(None);
    };
    let message: Message = postcard::from_bytes(&bytes)?;
    apply(connection, contact, identifier, message)
}

fn join(connection: &Connection, contact: &Contact, sealed: &[u8]) -> Result<()> {
    let card: Card = postcard::from_bytes(sealed)?;
    signal::start_session(connection, contact.id, &card)?;

    let secret = Secret::random();
    let hello = Content::Hello {
        name: own_name(connection)?,
        secret: secret.0,
    };
    outbox::send_hello(connection, contact, hello)?;
    connect_contact(connection, contact.id, &card.name, secret)
}

fn assemble(
    connection: &Connection,
    contact: i64,
    fragment: Fragment,
) -> Result<Option<Vec<u8>>> {
    let total = usize::from(fragment.total);
    if fragment.position >= fragment.total || total > MAX_FRAGMENTS {
        return Err(Error::InvalidMessage);
    }
    if total == 1 {
        return Ok(Some(fragment.bytes));
    }

    connection.execute(
        "INSERT OR IGNORE INTO fragments (contact, message, position, bytes, received_at)
         VALUES (?, ?, ?, ?, ?)",
        params![
            contact,
            fragment.message,
            fragment.position,
            fragment.bytes,
            now()
        ],
    )?;
    let mut statement = connection.prepare_cached(
        "SELECT bytes FROM fragments WHERE contact = ? AND message = ? ORDER BY position",
    )?;
    let parts: Vec<Vec<u8>> = statement
        .query_map(params![contact, fragment.message], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if parts.len() < total {
        return Ok(None);
    }

    connection.execute(
        "DELETE FROM fragments WHERE contact = ? AND message = ?",
        params![contact, fragment.message],
    )?;
    Ok(Some(parts.concat()))
}

fn apply(
    connection: &Connection,
    contact: Contact,
    identifier: Identifier,
    message: Message,
) -> Result<Option<Event>> {
    let is_hello = matches!(message.content, Content::Hello { .. });
    if is_hello != (contact.state == ConversationState::Invited) {
        return Err(Error::InvalidMessage);
    }
    connection.execute(
        "DELETE FROM outbox WHERE contact = ? AND secret != ?",
        params![contact.id, contact.secret],
    )?;

    match message.content {
        Content::Hello { name, secret } => {
            connection.execute("DELETE FROM outbox WHERE contact = ?", [contact.id])?;
            connect_contact(connection, contact.id, &name, Secret(secret))?;
        }
        Content::Receipt(hashes) => outbox::confirm(connection, contact.id, &hashes)?,
        Content::Text { group, text } => {
            let received = Received {
                group,
                text: &text,
                mime: None,
                file: None,
            };
            return store(connection, &contact, identifier, message.sent_at, received);
        }
        Content::File { group, file } => {
            let received = Received {
                group,
                text: &file.name,
                mime: Some(&file.mime),
                file: Some(&file.bytes),
            };
            return store(connection, &contact, identifier, message.sent_at, received);
        }
        Content::Group {
            group,
            name,
            members,
        } => {
            groups::receive_update(connection, contact.id, group, &name, members)?;
        }
        Content::LeaveGroup { group } => {
            groups::receive_leave(connection, contact.id, group)?;
        }
        Content::Introduction { group, to, secret } => {
            groups::forward_introduction(connection, contact.id, group, &to, secret)?;
        }
        Content::Introduced {
            group,
            from,
            secret,
        } => {
            groups::receive_introduction(connection, contact.id, group, &from, secret)?;
        }
        Content::Call(offer) => {
            let sent_at = message.sent_at;
            return Ok(Some(Event::Call {
                contact: contact.id,
                sent_at,
                offer,
            }));
        }
        Content::EndCall { call } => {
            return Ok(Some(Event::CallEnded {
                contact: contact.id,
                call,
            }));
        }
    }
    Ok(Some(Event::Changed))
}

struct Received<'a> {
    group: Option<Identifier>,
    text: &'a str,
    mime: Option<&'a str>,
    file: Option<&'a [u8]>,
}

fn store(
    connection: &Connection,
    contact: &Contact,
    identifier: Identifier,
    sent_at: i64,
    received: Received,
) -> Result<Option<Event>> {
    let conversation = match received.group {
        None => contact.id,
        Some(group) => {
            let group = groups::find(connection, &group)?.ok_or(Error::InvalidMessage)?;
            if !groups::has_member(connection, group.id, contact.id)? {
                return Err(Error::InvalidMessage);
            }
            group.id
        }
    };

    let is_new = store_message(
        connection,
        &NewMessage {
            conversation,
            identifier,
            sender: Some(&contact.name),
            text: received.text,
            mime: received.mime,
            file: received.file,
            sent_at: sent_at.min(now()),
        },
    )?;
    Ok(is_new.then(|| Event::Message {
        conversation,
        sender: contact.name.clone(),
        text: received.text.to_owned(),
    }))
}
