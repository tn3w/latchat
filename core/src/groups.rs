// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha512};

use crate::content::{Content, Identifier, Member, SharedConversation};
use crate::database::{
    Contact, ContactState, DAY, NewContact, clean_name, connected_contact, contact,
    conversation_by_identifier, create_contact, create_conversation, devices, own_name,
    pick_mailbox, query_all, select_contacts, set_verified, settings,
    shared_conversation, store_notice, text_setting,
};
use crate::devices::own_standing;
use crate::outbox::{send, send_card};
use crate::secret::{Secret, Side};
use crate::signal::{create_card, own_identity};
use crate::{Error, Notice, Result, now};

const MAX_MEMBERS: usize = 32;
// Every member can cost a connection, so nobody may add any number of them.
pub const MAX_GROUPS_PER_ADMIN: i64 = 8;
const MAX_HIDDEN_CONTACTS: i64 = 1024;
pub const MAX_LISTED_MEMBERS: usize = MAX_MEMBERS + 1;
const NUMBER_INTERVAL: i64 = DAY;
const NUMBER_PARTS: usize = 12;
const NUMBER_PART_BYTES: usize = 5;

pub struct Group {
    pub id: i64,
    pub identifier: Identifier,
    admin: Option<Vec<u8>>,
    own_name: String,
    own_person: Identifier,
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
    let statement = "SELECT id, identifier, admin, own_name, own_person
         FROM groups JOIN conversations USING (id) WHERE id = ?";
    let group = connection.query_row(statement, [id], |row| {
        Ok(Group {
            id: row.get(0)?,
            identifier: row.get(1)?,
            admin: row.get(2)?,
            own_name: row.get(3)?,
            own_person: row.get(4)?,
        })
    });
    Ok(group.optional()?)
}

pub fn create(connection: &Connection, name: &str, contacts: &[i64]) -> Result<i64> {
    let conversation = SharedConversation {
        timer: settings(connection)?.default_timer,
        ..SharedConversation::new(name)
    };
    let own_person = conversation.identifier;
    let id = insert(
        connection,
        &conversation,
        None,
        &own_name(connection)?,
        own_person,
    )?;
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
    let name = if device.is_own_device() {
        own_name(connection)?
    } else {
        device.name.clone()
    };
    connection.execute(
        "INSERT OR IGNORE INTO members (group_id, identity, person, name, contact)
         VALUES (?, ?, ?, ?, ?)",
        params![id, device.identity, person, name, device.id],
    )?;
    Ok(())
}

pub fn add_device(connection: &Connection, device: &Contact) -> Result<()> {
    // A group can arrive before its member is connected. An introduction then leads
    // nowhere if the member already knows this phone.
    connection.execute(
        "UPDATE members SET contact = ? WHERE identity = ? AND NOT EXISTS
         (SELECT 1 FROM contacts WHERE id = members.contact AND state = 'connected')",
        params![device.id, device.identity],
    )?;

    let memberships: Vec<(i64, Identifier)> = if device.is_own_device() {
        let statement = "SELECT id, identifier FROM groups JOIN conversations USING (id)
             WHERE admin IS NULL";
        query_all(connection, statement, [], |row| row.try_into())?
    } else {
        let statement = "SELECT DISTINCT groups.id, person FROM groups
             JOIN members ON group_id = groups.id
             JOIN contacts ON contacts.id = members.contact
             WHERE admin IS NULL AND conversation = ?";
        let values = [device.conversation];
        query_all(connection, statement, values, |row| row.try_into())?
    };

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
    let statement = "SELECT group_id FROM members JOIN groups ON groups.id = group_id
         WHERE admin IS NULL AND identity = ?";
    let led: Vec<i64> = query_all(connection, statement, [identity], |row| row.get(0))?;
    for id in led {
        delete_member(connection, id, identity)?;
        announce(connection, id)?;
    }
    Ok(())
}

fn delete_member(connection: &Connection, id: i64, identity: &[u8]) -> Result<()> {
    connection.execute(
        "DELETE FROM members WHERE group_id = ? AND identity = ?",
        params![id, identity],
    )?;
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
    let condition = "state = 'connected'
         AND id IN (SELECT contact FROM members WHERE group_id = ?)";
    select_contacts(connection, condition, [id])
}

pub fn has_member(connection: &Connection, id: i64, contact: &Contact) -> Result<bool> {
    let members = connected_members(connection, id)?;
    Ok(members
        .iter()
        .any(|member| member.identity == contact.identity))
}

