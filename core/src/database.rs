// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use std::fmt::Write;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use latchat_wire::{Address, ReadKey};
use rusqlite::functions::FunctionFlags;
use rusqlite::{Connection, OptionalExtension, Params, Row, params};
use unicode_security::skeleton;
use zeroize::Zeroizing;

use crate::content::{Identifier, MAX_NAME_LENGTH, Poll, SharedConversation, Target};
use crate::responses;
use crate::secret::{Secret, Side};
use crate::{
    Conversation, ConversationState, Error, FoundMessage, GroupMember, Mailbox,
    MemberWarning, MessageState, Notice, Quote, Result, Settings, StoredMessage, groups,
    now, signal, tor,
};

pub const DAY: i64 = 24 * 60 * 60 * 1000;
const INVITE_LIFETIME: i64 = 7 * DAY;
const DEVICE_INVITE_LIFETIME: i64 = 10 * 60 * 1000;
pub const UNDELIVERED_LIFETIME: i64 = 30 * DAY;
// Members who are rarely online need this long to follow a change.
const DIFFERENCE_PATIENCE: i64 = 2 * DAY;
const MAX_FOUND_MESSAGES: u32 = 100;

pub struct Database(Mutex<Connection>);

impl Database {
    pub fn open(path: &Path, key: &[u8]) -> Result<Self> {
        let mut literal = Zeroizing::new(String::with_capacity(2 * key.len() + 3));
        literal.push_str("x'");
        for byte in key {
            write!(literal, "{byte:02x}").map_err(|_| Error::Storage)?;
        }
        literal.push('\'');

        let connection = Connection::open(path)?;
        connection.pragma_update(None, "key", literal.as_str())?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        // Deleted messages must not stay on the flash storage, here and in the log.
        connection.pragma_update(None, "secure_delete", true)?;
        connection.pragma_update(None, "foreign_keys", true)?;

        let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
        connection.create_scalar_function("look", 1, flags, |context| {
            Ok(look(&context.get::<String>(0)?))
        })?;
        // SQLite itself only ignores the case of English letters.
        connection.create_scalar_function("contains", 2, flags, |context| {
            let text = context.get::<String>(0)?.to_lowercase();
            Ok(text.contains(&context.get::<String>(1)?))
        })?;

        let database = Self(Mutex::new(connection));
        database.transact(|transaction| {
            let version: i64 =
                transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
            if version == 0 {
                transaction.execute_batch(include_str!("schema.sql"))?;
                transaction.pragma_update(None, "user_version", 1)?;
                signal::create_identity(transaction)?;
                add_mailbox(transaction, tor::DEFAULT_SERVER, None)?;
            }
            forget_messages(transaction)?;
            forget_expired(transaction)?;
            Ok(())
        })?;
        Ok(database)
    }

    pub fn transact<T>(&self, work: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut connection = self.lock();
        let transaction = connection.transaction()?;
        let result = work(&transaction)?;
        transaction.commit()?;
        Ok(result)
    }

    // A panic rolls its transaction back, so the connection stays usable.
    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn empty_log(&self) -> Result<()> {
        self.lock()
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    }
}

