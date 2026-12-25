use rusqlite::{Connection, params};

use crate::content::{Content, Introduction, SharedConversation};
use crate::database::{
    Contact, ContactState, NewContact, contact, conversation_by_identifier,
    create_contact, create_conversation, devices, has_device, own_name, set_verified,
    settings, shared_conversation, store_notice, store_setting,
};
use crate::outbox::{send, send_to_devices};
use crate::secret::{Secret, Side};
use crate::signal::own_identity;
use crate::{Error, Notice, Result, change_timer, groups};

const MAX_DEVICES: usize = 10;

pub fn connected(connection: &Connection, id: i64) -> Result<()> {
    let contact = contact(connection, id)?;
    groups::add_device(connection, &contact)?;
    let Some(conversation) = contact.conversation else {
        return link(connection, &contact);
    };

    let shared = shared_conversation(connection, conversation)?;
    if contact.is_synced || shared.is_hidden {
        return Ok(());
    }
    for device in devices(connection, None)? {
        introduce(connection, &device, &contact)?;
    }

    let timer = settings(connection)?.default_timer;
    let is_new = devices(connection, Some(conversation))?.len() == 1;
    if is_new && contact.side == Side::Inviter && timer > 0 {
        change_timer(connection, conversation, timer)?;
    }
    Ok(())
}

fn link(connection: &Connection, device: &Contact) -> Result<()> {
    if device.is_synced || device.side == Side::Joiner {
        return Ok(());
    }
    let name = own_name(connection)?;
    send(connection, device.id, Content::Account { name })?;

    let mut statement = connection.prepare_cached(
        "SELECT min(contacts.id) FROM contacts
         LEFT JOIN conversations ON conversations.id = conversation
         WHERE state = 'connected' AND contacts.id != ?
         AND (NOT coalesce(is_hidden, 0) OR identity IN (SELECT admin FROM groups))
         GROUP BY identity",
    )?;
    let known: Vec<i64> = statement
        .query_map([device.id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in known {
        introduce(connection, device, &contact(connection, id)?)?;
    }
    Ok(())
}

fn introduce(connection: &Connection, device: &Contact, contact: &Contact) -> Result<()> {
    let secret = Secret::random().0;
    let introduction = |of: &Contact| {
        Ok::<_, Error>(Introduction {
            name: of.name.clone(),
            identity: of.identity.clone().ok_or(Error::NotConnected)?,
            secret,
            server: device.writes_to.clone(),
        })
    };
    let conversation = contact
        .conversation
        .map(|id| shared_conversation(connection, id))
        .transpose()?;

    let mut joining = introduction(device)?;
    if conversation.is_some() {
        joining.name = own_name(connection)?;
    }
    send(connection, contact.id, Content::JoinDevice(joining))?;
    let inviting = Content::InviteContact {
        conversation,
        contact: introduction(contact)?,
    };
    send(connection, device.id, inviting)
}

pub fn join_device(
    connection: &Connection,
    sender: &Contact,
    device: &Introduction,
) -> Result<()> {
    let conversation = sender.conversation;
    if has_device(connection, conversation, &device.identity)? {
        return Ok(());
    }
    if devices(connection, conversation)?.len() >= MAX_DEVICES {
        return Err(Error::TooLarge);
    }
    create_contact(
        connection,
        &NewContact {
            conversation,
            name: &device.name,
            side: Side::Joiner,
            secret: Secret(device.secret),
            server: &device.server,
            identity: Some(&device.identity),
            is_synced: sender.is_own_device(),
        },
    )?;
    announce_change(connection, conversation, &Notice::DeviceAdded)
}

pub fn invite_contact(
    connection: &Connection,
    sender: &Contact,
    conversation: Option<&SharedConversation>,
    introduced: &Introduction,
) -> Result<()> {
    if !sender.is_own_device() {
        return Err(Error::InvalidMessage);
    }
    let conversation = conversation
        .map(|shared| find_or_create(connection, shared))
        .transpose()?;
    if has_device(connection, conversation, &introduced.identity)? {
        return Ok(());
    }
    groups::invite(
        connection,
        &NewContact {
            conversation,
            name: &introduced.name,
            side: Side::Inviter,
            secret: Secret(introduced.secret),
            server: &introduced.server,
            identity: Some(&introduced.identity),
            is_synced: true,
        },
    )?;
    Ok(())
}

fn find_or_create(connection: &Connection, shared: &SharedConversation) -> Result<i64> {
    match conversation_by_identifier(connection, &shared.identifier)? {
        Some(known) => Ok(known),
        None => create_conversation(connection, shared),
    }
}

pub fn remove(connection: &Connection, id: i64) -> Result<()> {
    let device = contact(connection, id)?;
    if !device.is_own_device() {
        return Err(Error::UnknownConversation);
    }
    if device.state != ContactState::Connected {
        connection.execute("DELETE FROM contacts WHERE id = ?", [id])?;
        return Ok(());
    }

    let identity = device.identity.ok_or(Error::NotConnected)?;
    let content = Content::RemoveDevice {
        identity: identity.clone(),
    };
    send_to_devices(connection, None, rand::random(), &content)?;
    let mut statement = connection.prepare_cached(
        "SELECT min(id) FROM contacts
         WHERE state = 'connected' AND conversation IS NOT NULL GROUP BY identity",
    )?;
    let others: Vec<i64> = statement
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for contact in others {
        send(connection, contact, content.clone())?;
    }

    connection.execute(
        "UPDATE contacts SET state = 'leaving'
         WHERE conversation IS NULL AND identity = ?",
        [&identity],
    )?;
    groups::remove_identity(connection, &identity)
}

pub fn receive_removal(
    connection: &Connection,
    sender: &Contact,
    identity: &[u8],
) -> Result<bool> {
    let own = own_identity(connection)?.identity_key().serialize();
    if sender.is_own_device() && *identity == *own {
        return Ok(true);
    }
    let removed = connection.execute(
        "DELETE FROM contacts WHERE conversation IS ? AND identity = ? AND id != ?",
        params![sender.conversation, identity, sender.id],
    )?;
    if removed > 0 {
        groups::remove_identity(connection, identity)?;
        announce_change(connection, sender.conversation, &Notice::DeviceRemoved)?;
    }
    Ok(false)
}

fn announce_change(
    connection: &Connection,
    conversation: Option<i64>,
    notice: &Notice,
) -> Result<()> {
    let Some(conversation) = conversation else {
        return Ok(());
    };
    set_verified(connection, conversation, false)?;
    store_notice(connection, conversation, notice)
}

pub fn adopt_account(
    connection: &Connection,
    sender: &Contact,
    name: &str,
) -> Result<()> {
    if !sender.is_own_device() {
        return Err(Error::InvalidMessage);
    }
    store_setting(connection, "name", name.as_bytes())
}
