use rusqlite::{Connection, OptionalExtension, params};

use crate::content::{Content, Identifier, Member};
use crate::database::{
    connected_contact, contact, create_contact, create_conversation, own_name,
};
use crate::outbox::{send, send_card};
use crate::secret::{Secret, Side};
use crate::signal::{create_card, own_identity};
use crate::{Error, Result};

const MAX_MEMBERS: usize = 32;

pub struct Group {
    pub id: i64,
    pub identifier: Identifier,
    admin: Option<i64>,
}

pub fn find(connection: &Connection, identifier: &Identifier) -> Result<Option<Group>> {
    query(connection, "identifier = ?", identifier)
}

pub fn get(connection: &Connection, id: i64) -> Result<Option<Group>> {
    query(connection, "id = ?", id)
}

fn query(
    connection: &Connection,
    condition: &str,
    value: impl rusqlite::ToSql,
) -> Result<Option<Group>> {
    let statement = format!("SELECT id, identifier, admin FROM groups WHERE {condition}");
    let group = connection.query_row(&statement, [value], |row| {
        Ok(Group {
            id: row.get(0)?,
            identifier: row.get(1)?,
            admin: row.get(2)?,
        })
    });
    Ok(group.optional()?)
}

pub fn create(connection: &Connection, name: &str, contacts: &[i64]) -> Result<i64> {
    let id = insert(connection, rand::random(), name, None)?;
    add(connection, id, contacts)?;
    Ok(id)
}

pub fn add(connection: &Connection, id: i64, contacts: &[i64]) -> Result<()> {
    require_admin(connection, id)?;
    for contact_id in contacts {
        let contact = contact(connection, *contact_id)?;
        let identity = contact.identity.ok_or(Error::NotConnected)?;
        connection.execute(
            "INSERT OR IGNORE INTO members (group_id, identity, name, contact)
             VALUES (?, ?, ?, ?)",
            params![id, identity, contact.name, contact.id],
        )?;
    }
    if members(connection, id)?.len() > MAX_MEMBERS {
        return Err(Error::TooLarge);
    }
    announce(connection, id)
}

pub fn remove(connection: &Connection, id: i64, contact: i64) -> Result<()> {
    let group = require_admin(connection, id)?;
    remove_member(connection, id, contact)?;
    let content = Content::Group {
        group: group.identifier,
        name: String::new(),
        members: Vec::new(),
    };
    send(connection, contact, content)?;
    announce(connection, id)
}

pub fn leave(connection: &Connection, id: i64) -> Result<()> {
    let group = get(connection, id)?.ok_or(Error::UnknownConversation)?;
    for contact in connected_members(connection, id)? {
        send(
            connection,
            contact,
            Content::LeaveGroup {
                group: group.identifier,
            },
        )?;
    }
    connection.execute("DELETE FROM conversations WHERE id = ?", [id])?;
    Ok(())
}

pub fn connected_members(connection: &Connection, id: i64) -> Result<Vec<i64>> {
    let mut statement = connection.prepare_cached(
        "SELECT contact FROM members JOIN contacts ON contacts.id = contact
         WHERE group_id = ? AND state = 'connected'",
    )?;
    let contacts = statement.query_map([id], |row| row.get(0))?;
    Ok(contacts.collect::<rusqlite::Result<_>>()?)
}

pub fn has_member(connection: &Connection, id: i64, contact: i64) -> Result<bool> {
    Ok(connected_members(connection, id)?.contains(&contact))
}

pub fn receive_update(
    connection: &Connection,
    sender: i64,
    identifier: Identifier,
    name: &str,
    listed: Vec<Member>,
) -> Result<()> {
    let known = find(connection, &identifier)?;
    if known
        .as_ref()
        .is_some_and(|group| group.admin != Some(sender))
    {
        return Ok(());
    }

    let own = own_identity(connection)?.identity_key().serialize();
    let is_member = listed.iter().any(|member| *member.identity == *own);
    if !is_member || listed.len() > MAX_MEMBERS {
        if let Some(group) = known {
            connection.execute("DELETE FROM members WHERE group_id = ?", [group.id])?;
        }
        return Ok(());
    }

    let id = match known {
        Some(group) => group.id,
        None => insert(connection, identifier, name, Some(sender))?,
    };
    let admin = contact(connection, sender)?;
    let admin = Member {
        identity: admin.identity.ok_or(Error::NotConnected)?,
        name: admin.name,
    };
    let others: Vec<Member> = listed
        .into_iter()
        .chain([admin])
        .filter(|member| *member.identity != *own)
        .collect();

    let current = members(connection, id)?;
    for member in &current {
        if !others.iter().any(|other| other.identity == member.identity) {
            connection.execute(
                "DELETE FROM members WHERE group_id = ? AND identity = ?",
                params![id, member.identity],
            )?;
        }
    }
    for member in others {
        if !current
            .iter()
            .any(|known| known.identity == member.identity)
        {
            meet(connection, id, identifier, sender, &own, &member)?;
        }
    }
    Ok(())
}