pub fn query_all<T>(
    connection: &Connection,
    statement: &str,
    values: impl Params,
    read: impl FnMut(&Row) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut statement = connection.prepare_cached(statement)?;
    let rows = statement.query_map(values, read)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn forget_messages(connection: &Connection) -> Result<bool> {
    let forgotten =
        connection.execute("DELETE FROM messages WHERE expires_at <= ?", [now()])?;
    Ok(forgotten > 0)
}

pub fn forget_expired(connection: &Connection) -> Result<bool> {
    let now = now();
    let oldest = now - INVITE_LIFETIME;
    let mut forgotten = connection.execute(
        "DELETE FROM contacts WHERE
         ((state = 'joining' OR state = 'invited' AND identity IS NULL)
             AND created_at < ?1)
         OR (state = 'invited' AND conversation IS NULL AND NOT is_synced
             AND created_at < ?2)
         OR (state NOT IN ('connected', 'leaving') AND created_at < ?3)
         OR (state = 'leaving' AND NOT EXISTS
             (SELECT 1 FROM outbox WHERE contact = contacts.id))",
        [
            oldest,
            now - DEVICE_INVITE_LIFETIME,
            now - UNDELIVERED_LIFETIME,
        ],
    )?;
    forgotten += connection.execute(
        "DELETE FROM conversations WHERE created_at < ?
         AND id NOT IN (SELECT conversation FROM contacts WHERE conversation NOT NULL)
         AND id NOT IN (SELECT id FROM groups)
         AND id NOT IN (SELECT conversation FROM messages)",
        [oldest],
    )?;
    connection.execute(
        "DELETE FROM conversations WHERE is_hidden AND id NOT IN
             (SELECT conversation FROM contacts WHERE conversation NOT NULL
              AND (id IN (SELECT contact FROM members WHERE contact NOT NULL)
                   OR state = 'connected' AND id IN
                       (SELECT contact FROM outbox UNION SELECT contact FROM receipts)))",
        [],
    )?;
    connection.execute("DELETE FROM fragments WHERE received_at < ?", [oldest])?;
    connection.execute("DELETE FROM early_messages WHERE received_at < ?", [oldest])?;
    connection.execute(
        "DELETE FROM deletions WHERE received_at < ?",
        [now - UNDELIVERED_LIFETIME],
    )?;
    connection.execute(
        "DELETE FROM removed_devices WHERE removed_at < ?",
        [now - UNDELIVERED_LIFETIME],
    )?;
    connection.execute(
        "DELETE FROM responses WHERE received_at < ? AND NOT EXISTS
         (SELECT 1 FROM messages WHERE messages.conversation = responses.conversation
          AND messages.author = responses.author AND identifier = message)",
        [now - DAY],
    )?;
    connection.execute(
        // A contact who misses a new secret could never be reached again.
        "DELETE FROM outbox WHERE created_at < ? AND contact IN
         (SELECT id FROM contacts WHERE NOT is_inviter OR secret = outbox.secret)",
        [now - UNDELIVERED_LIFETIME],
    )?;
    connection.execute(
        "DELETE FROM mailboxes WHERE NOT is_active
         AND address NOT IN (SELECT reads_at FROM contacts)
         AND address NOT IN
             (SELECT moved_from FROM contacts WHERE moved_from IS NOT NULL)",
        [],
    )?;
    Ok(forgotten > 0)
}

pub fn setting(connection: &Connection, name: &str) -> Result<Option<Vec<u8>>> {
    let statement = "SELECT value FROM settings WHERE name = ?";
    Ok(connection
        .query_row(statement, [name], |row| row.get(0))
        .optional()?)
}

pub fn store_setting(connection: &Connection, name: &str, value: &[u8]) -> Result<()> {
    connection.execute(
        "REPLACE INTO settings (name, value) VALUES (?, ?)",
        params![name, value],
    )?;
    Ok(())
}

pub fn own_name(connection: &Connection) -> Result<String> {
    text_setting(connection, "name")
}

pub fn text_setting(connection: &Connection, name: &str) -> Result<String> {
    let text = setting(connection, name)?.unwrap_or_default();
    String::from_utf8(text).map_err(|_| Error::Storage)
}

pub fn settings(connection: &Connection) -> Result<Settings> {
    let Some(stored) = setting(connection, "settings")? else {
        return Ok(Settings::default());
    };
    serde_json::from_slice(&stored).map_err(|_| Error::Storage)
}

pub fn store_settings(connection: &Connection, settings: &Settings) -> Result<()> {
    let bytes = serde_json::to_vec(settings).map_err(|_| Error::Storage)?;
    store_setting(connection, "settings", &bytes)
}

pub fn mailboxes(connection: &Connection) -> Result<Vec<Mailbox>> {
    let statement =
        "SELECT address, seed IS NOT NULL FROM mailboxes WHERE is_active ORDER BY rowid";
    query_all(connection, statement, [], |row| {
        Ok(Mailbox {
            address: row.get(0)?,
            is_own: row.get(1)?,
        })
    })
}

pub fn hosted_seeds(connection: &Connection) -> Result<Vec<(String, [u8; 32])>> {
    let statement = "SELECT address, seed FROM mailboxes WHERE seed IS NOT NULL";
    query_all(connection, statement, [], |row| row.try_into())
}

#[derive(Default)]
pub struct Servers {
    pub shared: Vec<String>,
    pub hosted: Vec<String>,
    pub visited: Vec<String>,
    pub distrusted: Vec<String>,
}

impl Servers {
    pub fn is_shared(&self, server: &str) -> bool {
        self.shared.iter().any(|shared| shared == server)
    }

    pub fn is_hosted(&self, server: &str) -> bool {
        self.hosted.iter().any(|hosted| hosted == server)
    }

    // Only strangers from groups use these.
    pub fn is_distrusted(&self, server: &str) -> bool {
        self.distrusted
            .iter()
            .any(|distrusted| distrusted == server)
    }

    pub fn is_known(&self, server: &str) -> bool {
        self.is_shared(server) || self.is_hosted(server)
    }
}

pub fn servers(connection: &Connection) -> Result<Servers> {
    let select = |statement| query_all(connection, statement, [], |row| row.get(0));
    Ok(Servers {
        shared: select(
            "SELECT address FROM mailboxes WHERE is_active AND seed IS NULL ORDER BY 1",
        )?,
        hosted: select(
            "SELECT address FROM mailboxes WHERE seed IS NOT NULL ORDER BY 1",
        )?,
        visited: select(
            "SELECT reads_at FROM contacts
             UNION SELECT moved_from FROM contacts WHERE moved_from IS NOT NULL
             EXCEPT SELECT address FROM mailboxes WHERE is_active OR seed IS NOT NULL",
        )?,
        distrusted: select(
            "WITH used AS (
                 SELECT writes_to, coalesce(is_hidden, 0) AS is_hidden FROM contacts
                 LEFT JOIN conversations ON conversations.id = conversation
             )
             SELECT writes_to FROM used WHERE is_hidden
             EXCEPT SELECT writes_to FROM used WHERE NOT is_hidden
             EXCEPT SELECT address FROM mailboxes WHERE is_active OR seed IS NOT NULL",
        )?,
    })
}

