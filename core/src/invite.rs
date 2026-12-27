// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::database::{self, ContactState, NewContact};
use crate::secret::{Secret, Side};
use crate::{Error, Result, groups, signal, tor};

#[derive(Deserialize, Serialize)]
pub struct Invite {
    secret: [u8; 32],
    pub identity: Vec<u8>,
    server: Option<String>,
    pub is_device: bool,
}

impl Invite {
    pub fn encode(&self) -> Result<String> {
        // Without a scheme, because other apps could register for it and catch invites.
        Ok(BASE64_URL_SAFE_NO_PAD.encode(postcard::to_stdvec(self)?))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let bytes = BASE64_URL_SAFE_NO_PAD
            .decode(text.trim())
            .map_err(|_| Error::InvalidInvite)?;
        let mut invite: Self =
            postcard::from_bytes(&bytes).map_err(|_| Error::InvalidInvite)?;
        if let Some(server) = &invite.server {
            invite.server = Some(tor::parse_address(server)?);
        }
        Ok(invite)
    }
}

pub fn create(connection: &Connection, conversation: Option<i64>) -> Result<String> {
    let secret = Secret::random();
    let server = database::pick_mailbox(connection)?;
    groups::invite(
        connection,
        &NewContact {
            conversation,
            name: "",
            side: Side::Inviter,
            secret,
            server: &server,
            identity: None,
            is_synced: false,
            is_primary: false,
        },
    )?;
    encode_own(connection, secret, server, conversation.is_none())
}

pub fn unopened(connection: &Connection, conversation: i64) -> Result<Option<String>> {
    let contacts = database::all_devices(connection, Some(conversation))?;
    let invited = contacts.into_iter().find(|contact| {
        contact.state == ContactState::Invited && contact.identity.is_none()
    });
    invited
        .map(|contact| encode_own(connection, contact.secret, contact.reads_at, false))
        .transpose()
}

fn encode_own(
    connection: &Connection,
    secret: Secret,
    server: String,
    is_device: bool,
) -> Result<String> {
    let invite = Invite {
        secret: secret.0,
        identity: signal::own_identity(connection)?,
        server: Some(server).filter(|server| server != tor::DEFAULT_SERVER),
        is_device,
    };
    invite.encode()
}

pub fn join(
    connection: &Connection,
    conversation: Option<i64>,
    invite: &Invite,
) -> Result<()> {
    let contacts = database::contacts(connection)?;
    if contacts.iter().any(|known| known.secret.0 == invite.secret) {
        return Err(Error::InvalidInvite);
    }
    let contact = NewContact {
        conversation,
        name: "",
        side: Side::Joiner,
        secret: Secret(invite.secret),
        server: invite.server.as_deref().unwrap_or(tor::DEFAULT_SERVER),
        identity: Some(&invite.identity),
        is_synced: false,
        is_primary: false,
    };
    database::create_contact(connection, &contact)?;
    Ok(())
}
