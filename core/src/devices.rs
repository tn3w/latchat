// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use rusqlite::{Connection, params};

use crate::content::{Content, Introduction, SharedConversation, Standing};
use crate::database::{
    Contact, ContactState, NewContact, all_devices, clean_name, contact,
    conversation_by_identifier, create_contact, create_conversation, devices, own_name,
    query_all, set_verified, setting, settings, shared_conversation, store_notice,
    store_setting,
};
use crate::outbox::{send, send_to_devices};
use crate::secret::{Secret, Side};
use crate::signal::{endorse, is_endorsed, own_identity};
use crate::{Error, Notice, Result, change_timer, groups, now};

const MAX_DEVICES: usize = 10;
const PRIMARY: &str = "primary";

pub fn is_primary(connection: &Connection) -> Result<bool> {
    Ok(setting(connection, PRIMARY)?.is_none())
}

pub fn follow_primary(connection: &Connection, identity: &[u8]) -> Result<()> {
    store_setting(connection, PRIMARY, identity)
}

fn find_primary(
    connection: &Connection,
    conversation: Option<i64>,
) -> Result<Option<Vec<u8>>> {
    if conversation.is_none() && is_primary(connection)? {
        return Ok(Some(own_identity(connection)?));
    }
    let devices = all_devices(connection, conversation)?;
    let primary = devices.into_iter().find(|device| device.is_primary);
    Ok(primary.and_then(|device| device.identity))
}

pub fn own_standing(connection: &Connection, contact: &Contact) -> Result<Standing> {
    let endorsement = match &contact.identity {
        Some(identity) if contact.is_own_device() => Some(endorse(connection, identity)?),
        _ => None,
    };
    Ok(Standing {
        is_primary: is_primary(connection)?,
        endorsement,
    })
}

pub fn accept_standing(
    connection: &Connection,
    contact: &mut Contact,
    standing: Standing,
) -> Result<()> {
    let primary = find_primary(connection, contact.conversation)?;
    // Two devices can have several channels. If only one that never connects counted, the
    // first device could not remove a stolen one.
    if standing.is_primary && (primary.is_none() || primary == contact.identity) {
        contact.is_primary = true;
    }
    let Some(endorsement) = standing.endorsement.filter(|_| contact.is_own_device())
    else {
        return Ok(());
    };
    let own = own_identity(connection)?;
    let identity = contact.identity.as_ref().ok_or(Error::NotConnected)?;
    if !is_endorsed(&own, identity, &endorsement)? {
        return Err(Error::InvalidMessage);
    }
    contact.endorsement = Some(endorsement);
    Ok(())
}