pub fn decoy_secret(connection: &Connection) -> Result<Secret> {
    if let Some(stored) = setting(connection, "decoys")? {
        return Ok(Secret(stored.try_into().map_err(|_| Error::Storage)?));
    }
    let secret = Secret::random();
    store_setting(connection, "decoys", &secret.0)?;
    Ok(secret)
}

pub fn pick_mailbox(connection: &Connection) -> Result<String> {
    let statement =
        "SELECT address FROM mailboxes WHERE is_active ORDER BY random() LIMIT 1";
    Ok(connection.query_row(statement, [], |row| row.get(0))?)
}

pub fn add_mailbox(
    connection: &Connection,
    address: &str,
    seed: Option<[u8; 32]>,
) -> Result<()> {
    connection.execute(
        "INSERT INTO mailboxes (address, seed) VALUES (?, ?)
         ON CONFLICT DO UPDATE SET is_active = 1",
        params![address, seed],
    )?;
    Ok(())
}

pub fn read_at(connection: &Connection, contact: i64, server: &str) -> Result<()> {
    connection.execute(
        "UPDATE contacts SET moved_from = reads_at, reads_at = ? WHERE id = ?",
        params![server, contact],
    )?;
    Ok(())
}

pub fn finish_move(connection: &Connection, contact: i64, server: &str) -> Result<()> {
    connection.execute(
        "UPDATE contacts SET moved_from = NULL
         WHERE id = ? AND reads_at = ? AND moved_from IS NOT NULL",
        params![contact, server],
    )?;
    Ok(())
}

pub fn retire_mailbox(connection: &Connection, address: &str) -> Result<()> {
    if mailboxes(connection)?.len() < 2 {
        return Err(Error::LastMailbox);
    }
    connection.execute(
        "UPDATE mailboxes SET is_active = 0 WHERE address = ?",
        [address],
    )?;
    Ok(())
}

pub fn clean_name(name: &str) -> String {
    // Invisible letters and changes of direction could imitate another name.
    let is_visible = |letter: &char| {
        !letter.is_control()
            && !matches!(letter,
                '\u{ad}' | '\u{34f}' | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}'
                | '\u{180b}'..='\u{180f}' | '\u{2800}' | '\u{3164}' | '\u{ffa0}'
                | '\u{e0000}'..='\u{e007f}' | '\u{61c}' | '\u{200b}'
                | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}' | '\u{feff}')
    };
    let visible: String = name.chars().filter(is_visible).collect();
    let short: String = visible.trim().chars().take(MAX_NAME_LENGTH).collect();
    // Cleaning a name again must not change it, or members would see different names.
    short.trim_end().to_owned()
}

// Names that look the same to people have the same look.
pub fn look(name: &str) -> String {
    let is_ignored = |letter: &char| {
        matches!(letter,
            '\u{200c}'..='\u{200d}' | '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}')
    };
    let visible: String = name.chars().filter(|letter| !is_ignored(letter)).collect();
    // A large i looks like a small l.
    skeleton(&visible.to_lowercase())
        .map(|letter| if letter == 'i' { 'l' } else { letter })
        .collect()
}