// Covers keys, names and whose keys belong together, because the admin tells every
// member who the others are.
pub fn safety_number(connection: &Connection, id: i64) -> Result<String> {
    let group = get(connection, id)?.ok_or(Error::UnknownConversation)?;
    let identifier = group.identifier;
    let mut listed = list_everybody(connection, group)?;
    listed.sort_by(|first, second| first.identity.cmp(&second.identity));

    let bytes = postcard::to_stdvec(&("latchat group", identifier, listed))?;
    // All 60 digits come from one hash, or an admin could search for two lists of
    // members with the same number.
    let digest = Sha512::digest(bytes);
    let (parts, _) = digest.as_chunks::<NUMBER_PART_BYTES>();
    Ok(parts
        .iter()
        .take(NUMBER_PARTS)
        .map(|part| part.iter().fold(0, |sum, byte| sum << 8 | u64::from(*byte)))
        .map(|part| format!("{:05}", part % 100_000))
        .collect())
}

// Does not depend on what others send, or they could ask whether the phone is online.
pub fn tell_a_number(connection: &Connection, chance: f64) -> Result<()> {
    if !rand::random_bool(chance) {
        return Ok(());
    }
    let statement =
        "SELECT group_id, contact FROM members JOIN contacts ON contacts.id = contact
         WHERE state = 'connected' AND coalesce(told_at, 0) < ?
         ORDER BY random() LIMIT 1";
    let oldest = now() - NUMBER_INTERVAL;
    let found: Option<(i64, i64)> = connection
        .query_row(statement, [oldest], |row| row.try_into())
        .optional()?;
    let Some((id, contact)) = found else {
        return Ok(());
    };
    let content = Content::GroupNumber {
        group: shared_conversation(connection, id)?.identifier,
        number: safety_number(connection, id)?,
    };
    send(connection, contact, content)?;
    connection.execute(
        "UPDATE members SET told_at = ? WHERE group_id = ? AND contact = ?",
        [now(), id, contact],
    )?;
    Ok(())
}

pub fn compare_number(
    connection: &Connection,
    id: i64,
    sender: &Contact,
    number: &str,
) -> Result<()> {
    let differs = number != safety_number(connection, id)?;
    connection.execute(
        "UPDATE members SET seen_number = ?1, seen_at = ?2,
         differs_since = CASE WHEN ?3 THEN coalesce(differs_since, ?2) END
         WHERE group_id = ?4 AND identity = ?5",
        params![number, now(), differs, id, sender.identity],
    )?;
    Ok(())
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

    let own = own_identity(connection)?;
    let Some(own_entry) = listed.iter().find(|member| member.identity == own) else {
        if let Some(group) = known {
            connection.execute("DELETE FROM members WHERE group_id = ?", [group.id])?;
        }
        return Ok(());
    };
    let own_name = clean_name(&own_entry.name);

    let is_new = known.is_none();
    let id = match known {
        Some(group) => group.id,
        None if groups_of(connection, sender)? >= MAX_GROUPS_PER_ADMIN => {
            return Err(Error::TooLarge);
        }
        None => {
            let admin = sender.identity.as_deref();
            insert(connection, conversation, admin, &own_name, own_entry.person)?
        }
    };
    let changed = connection.execute(
        "UPDATE groups SET own_name = ?1, own_person = ?2
         WHERE id = ?3 AND (own_name, own_person) != (?1, ?2)",
        params![own_name, own_entry.person, id],
    )?;
    if changed > 0 {
        set_verified(connection, id, false)?;
    }
    let others: Vec<&Member> = listed
        .iter()
        .filter(|member| member.identity != own)
        .collect();
    let current = members(connection, id)?;
    for KnownMember { member, .. } in &current {
        if !others.iter().any(|other| is_same(other, member)) {
            delete_member(connection, id, &member.identity)?;
        }
    }
    for member in others {
        let is_known = current.iter().any(|known| is_same(member, &known.member));
        if is_known {
            continue;
        }
        let group = conversation.identifier;
        meet(connection, id, group, sender, &own, member)?;
        if !is_new {
            let name = clean_name(&member.name);
            store_notice(connection, id, &Notice::MemberAdded { name })?;
        }
    }
    Ok(())
}

// Everything else would let the admin give the messages of one member to another.
fn is_same(listed: &Member, known: &Member) -> bool {
    listed.identity == known.identity
        && listed.person == known.person
        && clean_name(&listed.name) == known.name
}

