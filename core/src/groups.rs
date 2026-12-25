use rusqlite::{Connection, OptionalExtension, params};

use crate::content::{Content, Identifier, Member, SharedConversation};
use crate::database::{
    Contact, ContactState, NewContact, clean_name, connected_contact, contact,
    conversation_by_identifier, create_contact, create_conversation, devices, own_name,
    pick_mailbox, settings, shared_conversation, store_notice, text_setting,
};
use crate::devices::own_standing;
use crate::outbox::{send, send_card};
use crate::secret::{Secret, Side};
use crate::signal::{create_card, own_identity};
use crate::{Error, Notice, Result};

const MAX_MEMBERS: usize = 32;
const MAX_PENDING_MEMBERS: i64 = 64;
pub const MAX_LISTED_MEMBERS: usize = MAX_MEMBERS + 1;

pub struct Group {
    pub id: i64,
    pub identifier: Identifier,
    admin: Option<Vec<u8>>,
}

impl Group {
    fn is_led_by(&self, contact: &Contact) -> bool {
        self.admin.is_some() && self.admin == contact.identity
    }
}

struct KnownMember {
    member: Member,
    contact: Option<i64>,
}

pub fn find(connection: &Connection, identifier: &Identifier) -> Result<Option<Group>> {
    let Some(id) = conversation_by_identifier(connection, identifier)? else {
        return Ok(None);
    };
    get(connection, id)
}

pub fn get(connection: &Connection, id: i64) -> Result<Option<Group>> {
    let statement =
        "SELECT id, identifier, admin FROM groups JOIN conversations USING (id)
         WHERE id = ?";
    let group = connection.query_row(statement, [id], |row| {
        Ok(Group {
            id: row.get(0)?,
            identifier: row.get(1)?,
            admin: row.get(2)?,
        })
    });
    Ok(group.optional()?)
}

pub fn create(connection: &Connection, name: &str, contacts: &[i64]) -> Result<i64> {
    let conversation = SharedConversation {
        identifier: rand::random(),
        name: name.to_owned(),
        is_hidden: false,
        timer: settings(connection)?.default_timer,
    };
    let id = insert(connection, &conversation, None)?;
    let own_person = conversation.identifier;
    for device in devices(connection, None)? {
        insert_member(connection, id, own_person, &device)?;
    }
    add(connection, id, contacts)?;
    Ok(id)
}

pub fn add(connection: &Connection, id: i64, conversations: &[i64]) -> Result<()> {
    require_admin(connection, id)?;
    for conversation in conversations {
        let added = devices(connection, Some(*conversation))?;
        if added.is_empty() {
            return Err(Error::NotConnected);
        }
        let person = rand::random();
        for device in added {
            insert_member(connection, id, person, &device)?;
        }
    }
    if members(connection, id)?.len() > MAX_MEMBERS {
        return Err(Error::TooLarge);
    }
    announce(connection, id)
}

fn insert_member(
    connection: &Connection,
    id: i64,
    person: Identifier,
    device: &Contact,
) -> Result<()> {
    connection.execute(
        "INSERT OR IGNORE INTO members (group_id, identity, person, name, contact)
         VALUES (?, ?, ?, ?, ?)",
        params![id, device.identity, person, device.name, device.id],
    )?;
    Ok(())
}