pub fn is_newest(
    connection: &Connection,
    contact: i64,
    subject: &[u8],
    sequence: i64,
) -> Result<bool> {
    let changed = connection.execute(
        "INSERT INTO sequences (contact, subject, sequence) VALUES (?, ?, ?)
         ON CONFLICT DO UPDATE SET sequence = excluded.sequence
         WHERE excluded.sequence > sequence",
        params![contact, subject, sequence],
    )?;
    Ok(changed > 0)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ContactState {
    Invited,
    Joining,
    Waiting,
    Connected,
    Leaving,
}

#[derive(Clone)]
pub struct Contact {
    pub id: i64,
    pub conversation: Option<i64>,
    pub name: String,
    pub state: ContactState,
    pub secret: Secret,
    pub old_secret: Option<Secret>,
    pub side: Side,
    pub is_synced: bool,
    pub is_primary: bool,
    pub identity: Option<Vec<u8>>,
    pub endorsement: Option<Vec<u8>>,
    pub reads_at: String,
    pub moved_from: Option<String>,
    pub writes_to: String,
}

impl Contact {
    pub fn is_own_device(&self) -> bool {
        self.conversation.is_none()
    }

    pub fn open(&self, blob: &[u8]) -> Option<Vec<u8>> {
        self.secrets()
            .find_map(|secret| secret.open(self.side, blob))
    }

    pub fn read_keys(&self) -> impl Iterator<Item = ReadKey> {
        self.secrets().map(|secret| secret.read_key(self.side))
    }

    pub fn shared_addresses(&self) -> impl Iterator<Item = Address> {
        self.secrets().flat_map(|secret| {
            [Side::Inviter, Side::Joiner].map(|side| secret.write_address(side))
        })
    }

    fn secrets(&self) -> impl Iterator<Item = Secret> {
        [Some(self.secret), self.old_secret].into_iter().flatten()
    }
}

fn read_contact(row: &Row) -> rusqlite::Result<Contact> {
    let state: String = row.get(3)?;
    Ok(Contact {
        id: row.get(0)?,
        conversation: row.get(1)?,
        name: row.get(2)?,
        state: match state.as_str() {
            "invited" => ContactState::Invited,
            "joining" => ContactState::Joining,
            "waiting" => ContactState::Waiting,
            "leaving" => ContactState::Leaving,
            _ => ContactState::Connected,
        },
        secret: row.get(4)?,
        old_secret: row.get(5)?,
        side: row.get(6)?,
        is_synced: row.get(7)?,
        is_primary: row.get(8)?,
        identity: row.get(9)?,
        endorsement: row.get(10)?,
        reads_at: row.get(11)?,
        moved_from: row.get(12)?,
        writes_to: row.get(13)?,
    })
}

pub fn select_contacts(
    connection: &Connection,
    condition: &str,
    values: impl Params,
) -> Result<Vec<Contact>> {
    let statement = format!(
        "SELECT id, conversation, name, state, secret, old_secret, is_inviter, is_synced,
         is_primary, identity, endorsement, reads_at, moved_from, writes_to
         FROM contacts WHERE {condition}"
    );
    query_all(connection, &statement, values, read_contact)
}

pub fn contacts(connection: &Connection) -> Result<Vec<Contact>> {
    select_contacts(connection, "1", [])
}

pub fn contact(connection: &Connection, id: i64) -> Result<Contact> {
    let found = select_contacts(connection, "id = ?", [id])?;
    found.into_iter().next().ok_or(Error::UnknownConversation)
}

pub fn connected_contact(
    connection: &Connection,
    identity: &[u8],
) -> Result<Option<Contact>> {
    let condition = "identity = ? AND state = 'connected' ORDER BY id LIMIT 1";
    let found = select_contacts(connection, condition, [identity])?;
    Ok(found.into_iter().next())
}

pub fn devices(
    connection: &Connection,
    conversation: Option<i64>,
) -> Result<Vec<Contact>> {
    select_contacts(
        connection,
        "id IN (SELECT min(id) FROM contacts
         WHERE conversation IS ? AND state = 'connected' GROUP BY identity)",
        [conversation],
    )
}

pub fn all_devices(
    connection: &Connection,
    conversation: Option<i64>,
) -> Result<Vec<Contact>> {
    let condition = "conversation IS ? AND state != 'leaving'";
    select_contacts(connection, condition, [conversation])
}

pub fn invited_devices(connection: &Connection) -> Result<Vec<Contact>> {
    let condition = "conversation IS NULL AND state = 'invited' AND NOT is_synced";
    select_contacts(connection, condition, [])
}

pub fn conversation_by_identifier(
    connection: &Connection,
    identifier: &Identifier,
) -> Result<Option<i64>> {
    let statement = "SELECT id FROM conversations WHERE identifier = ?";
    Ok(connection
        .query_row(statement, [identifier], |row| row.get(0))
        .optional()?)
}

