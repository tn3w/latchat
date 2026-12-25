use libsignal_protocol::SignalProtocolError;
use rusqlite::{Connection, params};

use crate::content::{
    CallOffer, Content, File, Fragment, Identifier, MAX_FRAGMENTS, Message,
    SharedConversation,
};
use crate::database::{
    Contact, ContactState, NewMessage, connect_contact, contact,
    conversation_by_identifier, is_verified, mark_message_read, pick_mailbox, settings,
    store_message, store_notice,
};
use crate::secret::Secret;
use crate::signal::{self, Card};
use crate::{Error, Notice, Result, devices, groups, now, outbox, tor};

pub enum Event {
    Changed,
    Message {
        conversation: i64,
        sender: String,
        text: String,
    },
    Call {
        conversation: i64,
        sent_at: i64,
        offer: CallOffer,
    },
    CallAnswered {
        call: Identifier,
    },
    CallEnded {
        conversation: i64,
        call: Identifier,
    },
    Unlinked,
}

pub fn receive(connection: &Connection, id: i64, blob: &[u8]) -> Result<Option<Event>> {
    let contact = contact(connection, id)?;
    let Some(sealed) = contact.secret.open(contact.side, blob) else {
        return Ok(None);
    };
    if contact.state == ContactState::Joining {
        join(connection, contact, &sealed)?;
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

fn join(connection: &Connection, mut contact: Contact, sealed: &[u8]) -> Result<()> {
    let card: Card = postcard::from_bytes(sealed)?;
    signal::start_session(connection, contact.id, &card)?;

    let secret = Secret::random();
    let server = pick_mailbox(connection)?;
    let hello = Content::Hello {
        name: groups::own_name_for(connection, &contact)?,
        secret: secret.0,
        server: server.clone(),
    };
    outbox::send_hello(connection, &contact, hello)?;

    contact.name = card.name;
    contact.secret = secret;
    contact.reads_at = server;
    connect_contact(connection, &contact)?;
    devices::connected(connection, contact.id)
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
    mut contact: Contact,
    identifier: Identifier,
    message: Message,
) -> Result<Option<Event>> {
    let is_hello = matches!(message.content, Content::Hello { .. });
    if is_hello != (contact.state == ContactState::Invited) {
        return Err(Error::InvalidMessage);
    }
    let is_receipt = matches!(message.content, Content::Receipt { .. });
    if contact.state == ContactState::Leaving && !is_receipt {
        return Ok(None);
    }
    connection.execute(
        "DELETE FROM outbox WHERE contact = ? AND secret != ?",
        params![contact.id, contact.secret],
    )?;

    match message.content {
        Content::Hello {
            name,
            secret,
            server,
        } => {
            connection.execute("DELETE FROM outbox WHERE contact = ?", [contact.id])?;
            contact.name = name;
            contact.secret = Secret(secret);
            contact.writes_to = tor::parse_address(&server)?;
            connect_contact(connection, &contact)?;
            devices::connected(connection, contact.id)?;
        }
        Content::Receipt { hashes, is_shown } => {
            outbox::confirm(connection, contact.id, &hashes, is_shown)?;
        }
        Content::Text {
            conversation,
            text,
            file,
            timer,
        } => {
            let received = Received {
                conversation: locate(connection, &contact, conversation)?,
                identifier,
                sent_at: message.sent_at.min(now()),
                text,
                file,
                timer,
            };
            return store(connection, &contact, received);
        }
        Content::Read {
            conversation,
            messages,
        } => {
            let conversation = locate(connection, &contact, conversation)?;
            mark_read(connection, &contact, conversation, &messages)?;
        }
        Content::Timer {
            conversation,
            seconds,
        } => {
            let conversation = locate(connection, &contact, conversation)?;
            store_timer(connection, conversation, seconds)?;
        }
        Content::Moved { server } => {
            outbox::move_to(connection, contact.id, &tor::parse_address(&server)?)?;
        }
        Content::Group {
            group,
            name,
            timer,
            members,
        } => {
            let conversation = SharedConversation {
                identifier: group,
                name,
                is_hidden: false,
                timer,
            };
            let is_allowed = contact.is_own_device()
                || !settings(connection)?.lockdown
                || groups::find(connection, &group)?.is_some()
                || is_verified(connection, contact.conversation)?;
            if is_allowed {
                groups::receive_update(connection, &contact, &conversation, &members)?;
            }
        }
        Content::LeaveGroup { group } => {
            groups::receive_leave(connection, &contact, group)?;
        }
        Content::Introduction {
            group,
            to,
            secret,
            server,
        } => {
            groups::forward_introduction(
                connection, &contact, group, &to, secret, server,
            )?;
        }
        Content::Introduced {
            group,
            from,
            secret,
            server,
        } => {
            let server = tor::parse_address(&server)?;
            groups::receive_introduction(
                connection, &contact, group, &from, secret, &server,
            )?;
        }
        Content::Account { name } => devices::adopt_account(connection, &contact, &name)?,
        Content::JoinDevice(device) => {
            tor::parse_address(&device.server)?;
            devices::join_device(connection, &contact, &device)?;
        }
        Content::InviteContact {
            conversation,
            contact: introduced,
        } => {
            devices::invite_contact(
                connection,
                &contact,
                conversation.as_ref(),
                &introduced,
            )?;
        }
        Content::RemoveDevice { identity } => {
            if devices::receive_removal(connection, &contact, &identity)? {
                return Ok(Some(Event::Unlinked));
            }
        }
        Content::Call(offer) => {
            let conversation = contact.conversation.ok_or(Error::InvalidMessage)?;
            let is_refused = settings(connection)?.lockdown
                && !is_verified(connection, contact.conversation)?;
            return Ok((!is_refused).then_some(Event::Call {
                conversation,
                sent_at: message.sent_at,
                offer,
            }));
        }
        Content::CallAnswered { call } => return Ok(Some(Event::CallAnswered { call })),
        Content::EndCall { call } => {
            let conversation = contact.conversation.ok_or(Error::InvalidMessage)?;
            return Ok(Some(Event::CallEnded { conversation, call }));
        }
    }
    Ok(Some(Event::Changed))
}

fn locate(
    connection: &Connection,
    sender: &Contact,
    identifier: Option<Identifier>,
) -> Result<i64> {
    let Some(identifier) = identifier else {
        return sender.conversation.ok_or(Error::InvalidMessage);
    };
    if sender.is_own_device() {
        let known = conversation_by_identifier(connection, &identifier)?;
        return known.ok_or(Error::InvalidMessage);
    }
    let group = groups::find(connection, &identifier)?.ok_or(Error::InvalidMessage)?;
    if !groups::has_member(connection, group.id, sender)? {
        return Err(Error::InvalidMessage);
    }
    Ok(group.id)
}

fn mark_read(
    connection: &Connection,
    sender: &Contact,
    conversation: i64,
    messages: &[Identifier],
) -> Result<()> {
    for identifier in messages {
        if sender.is_own_device() {
            mark_message_read(connection, conversation, identifier)?;
            continue;
        }
        connection.execute(
            "UPDATE messages SET is_seen = 1
             WHERE conversation = ? AND identifier = ? AND sender IS NULL",
            params![conversation, identifier],
        )?;
    }
    Ok(())
}

pub fn store_timer(connection: &Connection, id: i64, seconds: u32) -> Result<()> {
    connection.execute(
        "UPDATE conversations SET timer = ? WHERE id = ?",
        params![seconds, id],
    )?;
    store_notice(connection, id, &Notice::TimerChanged { seconds })
}

struct Received {
    conversation: i64,
    identifier: Identifier,
    sent_at: i64,
    text: String,
    file: Option<File>,
    timer: u32,
}

fn store(
    connection: &Connection,
    sender: &Contact,
    received: Received,
) -> Result<Option<Event>> {
    let is_own = sender.is_own_device();
    let is_new = store_message(
        connection,
        &NewMessage {
            conversation: received.conversation,
            identifier: received.identifier,
            sender: (!is_own).then_some(&sender.name),
            text: &received.text,
            mime: received.file.as_ref().map(|file| file.mime.as_str()),
            file: received.file.as_ref().map(|file| file.bytes.as_slice()),
            sent_at: received.sent_at,
            timer: received.timer,
            hides_delivery: is_own,
        },
    )?;
    if is_own {
        return Ok(Some(Event::Changed));
    }
    Ok(is_new.then(|| Event::Message {
        conversation: received.conversation,
        sender: sender.name.clone(),
        text: received.text,
    }))
}
