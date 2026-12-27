// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::HashSet;

use libsignal_protocol::SignalProtocolError;
use rusqlite::{Connection, OptionalExtension, params};
use tracing::debug;

use crate::content::{
    CallOffer, Content, File, Fragment, Identifier, MAX_ENTRIES, MAX_FILE_SIZE,
    MAX_FRAGMENTS, MAX_POLL_OPTIONS, MAX_TEXT_SIZE, MIN_POLL_OPTIONS, Message, Poll,
    SharedConversation, Target,
};
use crate::database::{
    Contact, ContactState, Edited, NewMessage, clean_name, connect_contact, contact,
    conversation_by_identifier, edit_message, is_muted, is_newest, is_verified,
    mark_message_read, pick_mailbox, query_all, settings, shared_conversation,
    store_message, store_notice,
};
use crate::responses;
use crate::secret::{Secret, Side};
use crate::signal::{self, Card};
use crate::{Error, Notice, Result, deletions, devices, groups, now, outbox, tor};

const IDENTITY_SIZE: usize = 33;
const MAX_UNFINISHED_MESSAGES: i64 = 32;
const MAX_EARLY_MESSAGES: i64 = 16;
const MAX_EARLY_BYTES: i64 = 4 * 1024 * 1024;
const MAX_NUMBER_LENGTH: usize = 60;
// Shorter ones would delete messages before anybody could read them.
const MIN_TIMER: u32 = 30;