pub fn shared_conversation(
    connection: &Connection,
    id: i64,
) -> Result<SharedConversation> {
    let statement =
        "SELECT identifier, name, is_hidden, timer FROM conversations WHERE id = ?";
    let shared = connection.query_row(statement, [id], |row| {
        Ok(SharedConversation {
            identifier: row.get(0)?,
            name: row.get(1)?,
            is_hidden: row.get(2)?,
            timer: row.get(3)?,
        })
    });
    shared.optional()?.ok_or(Error::UnknownConversation)
}

pub fn create_conversation(
    connection: &Connection,
    conversation: &SharedConversation,
) -> Result<i64> {
    connection.execute(
        "INSERT INTO conversations (identifier, name, created_at, is_hidden, timer)
         VALUES (?, ?, ?, ?, ?)",
        params![
            conversation.identifier,
            clean_name(&conversation.name),
            now(),
            conversation.is_hidden,
            conversation.timer,
        ],
    )?;
    Ok(connection.last_insert_rowid())
}

pub struct NewContact<'a> {
    pub conversation: Option<i64>,
    pub name: &'a str,
    pub side: Side,
    pub secret: Secret,
    pub server: &'a str,
    pub identity: Option<&'a [u8]>,
    pub is_synced: bool,
    pub is_primary: bool,
}

pub fn create_contact(connection: &Connection, contact: &NewContact) -> Result<i64> {
    let state = match contact.side {
        Side::Inviter => "invited",
        Side::Joiner => "joining",
    };
    connection.execute(
        "INSERT INTO contacts (conversation, name, state, secret, is_inviter, is_synced,
         is_primary, identity, reads_at, writes_to, created_at, renewed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10, ?10)",
        params![
            contact.conversation,
            clean_name(contact.name),
            state,
            contact.secret,
            contact.side,
            contact.is_synced,
            contact.is_primary,
            contact.identity,
            contact.server,
            now(),
        ],
    )?;
    Ok(connection.last_insert_rowid())
}

pub fn connect_contact(connection: &Connection, contact: &Contact) -> Result<()> {
    connection.execute(
        "UPDATE contacts SET state = 'connected', name = ?, secret = ?, is_primary = ?,
         endorsement = ?, reads_at = ?, writes_to = ? WHERE id = ?",
        params![
            clean_name(&contact.name),
            contact.secret,
            contact.is_primary,
            contact.endorsement,
            contact.reads_at,
            contact.writes_to,
            contact.id,
        ],
    )?;
    connection.execute(
        "UPDATE conversations SET name = ?1 WHERE id = ?2 AND NOT EXISTS
         (SELECT 1 FROM contacts
          WHERE conversation = ?2 AND state = 'connected' AND id != ?3)",
        params![clean_name(&contact.name), contact.conversation, contact.id],
    )?;
    Ok(())
}

pub struct NewMessage<'a> {
    pub conversation: i64,
    pub identifier: Identifier,
    pub author: &'a [u8],
    pub sender: Option<&'a str>,
    pub text: &'a str,
    pub mime: Option<&'a str>,
    pub file: Option<&'a [u8]>,
    pub poll: Option<&'a Poll>,
    pub reply_to: Option<&'a Target>,
    pub is_forwarded: bool,
    pub sent_at: i64,
    pub timer: u32,
    pub hides_delivery: bool,
}

pub fn store_message(connection: &Connection, message: &NewMessage) -> Result<bool> {
    let is_own = message.sender.is_none();
    let lifetime = i64::from(message.timer) * 1000;
    let expires_at = (is_own && lifetime > 0).then(|| message.sent_at + lifetime);
    let poll = message.poll.map(serde_json::to_string).transpose();
    let stored = connection.execute(
        "INSERT OR IGNORE INTO messages (conversation, identifier, author, sender, text,
         mime, file, poll, reply_author, reply_message, reply_fingerprint, fingerprint,
         sent_at, is_read, timer, expires_at, hides_delivery, is_forwarded)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            message.conversation,
            message.identifier,
            message.author,
            message.sender,
            message.text,
            message.mime,
            message.file,
            poll.map_err(|_| Error::Storage)?,
            message.reply_to.map(|target| &target.author),
            message.reply_to.map(|target| target.message),
            message.reply_to.map(|target| target.fingerprint),
            responses::fingerprint(
                message.text,
                message.poll,
                message.file,
                message.reply_to
            )?,
            message.sent_at,
            is_own,
            message.timer,
            expires_at,
            message.hides_delivery,
            message.is_forwarded,
        ],
    )?;
    Ok(stored == 1)
}