pub fn add_device(connection: &Connection, device: &Contact) -> Result<()> {
    let mut statement = connection.prepare_cached(
        "SELECT DISTINCT groups.id, person FROM groups
         JOIN members ON group_id = groups.id
         JOIN contacts ON contacts.id = members.contact
         WHERE admin IS NULL AND conversation = ?",
    )?;
    let mut memberships: Vec<(i64, Identifier)> = statement
        .query_map([device.conversation], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    if device.is_own_device() {
        let mut statement = connection.prepare_cached(
            "SELECT id, identifier FROM groups JOIN conversations USING (id)
             WHERE admin IS NULL",
        )?;
        memberships = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
    }

    for (id, person) in memberships {
        if members(connection, id)?.len() >= MAX_MEMBERS {
            continue;
        }
        insert_member(connection, id, person, device)?;
        announce(connection, id)?;
    }
    Ok(())
}

pub fn remove(connection: &Connection, id: i64, contact: i64) -> Result<()> {
    let group = require_admin(connection, id)?;
    let removed = remove_person(connection, id, contact)?;
    let content = Content::Group {
        group: group.identifier,
        name: String::new(),
        timer: 0,
        members: Vec::new(),
    };
    for device in removed {
        send(connection, device, content.clone())?;
    }
    announce(connection, id)
}

pub fn remove_identity(connection: &Connection, identity: &[u8]) -> Result<()> {
    let mut statement = connection.prepare_cached(
        "SELECT group_id FROM members JOIN groups ON groups.id = group_id
         WHERE admin IS NULL AND identity = ?",
    )?;
    let led: Vec<i64> = statement
        .query_map([identity], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in led {
        connection.execute(
            "DELETE FROM members WHERE group_id = ? AND identity = ?",
            params![id, identity],
        )?;
        announce(connection, id)?;
    }
    Ok(())
}

pub fn leave(connection: &Connection, id: i64) -> Result<()> {
    let group = get(connection, id)?.ok_or(Error::UnknownConversation)?;
    for contact in connected_members(connection, id)? {
        let group = group.identifier;
        send(connection, contact.id, Content::LeaveGroup { group })?;
    }
    connection.execute("DELETE FROM conversations WHERE id = ?", [id])?;
    Ok(())
}

pub fn connected_members(connection: &Connection, id: i64) -> Result<Vec<Contact>> {
    let mut statement = connection.prepare_cached(
        "SELECT contact FROM members JOIN contacts ON contacts.id = contact
         WHERE group_id = ? AND state = 'connected'",
    )?;
    let ids: Vec<i64> = statement
        .query_map([id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    ids.into_iter().map(|id| contact(connection, id)).collect()
}

pub fn has_member(connection: &Connection, id: i64, contact: &Contact) -> Result<bool> {
    let members = connected_members(connection, id)?;
    Ok(members
        .iter()
        .any(|member| member.identity == contact.identity))
}

pub fn receive_update(
    connection: &Connection,
    sender: &Contact,
    conversation: &SharedConversation,
    listed: &[Member],
) -> Result<()> {
    let known = find(connection, &conversation.identifier)?;
    if known.as_ref().is_some_and(|group| !group.is_led_by(sender)) {
        return Ok(());
    }

    let own = own_identity(connection)?.identity_key().serialize();
    let is_member = listed.iter().any(|member| *member.identity == *own);
    if !is_member || listed.is_empty() {
        if let Some(group) = known {
            connection.execute("DELETE FROM members WHERE group_id = ?", [group.id])?;
        }
        return Ok(());
    }

    let is_new = known.is_none();
    let id = match known {
        Some(group) => group.id,
        None => insert(connection, conversation, sender.identity.as_deref())?,
    };
    let others: Vec<&Member> = listed
        .iter()
        .filter(|member| *member.identity != *own)
        .collect();
    let current = members(connection, id)?;
    for KnownMember { member, .. } in &current {
        if !others.iter().any(|other| other.identity == member.identity) {
            connection.execute(
                "DELETE FROM members WHERE group_id = ? AND identity = ?",
                params![id, member.identity],
            )?;
        }
    }
    for member in others {
        let is_known = current
            .iter()
            .any(|known| known.member.identity == member.identity);
        if !is_known {
            meet(
                connection,
                id,
                conversation.identifier,
                sender,
                &own,
                member,
            )?;
            if !is_new {
                let name = clean_name(&member.name);
                store_notice(connection, id, &Notice::MemberAdded { name })?;
            }
        }
    }
    Ok(())
}

fn meet(
    connection: &Connection,
    id: i64,
    group: Identifier,
    admin: &Contact,
    own: &[u8],
    member: &Member,
) -> Result<()> {
    let known =
        connected_contact(connection, &member.identity)?.map(|contact| contact.id);
    let invites = known.is_none()
        && *own < *member.identity
        && pending_members(connection)? < MAX_PENDING_MEMBERS;
    let contact = if invites {
        let secret = Secret::random();
        let server = pick_mailbox(connection)?;
        let contact = invite(
            connection,
            &NewContact {
                conversation: Some(hidden_conversation(connection, &member.name)?),
                name: &member.name,
                side: Side::Inviter,
                secret,
                server: &server,
                identity: Some(&member.identity),
                is_synced: false,
                is_primary: false,
            },
        )?;
        let introduction = Content::Introduction {
            group,
            to: member.identity.clone(),
            secret: secret.0,
            server,
        };
        send(connection, admin.id, introduction)?;
        Some(contact)
    } else {
        known
    };

    connection.execute(
        "INSERT INTO members (group_id, identity, person, name, contact)
         VALUES (?, ?, ?, ?, ?)",
        params![
            id,
            member.identity,
            member.person,
            clean_name(&member.name),
            contact
        ],
    )?;
    Ok(())
}

fn pending_members(connection: &Connection) -> Result<i64> {
    let statement = "SELECT count(*) FROM contacts
         JOIN conversations ON conversations.id = conversation
         WHERE is_hidden AND state != 'connected'";
    Ok(connection.query_row(statement, [], |row| row.get(0))?)
}

fn hidden_conversation(connection: &Connection, name: &str) -> Result<i64> {
    let conversation = SharedConversation {
        identifier: rand::random(),
        name: name.to_owned(),
        is_hidden: true,
        timer: 0,
    };
    create_conversation(connection, &conversation)
}

pub fn invite(connection: &Connection, invited: &NewContact) -> Result<i64> {
    let id = create_contact(connection, invited)?;
    let created = contact(connection, id)?;
    let name = own_name_for(connection, &created)?;
    let standing = own_standing(connection, &created)?;
    let card = create_card(connection, id, name, standing)?;
    send_card(connection, &created, &card)?;
    Ok(id)
}

pub fn own_name_for(connection: &Connection, contact: &Contact) -> Result<String> {
    if contact.is_own_device() {
        return text_setting(connection, "device");
    }
    own_name(connection)
}

pub fn forward_introduction(
    connection: &Connection,
    sender: &Contact,
    identifier: Identifier,
    to: &[u8],
    secret: [u8; 32],
    server: String,
) -> Result<()> {
    let Some(group) = find(connection, &identifier)? else {
        return Ok(());
    };
    let recipient = connected_contact(connection, to)?;
    let from = sender.identity.clone();
    let (Some(recipient), Some(from), None) = (recipient, from, &group.admin) else {
        return Ok(());
    };

    let are_members = has_member(connection, group.id, sender)?
        && has_member(connection, group.id, &recipient)?;
    if !are_members {
        return Ok(());
    }
    let introduced = Content::Introduced {
        group: identifier,
        from,
        secret,
        server,
    };
    send(connection, recipient.id, introduced)
}

pub fn receive_introduction(
    connection: &Connection,
    sender: &Contact,
    identifier: Identifier,
    from: &[u8],
    secret: [u8; 32],
    server: &str,
) -> Result<()> {
    let group = find(connection, &identifier)?.filter(|group| group.is_led_by(sender));
    let Some(group) = group else {
        return Ok(());
    };
    let members = members(connection, group.id)?;
    let known = members.iter().find(|known| known.member.identity == from);
    let Some(KnownMember {
        member,
        contact: None,
    }) = known
    else {
        return Ok(());
    };

    let id = create_contact(
        connection,
        &NewContact {
            conversation: Some(hidden_conversation(connection, &member.name)?),
            name: &member.name,
            side: Side::Joiner,
            secret: Secret(secret),
            server,
            identity: Some(from),
            is_synced: false,
            is_primary: false,
        },
    )?;
    connection.execute(
        "UPDATE members SET contact = ? WHERE group_id = ? AND identity = ?",
        params![id, group.id, from],
    )?;
    Ok(())
}

pub fn receive_leave(
    connection: &Connection,
    sender: &Contact,
    identifier: Identifier,
) -> Result<()> {
    let Some(group) = find(connection, &identifier)? else {
        return Ok(());
    };
    if sender.is_own_device() {
        connection.execute("DELETE FROM conversations WHERE id = ?", [group.id])?;
        return Ok(());
    }
    let members = members(connection, group.id)?;
    let leaving = members
        .iter()
        .find(|known| Some(&known.member.identity) == sender.identity.as_ref());
    if let Some(KnownMember {
        contact: Some(contact),
        ..
    }) = leaving
    {
        remove_person(connection, group.id, *contact)?;
    }
    if group.admin.is_none() {
        announce(connection, group.id)?;
    }
    Ok(())
}

fn announce(connection: &Connection, id: i64) -> Result<()> {
    let conversation = shared_conversation(connection, id)?;
    let own = Member {
        identity: own_identity(connection)?.identity_key().serialize().into(),
        person: conversation.identifier,
        name: own_name(connection)?,
    };
    let members = members(connection, id)?;
    let content = Content::Group {
        group: conversation.identifier,
        name: conversation.name,
        timer: conversation.timer,
        members: members
            .into_iter()
            .map(|known| known.member)
            .chain([own])
            .collect(),
    };
    for contact in connected_members(connection, id)? {
        send(connection, contact.id, content.clone())?;
    }
    Ok(())
}

fn members(connection: &Connection, id: i64) -> Result<Vec<KnownMember>> {
    let mut statement = connection.prepare_cached(
        "SELECT identity, person, name, contact FROM members WHERE group_id = ?",
    )?;
    let members = statement.query_map([id], |row| {
        Ok(KnownMember {
            member: Member {
                identity: row.get(0)?,
                person: row.get(1)?,
                name: row.get(2)?,
            },
            contact: row.get(3)?,
        })
    })?;
    Ok(members.collect::<rusqlite::Result<_>>()?)
}

fn insert(
    connection: &Connection,
    conversation: &SharedConversation,
    admin: Option<&[u8]>,
) -> Result<i64> {
    let id = create_conversation(connection, conversation)?;
    connection.execute(
        "INSERT INTO groups (id, admin) VALUES (?, ?)",
        params![id, admin],
    )?;
    Ok(id)
}

fn remove_person(connection: &Connection, id: i64, member: i64) -> Result<Vec<i64>> {
    let mut statement = connection.prepare_cached(
        "DELETE FROM members WHERE group_id = ?1 AND person IN
         (SELECT person FROM members WHERE group_id = ?1 AND contact = ?2)
         RETURNING contact",
    )?;
    let removed: Vec<Option<i64>> = statement
        .query_map([id, member], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut connected = Vec::new();
    for id in removed.into_iter().flatten() {
        if contact(connection, id)?.state == ContactState::Connected {
            connected.push(id);
        }
    }
    Ok(connected)
}

fn require_admin(connection: &Connection, id: i64) -> Result<Group> {
    get(connection, id)?
        .filter(|group| group.admin.is_none())
        .ok_or(Error::NotAdmin)
}