#[derive(PartialEq)]
pub enum Event {
    Changed,
    Repeated,
    Message {
        conversation: i64,
        sender: String,
        text: String,
    },
    MessageDeleted {
        conversation: i64,
    },
    Call {
        conversation: i64,
        sent_at: i64,
        offer: CallOffer,
        is_trusted: bool,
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

pub fn receive(connection: &Connection, id: i64, blob: &[u8]) -> Result<Vec<Event>> {
    let contact = contact(connection, id)?;
    let Some(sealed) = contact.open(blob) else {
        return Ok(Vec::new());
    };
    if contact.state == ContactState::Joining {
        return isolate(connection, || {
            join(connection, contact, &sealed)?;
            Ok(vec![Event::Changed])
        });
    }

    let hash = outbox::hash(blob);
    let decrypted = signal::decrypt(connection, id, &sealed);
    let is_duplicate = matches!(
        decrypted,
        Err(Error::Signal(SignalProtocolError::DuplicatedMessage(..)))
    );
    // Duplicates are confirmed again, because the first receipt may have been lost.
    if is_duplicate || decrypted.is_ok() {
        connection.execute(
            // Strangers could otherwise keep their connection after the group is left.
            "INSERT OR IGNORE INTO receipts (contact, hash, received_at)
             SELECT ?1, ?2, ?3 WHERE ?1 NOT IN
             (SELECT contacts.id FROM contacts
              JOIN conversations ON conversations.id = conversation WHERE is_hidden
              AND contacts.id NOT IN
                  (SELECT contact FROM members WHERE contact NOT NULL))",
            params![id, hash, now()],
        )?;
    }
    if is_duplicate {
        return Ok(vec![Event::Repeated]);
    }
    let plain = decrypted?;
    isolate(connection, || {
        let fragment: Fragment = postcard::from_bytes(&plain)?;
        let identifier = fragment.message;
        let Some(bytes) = assemble(connection, id, fragment)? else {
            return Ok(Vec::new());
        };
        let message: Message = postcard::from_bytes(&bytes)?;
        // Confirming receipts would never end.
        if matches!(message.content, Content::Receipt { .. }) {
            connection.execute(
                "DELETE FROM receipts WHERE contact = ? AND hash = ?",
                params![id, hash],
            )?;
        }
        apply_or_keep(connection, id, identifier, &bytes)
    })
}

// Undoing the decryption too would let the sender repeat an invalid message forever.
fn isolate(
    connection: &Connection,
    work: impl FnOnce() -> Result<Vec<Event>>,
) -> Result<Vec<Event>> {
    connection.execute_batch("SAVEPOINT content")?;
    let result = work();
    if result.is_err() {
        connection.execute_batch("ROLLBACK TO content")?;
    }
    connection.execute_batch("RELEASE content")?;
    match result {
        Err(error) if !error.is_storage() => {
            debug!("ignored a message: {error}");
            Ok(Vec::new())
        }
        other => other,
    }
}

fn apply_or_keep(
    connection: &Connection,
    id: i64,
    identifier: Identifier,
    bytes: &[u8],
) -> Result<Vec<Event>> {
    let applied = apply_with_early(connection, id, identifier, bytes);
    // Messages over different circuits can overtake each other.
    if matches!(applied, Err(Error::UnknownConversation)) {
        connection.execute(
            "INSERT OR IGNORE INTO early_messages
             (contact, identifier, bytes, received_at) SELECT ?1, ?2, ?3, ?4
             WHERE (SELECT count(*) < ?5
                 AND coalesce(sum(length(bytes)), 0) + length(?3) <= ?6
                 FROM early_messages WHERE contact = ?1)",
            params![
                id,
                identifier,
                bytes,
                now(),
                MAX_EARLY_MESSAGES,
                MAX_EARLY_BYTES
            ],
        )?;
        return Ok(Vec::new());
    }
    applied
}

fn apply_with_early(
    connection: &Connection,
    id: i64,
    identifier: Identifier,
    bytes: &[u8],
) -> Result<Vec<Event>> {
    let message: Message = postcard::from_bytes(bytes)?;
    let others_may_wait = matches!(
        message.content,
        Content::Hello { .. }
            | Content::InviteContact { .. }
            | Content::Group { .. }
            | Content::Text { .. }
    );
    let mut events = apply_valid(connection, id, identifier, message)?;
    if others_may_wait {
        events.extend(apply_early_messages(connection)?);
    }
    Ok(events)
}

fn apply_valid(
    connection: &Connection,
    id: i64,
    identifier: Identifier,
    message: Message,
) -> Result<Vec<Event>> {
    require_limits(&message.content)?;
    let applied = apply(connection, contact(connection, id)?, identifier, message)?;
    Ok(applied.into_iter().collect())
}

// One of them can be what another one waits for.
fn apply_early_messages(connection: &Connection) -> Result<Vec<Event>> {
    let statement = "SELECT rowid FROM early_messages";
    let mut events = Vec::new();
    loop {
        let waiting: Vec<i64> = query_all(connection, statement, [], |row| row.get(0))?;
        let mut has_progress = false;
        for row in waiting {
            if let Some(applied) = apply_early_message(connection, row)? {
                events.extend(applied);
                has_progress = true;
            }
        }
        if !has_progress {
            return Ok(events);
        }
    }
}

fn apply_early_message(connection: &Connection, row: i64) -> Result<Option<Vec<Event>>> {
    let statement =
        "SELECT contact, identifier, bytes FROM early_messages WHERE rowid = ?";
    let found: Option<(i64, Identifier, Vec<u8>)> = connection
        .query_row(statement, [row], |row| row.try_into())
        .optional()?;
    // The contact can have been removed by an earlier one.
    let Some((contact, identifier, bytes)) = found else {
        return Ok(None);
    };
    let mut is_still_early = false;
    let events = isolate(connection, || {
        let message = postcard::from_bytes(&bytes)?;
        let applied = apply_valid(connection, contact, identifier, message);
        is_still_early = matches!(applied, Err(Error::UnknownConversation));
        applied
    })?;
    if is_still_early {
        return Ok(None);
    }
    connection.execute("DELETE FROM early_messages WHERE rowid = ?", [row])?;
    Ok(Some(events))
}

fn require_limits(content: &Content) -> Result<()> {
    let is_within = match content {
        Content::Text {
            text,
            file,
            poll,
            reply_to,
            timer,
            ..
        } => {
            let size = file.as_ref().map_or(0, |file| file.bytes.len());
            let is_poll_valid = poll.as_ref().is_none_or(|poll| {
                file.is_none()
                    && (MIN_POLL_OPTIONS..=MAX_POLL_OPTIONS).contains(&poll.options.len())
            });
            text.len() <= MAX_TEXT_SIZE
                && size <= MAX_FILE_SIZE
                && is_poll_valid
                && reply_to
                    .as_ref()
                    .is_none_or(|target| is_identity(&target.author))
                && is_timer(*timer)
        }
        Content::Response { target, answer, .. } => {
            is_identity(&target.author) && responses::is_valid(answer)
        }
        Content::Edit { text, .. } => text.len() <= MAX_TEXT_SIZE,
        Content::Delete { author, .. } => is_identity(author),
        Content::Timer { seconds, .. } => is_timer(*seconds),
        Content::GroupNumber { number, .. } => number.len() <= MAX_NUMBER_LENGTH,
        Content::InviteContact {
            conversation,
            contact,
        } => {
            let timer = conversation.as_ref().map_or(0, |shared| shared.timer);
            is_identity(&contact.identity) && is_timer(timer)
        }
        Content::Receipt { hashes, .. } => hashes.len() <= MAX_ENTRIES,
        Content::Read { messages, .. } => messages.len() <= MAX_ENTRIES,
        Content::Group { members, timer, .. } => {
            let identities: HashSet<&[u8]> = members
                .iter()
                .map(|member| member.identity.as_slice())
                .collect();
            identities.len() == members.len()
                && members.len() <= groups::MAX_LISTED_MEMBERS
                && identities.iter().all(|identity| is_identity(identity))
                && is_timer(*timer)
        }
        Content::JoinDevice(device) => is_identity(&device.identity),
        _ => true,
    };
    is_within.then_some(()).ok_or(Error::TooLarge)
}

fn is_timer(seconds: u32) -> bool {
    seconds == 0 || seconds >= MIN_TIMER
}

fn is_identity(identity: &[u8]) -> bool {
    identity.len() == IDENTITY_SIZE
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
        standing: devices::own_standing(connection, &contact)?,
    };
    outbox::send_hello(connection, &contact, hello)?;

    devices::accept_standing(connection, &mut contact, card.standing)?;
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

    if deletions::is_partly_deleted(connection, contact, fragment.message)? {
        return Ok(None);
    }
    let count = |statement| -> Result<i64> {
        let values = params![contact, fragment.message];
        Ok(connection.query_row(statement, values, |row| row.get(0))?)
    };
    let unfinished = count(
        "SELECT count(DISTINCT message) FROM fragments
         WHERE contact = ? AND message != ?",
    )?;
    if unfinished >= MAX_UNFINISHED_MESSAGES {
        return Err(Error::TooLarge);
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
    let received =
        count("SELECT count(*) FROM fragments WHERE contact = ? AND message = ?")?;
    if received < total as i64 {
        return Ok(None);
    }

    let values = params![contact, fragment.message];
    let statement =
        "SELECT bytes FROM fragments WHERE contact = ? AND message = ? ORDER BY position";
    let parts: Vec<Vec<u8>> = query_all(connection, statement, values, |row| row.get(0))?;
    connection.execute(
        "DELETE FROM fragments WHERE contact = ? AND message = ?",
        values,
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
        return Err(if is_hello {
            Error::InvalidMessage
        } else {
            Error::UnknownConversation
        });
    }
    let is_receipt = matches!(message.content, Content::Receipt { .. });
    let is_limited =
        matches!(contact.state, ContactState::Leaving | ContactState::Waiting);
    if is_limited && !is_receipt {
        return Ok(None);
    }
    connection.execute(
        // Nobody reads the mailboxes of older secrets any more.
        "DELETE FROM outbox WHERE contact = ? AND secret NOT IN (?, coalesce(?, x''))",
        params![contact.id, contact.secret, contact.old_secret],
    )?;
    let is_newest =
        |subject: &[u8]| is_newest(connection, contact.id, subject, message.sequence);

    match message.content {
        Content::Hello {
            name,
            secret,
            server,
            standing,
        } => {
            connection.execute("DELETE FROM outbox WHERE contact = ?", [contact.id])?;
            devices::accept_standing(connection, &mut contact, standing)?;
            contact.name = name;
            contact.secret = Secret(secret);
            contact.writes_to = tor::parse_address(&server)?;
            connect_contact(connection, &contact)?;
            devices::connected(connection, contact.id)?;
        }
        Content::Renew { secret } => {
            if contact.side == Side::Joiner && is_newest(b"secret")? {
                outbox::replace_secret(connection, &contact, &Secret(secret))?;
            }
        }
        Content::Receipt { hashes, is_shown } => {
            outbox::confirm(connection, contact.id, &hashes, is_shown)?;
        }
        Content::Text {
            conversation,
            text,
            file,
            poll,
            reply_to,
            is_forwarded,
            timer,
        } => {
            let received = Received {
                conversation: locate(connection, &contact, conversation)?,
                identifier,
                sent_at: message.sent_at.min(now()),
                text,
                file,
                poll,
                reply_to,
                is_forwarded,
                timer,
            };
            return store(connection, &contact, received);
        }
        Content::Response {
            conversation,
            target,
            answer,
        } => {
            let conversation = locate(connection, &contact, conversation)?;
            let sender = (!contact.is_own_device()).then_some(&contact);
            let sent_at = message.sent_at.min(now());
            responses::store(
                connection,
                conversation,
                &target,
                sender,
                &answer,
                sent_at,
            )?;
        }
        Content::Edit {
            conversation,
            message: identifier,
            version,
            text,
        } => {
            let conversation = locate(connection, &contact, conversation)?;
            let author = contact.identity.ok_or(Error::NotConnected)?;
            let edited = Edited {
                conversation,
                author: &author,
                identifier,
                version,
                text: &text,
            };
            edit_message(connection, &edited)?;
        }
        Content::Delete {
            conversation,
            author,
            message: identifier,
        } => {
            let conversation = locate(connection, &contact, conversation)?;
            let was_known = deletions::receive(
                connection,
                &contact,
                conversation,
                &author,
                identifier,
            )?;
            if was_known {
                return Ok(Some(Event::MessageDeleted { conversation }));
            }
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
            let subject = [b"timer", conversation.to_be_bytes().as_slice()].concat();
            if is_newest(&subject)? {
                store_timer(connection, conversation, seconds)?;
            }
        }
        Content::Moved { server } => {
            let server = tor::parse_address(&server)?;
            if is_newest(b"server")? {
                outbox::move_to(connection, contact.id, &server)?;
            }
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
            let is_known = groups::find(connection, &group)?.is_some();
            if (is_known || may_open_group(connection, &contact)?) && is_newest(&group)? {
                groups::receive_update(connection, &contact, &conversation, &members)?;
            }
        }
        Content::GroupNumber { group, number } => {
            let subject = [b"number", group.as_slice()].concat();
            let id = locate(connection, &contact, Some(group))?;
            if is_newest(&subject)? {
                groups::compare_number(connection, id, &contact, &number)?;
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
        Content::Account { name, standing } => {
            devices::adopt_account(connection, &mut contact, &name, standing)?;
        }
        Content::JoinDevice(device) => {
            tor::parse_address(&device.server)?;
            devices::join_device(connection, &contact, &device)?;
        }
        Content::InviteContact {
            conversation,
            contact: introduced,
        } => {
            tor::parse_address(&introduced.server)?;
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
            tor::parse_address(&offer.onion)?;
            let conversation = locate(connection, &contact, None)?;
            let is_verified = is_verified(connection, contact.conversation)?;
            let settings = settings(connection)?.in_effect();
            return Ok((is_verified || !settings.lockdown).then_some(Event::Call {
                conversation,
                sent_at: message.sent_at,
                offer,
                // Being reached at once shows the caller that the phone is online.
                is_trusted: is_verified && settings.confirms_delivery,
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

fn may_open_group(connection: &Connection, sender: &Contact) -> Result<bool> {
    let Some(conversation) = sender.conversation else {
        return Ok(true);
    };
    // Deleted contacts must not be able to return with a new group.
    if shared_conversation(connection, conversation)?.is_hidden {
        return Ok(false);
    }
    Ok(!settings(connection)?.lockdown || is_verified(connection, sender.conversation)?)
}

fn locate(
    connection: &Connection,
    sender: &Contact,
    identifier: Option<Identifier>,
) -> Result<i64> {
    let Some(identifier) = identifier else {
        let conversation = sender.conversation.ok_or(Error::InvalidMessage)?;
        // People known only from a group may not write or call directly.
        if shared_conversation(connection, conversation)?.is_hidden {
            return Err(Error::InvalidMessage);
        }
        return Ok(conversation);
    };
    if sender.is_own_device() {
        let known = conversation_by_identifier(connection, &identifier)?;
        return known.ok_or(Error::UnknownConversation);
    }
    let group =
        groups::find(connection, &identifier)?.ok_or(Error::UnknownConversation)?;
    if !groups::has_member(connection, group.id, sender)? {
        // The admin may have added the sender, but the update is still on its way.
        return Err(Error::UnknownConversation);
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
    poll: Option<Poll>,
    reply_to: Option<Target>,
    is_forwarded: bool,
    timer: u32,
}

// A claimed type could start a parser that the user does not expect.
fn recognized_type(file: &File) -> &'static str {
    let is_audio = file.mime.starts_with("audio/");
    match file.bytes.as_slice() {
        [0xff, 0xd8, 0xff, ..] => "image/jpeg",
        [b'O', b'g', b'g', b'S', ..] => "audio/ogg",
        [_, _, _, _, b'f', b't', b'y', b'p', ..] if is_audio => "audio/mp4",
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => "video/mp4",
        _ => "application/octet-stream",
    }
}

fn store(
    connection: &Connection,
    sender: &Contact,
    received: Received,
) -> Result<Option<Event>> {
    let conversation = received.conversation;
    let is_own = sender.is_own_device();
    let is_file = received.file.is_some();
    let text = if is_file {
        clean_name(&received.text)
    } else {
        received.text
    };
    let is_group = groups::get(connection, conversation)?.is_some();
    if received.poll.is_some() && !is_group {
        return Err(Error::InvalidMessage);
    }
    let poll = received.poll.map(|poll| Poll {
        options: poll.options.iter().map(|text| clean_name(text)).collect(),
        ..poll
    });
    let author = sender.identity.as_ref().ok_or(Error::NotConnected)?;
    if deletions::is_deleted(connection, conversation, author, received.identifier)? {
        return Ok(None);
    }
    let sender_name = groups::name_of(connection, conversation, sender)?;
    let is_new = store_message(
        connection,
        &NewMessage {
            conversation,
            identifier: received.identifier,
            author,
            sender: (!is_own).then_some(&sender_name),
            text: &text,
            mime: received.file.as_ref().map(recognized_type),
            file: received.file.as_ref().map(|file| file.bytes.as_slice()),
            poll: poll.as_ref(),
            reply_to: received.reply_to.as_ref(),
            is_forwarded: received.is_forwarded,
            sent_at: received.sent_at,
            timer: received.timer,
            hides_delivery: is_own,
        },
    )?;
    if is_own || is_muted(connection, conversation)? {
        return Ok(Some(Event::Changed));
    }
    Ok(is_new.then_some(Event::Message {
        conversation,
        sender: sender_name,
        text,
    }))
}