pub struct Edited<'a> {
    pub conversation: i64,
    pub author: &'a [u8],
    pub identifier: Identifier,
    pub version: u32,
    pub text: &'a str,
}

pub fn edit_message(connection: &Connection, edited: &Edited) -> Result<()> {
    let statement = "SELECT id, reply_author, reply_message, reply_fingerprint
         FROM messages WHERE conversation = ? AND author = ? AND identifier = ?
         AND mime IS NULL AND poll IS NULL";
    let values = params![edited.conversation, edited.author, edited.identifier];
    let found = connection.query_row(statement, values, |row| {
        let author: Option<Vec<u8>> = row.get(1)?;
        let reply_to = match author {
            Some(author) => Some(Target {
                author,
                message: row.get(2)?,
                fingerprint: row.get(3)?,
            }),
            None => None,
        };
        Ok((row.get(0)?, reply_to))
    });
    // An edit can overtake its message.
    let (id, reply_to): (i64, _) = found.optional()?.ok_or(Error::UnknownConversation)?;
    // Answers to the old text no longer match, so they never appear below the new one.
    let fingerprint = responses::fingerprint(edited.text, None, None, reply_to.as_ref())?;
    connection.execute(
        "UPDATE messages SET text = ?1, fingerprint = ?2, version = ?3
         WHERE id = ?4 AND version < ?3",
        params![edited.text, fingerprint, edited.version, id],
    )?;
    Ok(())
}

pub fn store_notice(
    connection: &Connection,
    conversation: i64,
    notice: &Notice,
) -> Result<()> {
    let notice = serde_json::to_string(notice).map_err(|_| Error::Storage)?;
    let identifier: Identifier = rand::random();
    connection.execute(
        "INSERT INTO messages
         (conversation, identifier, author, text, notice, sent_at, is_read, timer)
         VALUES (?, ?, x'', '', ?, ?, 1, 0)",
        params![conversation, identifier, notice, now()],
    )?;
    Ok(())
}

pub fn mark_read(connection: &Connection, conversation: i64) -> Result<Vec<Identifier>> {
    let statement =
        "SELECT identifier FROM messages WHERE conversation = ? AND NOT is_read";
    let unread = query_all(connection, statement, [conversation], |row| row.get(0))?;
    for identifier in &unread {
        mark_message_read(connection, conversation, identifier)?;
    }
    Ok(unread)
}

pub fn mark_message_read(
    connection: &Connection,
    conversation: i64,
    identifier: &Identifier,
) -> Result<()> {
    connection.execute(
        "UPDATE messages SET is_read = 1,
         expires_at = CASE WHEN timer > 0 THEN ? + timer * 1000 END
         WHERE conversation = ? AND identifier = ? AND NOT is_read",
        params![now(), conversation, identifier],
    )?;
    Ok(())
}

