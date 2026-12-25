use std::path::Path;
use std::sync::Mutex;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use crate::content::Identifier;
use crate::secret::{Secret, Side};
use crate::{
    Conversation, ConversationState, Error, GroupMember, MessageState, Result,
    StoredMessage, now, signal,
};

const INVITE_LIFETIME: i64 = 7 * 24 * 60 * 60 * 1000;

pub struct Database(Mutex<Connection>);

impl Database {
    pub fn open(path: &Path, key: &[u8]) -> Result<Self> {
        let key: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
        let connection = Connection::open(path)?;
        connection.pragma_update(None, "key", format!("x'{key}'"))?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "secure_delete", true)?;
        connection.pragma_update(None, "foreign_keys", true)?;

        let database = Self(Mutex::new(connection));
        database.transact(|transaction| {
            let version: i64 =
                transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
            if version == 0 {
                transaction.execute_batch(include_str!("schema.sql"))?;
                transaction.pragma_update(None, "user_version", 1)?;
                signal::create_identity(transaction)?;
            }
            forget_expired(transaction)
        })?;
        Ok(database)
    }

    pub fn transact<T>(&self, work: impl FnOnce(&Transaction) -> Result<T>) -> Result<T> {
        let mut connection = self.0.lock().map_err(|_| Error::Storage)?;
        let transaction = connection.transaction()?;
        let result = work(&transaction)?;
        transaction.commit()?;
        Ok(result)
    }
}

fn forget_expired(connection: &Connection) -> Result<()> {
    let oldest = now() - INVITE_LIFETIME;
    connection.execute(
        "DELETE FROM conversations WHERE created_at < ? AND id IN
         (SELECT id FROM contacts WHERE state != 'connected' AND NOT is_introduced)",
        [oldest],
    )?;
    connection.execute("DELETE FROM fragments WHERE received_at < ?", [oldest])?;
    Ok(())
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
    let name = setting(connection, "name")?.unwrap_or_default();
    String::from_utf8(name).map_err(|_| Error::Storage)
}

#[derive(Clone)]
pub struct Contact {
    pub id: i64,
    pub name: String,
    pub state: ConversationState,
    pub secret: Secret,
    pub side: Side,
    pub identity: Option<Vec<u8>>,
}

const SELECT_CONTACTS: &str =
    "SELECT contacts.id, name, state, secret, is_inviter, identity
     FROM contacts JOIN conversations USING (id)";

fn read_contact(row: &Row) -> rusqlite::Result<Contact> {
    Ok(Contact {
        id: row.get(0)?,
        name: row.get(1)?,
        state: read_state(&row.get::<_, String>(2)?),
        secret: row.get(3)?,
        side: row.get(4)?,
        identity: row.get(5)?,
    })
}

fn read_state(state: &str) -> ConversationState {
    match state {
        "invited" => ConversationState::Invited,
        "joining" => ConversationState::Joining,
        _ => ConversationState::Connected,
    }
}

pub fn contacts(connection: &Connection) -> Result<Vec<Contact>> {
    let mut statement = connection.prepare_cached(SELECT_CONTACTS)?;
    let contacts = statement.query_map([], read_contact)?;
    Ok(contacts.collect::<rusqlite::Result<_>>()?)
}

pub fn contact(connection: &Connection, id: i64) -> Result<Contact> {
    let statement = format!("{SELECT_CONTACTS} WHERE contacts.id = ?");
    connection
        .query_row(&statement, [id], read_contact)
        .optional()?
        .ok_or(Error::UnknownConversation)
}

pub fn connected_contact(
    connection: &Connection,
    identity: &[u8],
) -> Result<Option<Contact>> {
    let statement = format!(
        "{SELECT_CONTACTS} WHERE identity = ? AND state = 'connected'
         ORDER BY contacts.id DESC LIMIT 1"
    );
    Ok(connection
        .query_row(&statement, [identity], read_contact)
        .optional()?)
}

pub fn create_conversation(connection: &Connection, name: &str) -> Result<i64> {
    connection.execute(
        "INSERT INTO conversations (name, created_at) VALUES (?, ?)",
        params![name, now()],
    )?;
    Ok(connection.last_insert_rowid())
}

pub fn create_contact(
    connection: &Connection,
    name: &str,
    side: Side,
    secret: Secret,
    identity: Option<&[u8]>,
) -> Result<i64> {
    let id = create_conversation(connection, name)?;
    let state = match side {
        Side::Inviter => "invited",
        Side::Joiner => "joining",
    };
    connection.execute(
        "INSERT INTO contacts (id, state, secret, is_inviter, is_introduced, identity)
         VALUES (?, ?, ?, ?, ?, ?)",
        params![id, state, secret, side, identity.is_some(), identity],
    )?;
    Ok(id)
}