pub fn connected(connection: &Connection, id: i64) -> Result<()> {
    let contact = contact(connection, id)?;
    if contact.is_own_device() && contact.side == Side::Inviter && !contact.is_synced {
        // Whoever intercepts the code could join, so the user compares the number first.
        return set_state(connection, id, "waiting");
    }
    groups::add_device(connection, &contact)?;
    let Some(conversation) = contact.conversation else {
        return Ok(());
    };
    tell_earlier_removals(connection, id)?;

    if devices(connection, Some(conversation))?.len() > 1 {
        announce_change(connection, conversation, &Notice::DeviceAdded)?;
    }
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

fn tell_earlier_removals(connection: &Connection, contact: i64) -> Result<()> {
    let statement = "SELECT removed_devices.identity FROM removed_devices, contacts
         WHERE contacts.id = ? AND created_at <= removed_at";
    let removed = query_all(connection, statement, [contact], |row| row.get(0))?;
    for identity in removed {
        send(connection, contact, Content::RemoveDevice { identity })?;
    }
    Ok(())
}

fn set_state(connection: &Connection, id: i64, state: &str) -> Result<()> {
    connection.execute(
        "UPDATE contacts SET state = ? WHERE id = ?",
        params![state, id],
    )?;
    Ok(())
}

pub fn confirm(connection: &Connection, id: i64) -> Result<()> {
    let device = contact(connection, id)?;
    if device.state != ContactState::Waiting {
        return Err(Error::NotConnected);
    }
    set_state(connection, id, "connected")?;
    groups::add_device(connection, &device)?;

    let account = Content::Account {
        name: own_name(connection)?,
        standing: own_standing(connection, &device)?,
    };
    send(connection, id, account)?;

    let statement = "SELECT min(contacts.id) FROM contacts
         LEFT JOIN conversations ON conversations.id = conversation
         WHERE state = 'connected' AND contacts.id != ?
         AND NOT coalesce(is_hidden, 0)
         GROUP BY identity";
    let known: Vec<i64> = query_all(connection, statement, [id], |row| row.get(0))?;
    for id in known {
        introduce(connection, &device, &contact(connection, id)?)?;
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
            standing: Standing {
                is_primary: of.is_primary,
                endorsement: of.endorsement.clone(),
            },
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
    // The answer of the new connection would show strangers that the phone is online.
    if let Some(id) = conversation
        && shared_conversation(connection, id)?.is_hidden
    {
        return Err(Error::InvalidMessage);
    }
    let introducer = sender.identity.as_ref().ok_or(Error::NotConnected)?;
    let endorsement = device.standing.endorsement.as_ref();
    let endorsement = endorsement.ok_or(Error::InvalidMessage)?;
    // The device itself signed this, so nobody can claim the device of a stranger.
    let is_agreed = is_endorsed(introducer, &device.identity, endorsement)?;
    let has_primary = find_primary(connection, conversation)?.is_some();
    let known = all_devices(connection, conversation)?;
    let states = states_of(&known, &device.identity);
    // Whoever is known already was introduced by somebody who may do that.
    let is_allowed = !has_primary || sender.is_primary || !states.is_empty();
    if !is_agreed || !is_allowed {
        return Err(Error::InvalidMessage);
    }

    // Introduced from both sides, two devices can invite each other or wait for each
    // other. The one with the smaller key joins then, the other one invites.
    let joins = own_identity(connection)? < device.identity;
    if !can_add(&states, ContactState::Invited, joins) {
        return Ok(());
    }
    if known.len() >= MAX_DEVICES {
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
            is_primary: device.standing.is_primary && !has_primary,
        },
    )?;
    Ok(())
}

fn states_of(devices: &[Contact], identity: &[u8]) -> Vec<ContactState> {
    devices
        .iter()
        .filter(|device| device.identity.as_deref() == Some(identity))
        .map(|device| device.state)
        .collect()
}

fn can_add(states: &[ContactState], stuck: ContactState, is_chosen: bool) -> bool {
    states.is_empty() || is_chosen && states.iter().all(|state| *state == stuck)
}

pub fn invite_contact(
    connection: &Connection,
    sender: &Contact,
    conversation: Option<&SharedConversation>,
    introduced: &Introduction,
) -> Result<()> {
    // A stolen second device must not be able to add devices to the account.
    let is_allowed = conversation.is_some() || sender.is_primary;
    if !sender.is_own_device() || !is_allowed {
        return Err(Error::InvalidMessage);
    }
    let conversation = conversation
        .map(|shared| find_or_create(connection, shared))
        .transpose()?;
    // Its device would write there without being listed as a member.
    if let Some(id) = conversation
        && groups::get(connection, id)?.is_some()
    {
        return Err(Error::InvalidMessage);
    }
    let known = all_devices(connection, conversation)?;
    let states = states_of(&known, &introduced.identity);
    let invites = own_identity(connection)? > introduced.identity;
    if !can_add(&states, ContactState::Joining, invites) {
        return Ok(());
    }
    if known.len() >= MAX_DEVICES {
        return Err(Error::TooLarge);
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
            is_primary: introduced.standing.is_primary
                && find_primary(connection, conversation)?.is_none(),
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
    if !is_primary(connection)? {
        // A stolen second device must not be able to remove the others.
        return Err(Error::NotPrimary);
    }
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
    // A contact removes the device only from the chat in which the message arrives.
    let statement = "SELECT id FROM contacts
         WHERE state = 'connected' AND conversation IS NOT NULL";
    let others: Vec<i64> = query_all(connection, statement, [], |row| row.get(0))?;
    for contact in others {
        send(connection, contact, content.clone())?;
    }

    connection.execute(
        "INSERT OR REPLACE INTO removed_devices (identity, removed_at) VALUES (?, ?)",
        params![identity, now()],
    )?;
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
    if !sender.is_primary {
        return Err(Error::InvalidMessage);
    }
    let own = own_identity(connection)?;
    if sender.is_own_device() && identity == own {
        return Ok(true);
    }
    let statement = "DELETE FROM members WHERE identity = ?1 AND EXISTS
         (SELECT 1 FROM members AS other WHERE other.group_id = members.group_id
          AND other.person = members.person AND other.identity = ?2)
         RETURNING group_id";
    let values = params![identity, sender.identity];
    let left: Vec<i64> = query_all(connection, statement, values, |row| row.get(0))?;
    for group in left {
        groups::announce_if_led(connection, group)?;
    }
    let removed = connection.execute(
        "DELETE FROM contacts WHERE conversation IS ? AND identity = ? AND id != ?",
        params![sender.conversation, identity, sender.id],
    )?;
    if removed > 0 {
        groups::remove_identity(connection, identity)?;
        if let Some(conversation) = sender.conversation {
            announce_change(connection, conversation, &Notice::DeviceRemoved)?;
        }
    }
    Ok(false)
}

fn announce_change(
    connection: &Connection,
    conversation: i64,
    notice: &Notice,
) -> Result<()> {
    set_verified(connection, conversation, false)?;
    store_notice(connection, conversation, notice)
}

pub fn adopt_account(
    connection: &Connection,
    sender: &mut Contact,
    name: &str,
    standing: Standing,
) -> Result<()> {
    if !sender.is_own_device() || !sender.is_primary {
        return Err(Error::InvalidMessage);
    }
    accept_standing(connection, sender, standing)?;
    connection.execute(
        "UPDATE contacts SET endorsement = ? WHERE id = ?",
        params![sender.endorsement, sender.id],
    )?;
    store_setting(connection, "name", clean_name(name).as_bytes())
}