pub fn messages(
    connection: &Connection,
    conversation: i64,
    count: u32,
) -> Result<Vec<StoredMessage>> {
    let recipients: i64 = connection.query_row(
        "SELECT max(1, count(DISTINCT identity)) FROM contacts
         WHERE conversation = ? AND state = 'connected'",
        [conversation],
        |row| row.get(0),
    )?;
    let statement = "WITH waiting AS (
             SELECT message, contact, max(stored_at IS NULL) AS is_unsent
             FROM outbox JOIN contacts ON contacts.id = contact
             WHERE conversation IS NOT NULL AND message IS NOT NULL
             GROUP BY message, contact
         )
         SELECT shown.id, shown.sender, shown.text, shown.mime, shown.notice,
         shown.sent_at, shown.expires_at, shown.is_seen, shown.hides_delivery,
         (SELECT count(*) FROM waiting WHERE message = shown.identifier),
         (SELECT count(*) FROM waiting
          WHERE message = shown.identifier AND is_unsent),
         hex(shown.author), shown.author, shown.identifier, shown.poll,
         shown.reply_author IS NOT NULL, quoted.sender, substr(quoted.text, 1, 200),
         shown.author = ?4 OR shown.author IN (SELECT identity FROM contacts
          WHERE conversation IS NULL AND state = 'connected'),
         shown.author = ?4, shown.version > 0, shown.is_forwarded
         FROM messages AS shown
         LEFT JOIN messages AS quoted ON quoted.conversation = shown.conversation
             AND quoted.author = shown.reply_author
             AND quoted.identifier = shown.reply_message
             AND quoted.fingerprint = shown.reply_fingerprint
             AND (quoted.expires_at IS NULL OR quoted.expires_at > ?2)
         WHERE shown.conversation = ?1
             AND (shown.expires_at IS NULL OR shown.expires_at > ?2)
         ORDER BY shown.id DESC LIMIT ?3";
    let own = signal::own_identity(connection)?;
    let values = params![conversation, now(), count, own];
    let responses = responses::all(connection, conversation)?;
    let mut messages = query_all(connection, statement, values, |row| {
        let target = (row.get(12)?, row.get(13)?);
        let responses = responses.get(&target).map_or(&[][..], Vec::as_slice);
        let text: String = row.get(2)?;
        let poll: Option<String> = row.get(14)?;
        let sender: Option<String> = row.get(1)?;
        let notice: Option<String> = row.get(4)?;
        let (is_seen, hides_delivery): (bool, bool) = (row.get(7)?, row.get(8)?);
        let (undelivered, unsent): (i64, i64) = (row.get(9)?, row.get(10)?);
        let state = if sender.is_some() {
            MessageState::Received
        } else if is_seen {
            MessageState::Read
        } else if unsent >= recipients {
            MessageState::Sending
        } else if undelivered >= recipients || hides_delivery {
            MessageState::Sent
        } else {
            MessageState::Delivered
        };
        let quote = if row.get(15)? {
            Some(Quote {
                sender: row.get(16)?,
                text: row.get(17)?,
            })
        } else {
            None
        };
        Ok(StoredMessage {
            id: row.get(0)?,
            sender,
            author: row.get(11)?,
            mime: row.get(3)?,
            notice: notice.and_then(|notice| serde_json::from_str(&notice).ok()),
            sent_at: row.get(5)?,
            expires_at: row.get(6)?,
            state,
            reactions: responses::reactions(responses),
            is_deletable_for_all: row.get(18)?,
            is_from_this_device: row.get(19)?,
            is_edited: row.get(20)?,
            is_forwarded: row.get(21)?,
            quote,
            poll: poll
                .and_then(|poll| serde_json::from_str(&poll).ok())
                .map(|poll| responses::count(poll, responses)),
            text,
        })
    })?;
    messages.reverse();
    Ok(messages)
}

pub fn search(connection: &Connection, text: &str) -> Result<Vec<FoundMessage>> {
    let text = text.trim().to_lowercase();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let statement = "SELECT found.id, conversation, name, sender, substr(text, 1, 200),
         sent_at,
         (SELECT count(*) FROM messages AS newer
          WHERE newer.conversation = found.conversation AND newer.id > found.id
          AND (newer.expires_at IS NULL OR newer.expires_at > ?2))
         FROM messages AS found
         JOIN conversations ON conversations.id = conversation
         WHERE notice IS NULL AND contains(text, ?1)
             AND (expires_at IS NULL OR expires_at > ?2)
         ORDER BY found.id DESC LIMIT ?3";
    let values = params![text, now(), MAX_FOUND_MESSAGES];
    query_all(connection, statement, values, |row| {
        Ok(FoundMessage {
            id: row.get(0)?,
            conversation: row.get(1)?,
            name: row.get(2)?,
            sender: row.get(3)?,
            text: row.get(4)?,
            sent_at: row.get(5)?,
            newer_messages: row.get(6)?,
        })
    })
}

pub fn conversations(connection: &Connection) -> Result<Vec<Conversation>> {
    let statement = "SELECT conversations.id, name, groups.id IS NOT NULL, is_verified,
         conversations.timer,
         (SELECT state FROM contacts WHERE conversation = conversations.id
          ORDER BY state = 'connected' DESC LIMIT 1),
         substr(last.text, 1, 200), coalesce(last.sent_at, created_at) AS last_at,
         (SELECT count(*) FROM messages
          WHERE conversation = conversations.id AND NOT is_read), is_muted, draft, is_pinned
         FROM conversations
         LEFT JOIN groups USING (id)
         LEFT JOIN messages AS last ON last.id = (SELECT max(id) FROM messages
          WHERE conversation = conversations.id AND notice IS NULL)
         WHERE NOT is_hidden OR last.id IS NOT NULL
         ORDER BY is_pinned DESC, last_at DESC";
    query_all(connection, statement, [], |row| {
        let state: Option<String> = row.get(5)?;
        Ok(Conversation {
            id: row.get(0)?,
            name: row.get(1)?,
            is_group: row.get(2)?,
            is_verified: row.get(3)?,
            timer: row.get(4)?,
            state: match state.as_deref() {
                Some("invited") => ConversationState::Invited,
                Some("joining") => ConversationState::Joining,
                _ => ConversationState::Connected,
            },
            last_text: row.get(6)?,
            last_at: row.get(7)?,
            unread: row.get(8)?,
            is_muted: row.get(9)?,
            draft: row.get(10)?,
            is_pinned: row.get(11)?,
        })
    })
}