fn meet(
    connection: &Connection,
    id: i64,
    group: Identifier,
    admin: i64,
    own: &[u8],
    member: &Member,
) -> Result<()> {
    let known =
        connected_contact(connection, &member.identity)?.map(|contact| contact.id);
    let invites = known.is_none() && *own < *member.identity;
    let contact = if invites {
        let (contact, secret) =
            create_invite(connection, &member.name, Some(&member.identity))?;
        let introduction = Content::Introduction {
            group,
            to: member.identity.clone(),
            secret: secret.0,
        };
        send(connection, admin, introduction)?;
        Some(contact)
    } else {
        known
    };

    connection.execute(
        "INSERT INTO members (group_id, identity, name, contact) VALUES (?, ?, ?, ?)",
        params![id, member.identity, member.name, contact],
    )?;
    Ok(())
}

pub fn create_invite(
    connection: &Connection,
    name: &str,
    identity: Option<&[u8]>,
) -> Result<(i64, Secret)> {
    let secret = Secret::random();
    let id = create_contact(connection, name, Side::Inviter, secret, identity)?;
    let card = create_card(connection, id, own_name(connection)?)?;
    send_card(connection, &contact(connection, id)?, &card)?;
    Ok((id, secret))
}

pub fn forward_introduction(
    connection: &Connection,
    sender: i64,
    identifier: Identifier,
    to: &[u8],
    secret: [u8; 32],
) -> Result<()> {
    let Some(group) = find(connection, &identifier)? else {
        return Ok(());
    };
    let recipient = connected_contact(connection, to)?;
    let from = contact(connection, sender)?.identity;
    let (Some(recipient), Some(from), None) = (recipient, from, group.admin) else {
        return Ok(());
    };

    let are_members = has_member(connection, group.id, sender)?
        && has_member(connection, group.id, recipient.id)?;
    if !are_members {
        return Ok(());
    }
    let introduced = Content::Introduced {
        group: identifier,
        from,
        secret,
    };
    send(connection, recipient.id, introduced)
}

pub fn receive_introduction(
    connection: &Connection,
    sender: i64,
    identifier: Identifier,
    from: &[u8],
    secret: [u8; 32],
) -> Result<()> {
    let group =
        find(connection, &identifier)?.filter(|group| group.admin == Some(sender));
    let Some(group) = group else {
        return Ok(());
    };
    let members = members(connection, group.id)?;
    let Some(member) = members.iter().find(|member| member.identity == from) else {
        return Ok(());
    };

    let secret = Secret(secret);
    let id = create_contact(connection, &member.name, Side::Joiner, secret, Some(from))?;
    connection.execute(
        "UPDATE members SET contact = ? WHERE group_id = ? AND identity = ?",
        params![id, group.id, from],
    )?;
    Ok(())
}

pub fn receive_leave(
    connection: &Connection,
    sender: i64,
    identifier: Identifier,
) -> Result<()> {
    let Some(group) = find(connection, &identifier)? else {
        return Ok(());
    };
    remove_member(connection, group.id, sender)?;
    if group.admin.is_none() {
        announce(connection, group.id)?;
    }
    Ok(())
}

fn announce(connection: &Connection, id: i64) -> Result<()> {
    let group = get(connection, id)?.ok_or(Error::UnknownConversation)?;
    let name: String = connection.query_row(
        "SELECT name FROM conversations WHERE id = ?",
        [id],
        |row| row.get(0),
    )?;
    let content = Content::Group {
        group: group.identifier,
        name,
        members: members(connection, id)?,
    };
    for contact in connected_members(connection, id)? {
        send(connection, contact, content.clone())?;
    }
    Ok(())
}

fn members(connection: &Connection, id: i64) -> Result<Vec<Member>> {
    let mut statement = connection
        .prepare_cached("SELECT identity, name FROM members WHERE group_id = ?")?;
    let members = statement.query_map([id], |row| {
        Ok(Member {
            identity: row.get(0)?,
            name: row.get(1)?,
        })
    })?;
    Ok(members.collect::<rusqlite::Result<_>>()?)
}

fn insert(
    connection: &Connection,
    identifier: Identifier,
    name: &str,
    admin: Option<i64>,
) -> Result<i64> {
    let id = create_conversation(connection, name)?;
    connection.execute(
        "INSERT INTO groups (id, identifier, admin) VALUES (?, ?, ?)",
        params![id, identifier, admin],
    )?;
    Ok(id)
}

fn remove_member(connection: &Connection, id: i64, contact: i64) -> Result<()> {
    connection.execute(
        "DELETE FROM members WHERE group_id = ? AND contact = ?",
        params![id, contact],
    )?;
    Ok(())
}

fn require_admin(connection: &Connection, id: i64) -> Result<Group> {
    get(connection, id)?
        .filter(|group| group.admin.is_none())
        .ok_or(Error::NotAdmin)
}