pub fn connect_contact(
    connection: &Connection,
    id: i64,
    name: &str,
    secret: Secret,
) -> Result<()> {
    connection.execute(
        "UPDATE contacts SET state = 'connected', secret = ? WHERE id = ?",
        params![secret, id],
    )?;
    connection.execute(
        "UPDATE conversations SET name = ? WHERE id = ?",
        params![name, id],
    )?;
    Ok(())
}

pub struct NewMessage<'a> {
    pub conversation: i64,
    pub identifier: Identifier,
    pub sender: Option<&'a str>,
    pub text: &'a str,
    pub mime: Option<&'a str>,
    pub file: Option<&'a [u8]>,
    pub sent_at: i64,
}

pub fn store_message(connection: &Connection, message: &NewMessage) -> Result<bool> {
    let stored = connection.execute(
        "INSERT OR IGNORE INTO messages
         (conversation, identifier, sender, text, mime, file, sent_at, is_read)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            message.conversation,
            message.identifier,
            message.sender,
            message.text,
            message.mime,
            message.file,
            message.sent_at,
            message.sender.is_none(),
        ],
    )?;
    Ok(stored == 1)
}

pub fn messages(
    connection: &Connection,
    conversation: i64,
) -> Result<Vec<StoredMessage>> {
    let mut statement = connection.prepare_cached(
        "SELECT id, sender, text, mime, sent_at,
         (SELECT count(*) FROM outbox WHERE message = identifier),
         (SELECT count(*) FROM outbox WHERE message = identifier AND stored_at IS NULL)
         FROM messages WHERE conversation = ? ORDER BY id",
    )?;
    let messages = statement.query_map([conversation], |row| {
        let sender: Option<String> = row.get(1)?;
        let state = match (&sender, row.get(5)?, row.get(6)?) {
            (Some(_), _, _) => MessageState::Received,
            (None, 0, _) => MessageState::Delivered,
            (None, _, 0) => MessageState::Sent,
            _ => MessageState::Sending,
        };
        Ok(StoredMessage {
            id: row.get(0)?,
            sender,
            text: row.get(2)?,
            mime: row.get(3)?,
            sent_at: row.get(4)?,
            state,
        })
    })?;
    Ok(messages.collect::<rusqlite::Result<_>>()?)
}

pub fn conversations(connection: &Connection) -> Result<Vec<Conversation>> {
    let mut statement = connection.prepare_cached(
        "SELECT conversations.id, name, contacts.state, coalesce(is_verified, 0),
         last.text, coalesce(last.sent_at, created_at) AS last_at,
         (SELECT count(*) FROM messages
          WHERE conversation = conversations.id AND NOT is_read)
         FROM conversations
         LEFT JOIN contacts USING (id)
         LEFT JOIN messages AS last ON last.id =
         (SELECT max(id) FROM messages WHERE conversation = conversations.id)
         WHERE coalesce(is_introduced, 0) = 0 OR last.id IS NOT NULL
         ORDER BY last_at DESC",
    )?;
    let conversations = statement.query_map([], |row| {
        let state: Option<String> = row.get(2)?;
        Ok(Conversation {
            id: row.get(0)?,
            name: row.get(1)?,
            is_group: state.is_none(),
            state: read_state(state.as_deref().unwrap_or("connected")),
            is_verified: row.get(3)?,
            last_text: row.get(4)?,
            last_at: row.get(5)?,
            unread: row.get(6)?,
        })
    })?;
    Ok(conversations.collect::<rusqlite::Result<_>>()?)
}

pub fn group_members(connection: &Connection, group: i64) -> Result<Vec<GroupMember>> {
    let mut statement = connection.prepare_cached(
        "SELECT name, contact, coalesce(state = 'connected', 0)
         FROM members LEFT JOIN contacts ON contacts.id = contact
         WHERE group_id = ? ORDER BY name",
    )?;
    let members = statement.query_map([group], |row| {
        Ok(GroupMember {
            name: row.get(0)?,
            contact: row.get(1)?,
            is_connected: row.get(2)?,
        })
    })?;
    Ok(members.collect::<rusqlite::Result<_>>()?)
}

pub fn delete_conversation(connection: &Connection, id: i64) -> Result<()> {
    let is_member: bool = connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM members WHERE contact = ?)",
        [id],
        |row| row.get(0),
    )?;
    if !is_member {
        connection.execute("DELETE FROM conversations WHERE id = ?", [id])?;
        return Ok(());
    }

    connection.execute("DELETE FROM messages WHERE conversation = ?", [id])?;
    connection.execute("UPDATE contacts SET is_introduced = 1 WHERE id = ?", [id])?;
    Ok(())
}