fn meet(
    connection: &Connection,
    id: i64,
    group: Identifier,
    admin: &Contact,
    own: &[u8],
    member: &Member,
) -> Result<()> {
    let known = connected_contact(connection, &member.identity)?;
    let invites = known.is_none()
        && *own < *member.identity
        && hidden_contacts(connection)? < MAX_HIDDEN_CONTACTS;
    let contact = if invites {
        Some(invite_member(connection, group, admin, member)?)
    } else {
        known.map(|contact| contact.id)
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

fn invite_member(
    connection: &Connection,
    group: Identifier,
    admin: &Contact,
    member: &Member,
) -> Result<i64> {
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
    Ok(contact)
}

fn hidden_contacts(connection: &Connection) -> Result<i64> {
    let statement = "SELECT count(*) FROM contacts
         JOIN conversations ON conversations.id = conversation WHERE is_hidden";
    Ok(connection.query_row(statement, [], |row| row.get(0))?)
}

fn groups_of(connection: &Connection, admin: &Contact) -> Result<i64> {
    let statement = "SELECT count(*) FROM groups WHERE admin = ?";
    Ok(connection.query_row(statement, [&admin.identity], |row| row.get(0))?)
}

// Members choose their own names, so equal ones have to look different.
pub fn name_of(connection: &Connection, id: i64, contact: &Contact) -> Result<String> {
    let statement = "SELECT name, (SELECT count(DISTINCT person) FROM members AS other
             WHERE group_id = member.group_id AND name = member.name
             AND person < member.person)
         FROM members AS member WHERE group_id = ? AND identity = ?";
    let values = params![id, contact.identity];
    let found: Option<(String, i64)> = connection
        .query_row(statement, values, |row| row.try_into())
        .optional()?;
    Ok(match found {
        None => contact.name.clone(),
        Some((name, 0)) => name,
        Some((name, namesakes)) => format!("{name} ({})", namesakes + 1),
    })
}

pub fn person_of(connection: &Connection, id: i64, contact: &Contact) -> Result<Vec<u8>> {
    let statement = "SELECT person FROM members WHERE group_id = ? AND identity = ?";
    let person = connection
        .query_row(statement, params![id, contact.identity], |row| row.get(0))
        .optional()?;
    Ok(person.unwrap_or_else(|| b"contact".to_vec()))
}

fn hidden_conversation(connection: &Connection, name: &str) -> Result<i64> {
    let conversation = SharedConversation {
        is_hidden: true,
        ..SharedConversation::new(name)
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

    // Nobody needs this for themselves, but it would show that the phone is online.
    let are_members = recipient.id != sender.id
        && has_member(connection, group.id, sender)?
        && has_member(connection, group.id, &recipient)?;
    if !are_members {
        return Ok(());
    }
    let is_new = connection.execute(
        "INSERT OR IGNORE INTO introductions (group_id, sender, recipient)
         VALUES (?, ?, ?)",
        params![group.id, from, to],
    )? == 1;
    if !is_new {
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
    if hidden_contacts(connection)? >= MAX_HIDDEN_CONTACTS {
        return Err(Error::TooLarge);
    }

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
    if !members.iter().any(|known| known.contact == Some(sender.id)) {
        return Ok(());
    }
    remove_person(connection, group.id, sender.id)?;
    announce_if_led(connection, group.id)
}

pub fn announce_if_led(connection: &Connection, id: i64) -> Result<()> {
    if get(connection, id)?.is_some_and(|group| group.admin.is_none()) {
        announce(connection, id)?;
    }
    Ok(())
}

fn announce(connection: &Connection, id: i64) -> Result<()> {
    let conversation = shared_conversation(connection, id)?;
    let group = get(connection, id)?.ok_or(Error::UnknownConversation)?;
    let content = Content::Group {
        group: conversation.identifier,
        name: conversation.name,
        timer: conversation.timer,
        members: list_everybody(connection, group)?,
    };
    for contact in connected_members(connection, id)? {
        send(connection, contact.id, content.clone())?;
    }
    Ok(())
}

fn list_everybody(connection: &Connection, group: Group) -> Result<Vec<Member>> {
    let own = Member {
        identity: own_identity(connection)?,
        person: group.own_person,
        name: group.own_name,
    };
    let others = members(connection, group.id)?;
    Ok(others
        .into_iter()
        .map(|known| known.member)
        .chain([own])
        .collect())
}

fn members(connection: &Connection, id: i64) -> Result<Vec<KnownMember>> {
    let statement =
        "SELECT identity, person, name, contact FROM members WHERE group_id = ?";
    query_all(connection, statement, [id], |row| {
        Ok(KnownMember {
            member: Member {
                identity: row.get(0)?,
                person: row.get(1)?,
                name: row.get(2)?,
            },
            contact: row.get(3)?,
        })
    })
}

fn insert(
    connection: &Connection,
    conversation: &SharedConversation,
    admin: Option<&[u8]>,
    own_name: &str,
    own_person: Identifier,
) -> Result<i64> {
    let id = create_conversation(connection, conversation)?;
    connection.execute(
        "INSERT INTO groups (id, admin, own_name, own_person) VALUES (?, ?, ?, ?)",
        params![id, admin, own_name, own_person],
    )?;
    Ok(id)
}

fn remove_person(connection: &Connection, id: i64, member: i64) -> Result<Vec<i64>> {
    let statement = "DELETE FROM members WHERE group_id = ?1 AND person IN
         (SELECT person FROM members WHERE group_id = ?1 AND contact = ?2)
         RETURNING contact";
    let removed: Vec<Option<i64>> =
        query_all(connection, statement, [id, member], |row| row.get(0))?;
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