pub fn group_members(connection: &Connection, group: i64) -> Result<Vec<GroupMember>> {
    let statement = "WITH known AS (
             SELECT contacts.identity, look(conversations.name) AS look FROM contacts
             JOIN conversations ON conversations.id = conversation
             WHERE state = 'connected' AND NOT is_hidden
         )
         SELECT members.name, min(contact), min(iif(is_hidden, NULL, conversation)),
         max(coalesce(state = 'connected', 0)),
         min(coalesce(is_verified, 0))
             OR (SELECT is_verified FROM conversations WHERE id = ?1),
         max(look(members.name) IN (SELECT look FROM known) AND NOT EXISTS
             (SELECT 1 FROM known WHERE identity = members.identity
              AND look = look(members.name))),
         max(coalesce(seen_at - differs_since > ?2 AND seen_number != ?3, 0)),
         count(*)
         FROM members LEFT JOIN contacts ON contacts.id = contact
         LEFT JOIN conversations ON conversations.id = conversation
         WHERE group_id = ?1 AND (contact IS NULL OR conversation NOT NULL)
         GROUP BY person, members.name ORDER BY members.name";
    let number = groups::safety_number(connection, group)?;
    let values = params![group, DIFFERENCE_PATIENCE, number];
    query_all(connection, statement, values, |row| {
        let (imitates, differs): (bool, bool) = (row.get(5)?, row.get(6)?);
        Ok(GroupMember {
            name: row.get(0)?,
            contact: row.get(1)?,
            conversation: row.get(2)?,
            is_connected: row.get(3)?,
            is_verified: row.get(4)?,
            devices: row.get(7)?,
            warning: if imitates {
                Some(MemberWarning::NameOfContact)
            } else {
                differs.then_some(MemberWarning::OtherMembers)
            },
        })
    })
}

pub fn is_verified(connection: &Connection, conversation: Option<i64>) -> Result<bool> {
    let statement = "SELECT is_verified FROM conversations WHERE id = ?";
    let verified = connection
        .query_row(statement, [conversation], |row| row.get(0))
        .optional()?;
    Ok(verified.unwrap_or(false))
}

pub fn set_verified(connection: &Connection, id: i64, is_verified: bool) -> Result<()> {
    connection.execute(
        "UPDATE conversations SET is_verified = ? WHERE id = ?",
        params![is_verified, id],
    )?;
    Ok(())
}

pub fn is_muted(connection: &Connection, conversation: i64) -> Result<bool> {
    let statement = "SELECT is_muted FROM conversations WHERE id = ?";
    Ok(connection.query_row(statement, [conversation], |row| row.get(0))?)
}

pub fn set_muted(connection: &Connection, id: i64, is_muted: bool) -> Result<()> {
    connection.execute(
        "UPDATE conversations SET is_muted = ? WHERE id = ?",
        params![is_muted, id],
    )?;
    Ok(())
}

pub fn set_pinned(connection: &Connection, id: i64, is_pinned: bool) -> Result<()> {
    let statement = "UPDATE conversations SET is_pinned = ? WHERE id = ?";
    connection.execute(statement, params![is_pinned, id])?;
    Ok(())
}

pub fn set_draft(connection: &Connection, id: i64, text: &str) -> Result<()> {
    let statement = "UPDATE conversations SET draft = ? WHERE id = ?";
    connection.execute(statement, params![text, id])?;
    Ok(())
}

pub fn delete_conversation(connection: &Connection, id: i64) -> Result<()> {
    let is_member: bool = connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM members JOIN contacts ON contacts.id = contact
         WHERE conversation = ?)",
        [id],
        |row| row.get(0),
    )?;
    if !is_member {
        connection.execute("DELETE FROM conversations WHERE id = ?", [id])?;
        return Ok(());
    }

    // Deleting the contact would end the session that shared groups still need.
    connection.execute("DELETE FROM messages WHERE conversation = ?", [id])?;
    connection.execute(
        "UPDATE conversations SET is_hidden = 1, is_verified = 0 WHERE id = ?",
        [id],
    )?;
    Ok(())
}

pub fn erase(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "DELETE FROM conversations; DELETE FROM contacts; DELETE FROM mailboxes;
         DELETE FROM settings WHERE name != 'bridges';",
    )?;
    signal::create_identity(connection)?;
    add_mailbox(connection, tor::DEFAULT_SERVER, None)
}
