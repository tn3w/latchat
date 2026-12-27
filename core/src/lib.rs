// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

mod call;
mod content;
mod database;
mod deletions;
mod devices;
mod error;
mod groups;
mod inbox;
mod invite;
mod moat;
mod outbox;
mod relay;
mod responses;
mod secret;
mod signal;
#[cfg(test)]
mod tests;
mod tor;

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use argon2::{Algorithm, Argon2, Params, Version};
use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine};
use futures::FutureExt;
use latchat_server::Mailboxes;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::AbortHandle;
use tokio::time::sleep;
use tracing::debug;
use zeroize::Zeroizing;
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use LatchatError as Error;
use call::{ActiveCall, Host};
use content::{
    Answer, Content, File, Identifier, MAX_ENTRIES, MAX_FILE_SIZE, MAX_POLL_OPTIONS,
    MAX_TEXT_SIZE, MIN_POLL_OPTIONS, Poll, SharedConversation, Target,
};
use database::{
    ContactState, Database, NewMessage, own_name, shared_conversation, store_message,
    store_setting, text_setting,
};
pub use error::{LatchatError, Result};
use inbox::Event;
use invite::Invite;
use moat::{Bridges, Captcha, Moat};
use relay::Pace;
use tor::{Dialer, Tor};

uniffi::setup_scaffolding!();

const MAX_BRIDGES: usize = 6;
const MAX_HOSTED_BLOBS: usize = 8_000;
const RECONNECT_DELAY: Duration = Duration::from_secs(5);
const CLEANING_INTERVAL: Duration = Duration::from_secs(5);
const THOROUGH_CLEANINGS: usize = 12;
const PASSWORD_MEMORY_KIBIBYTES: u32 = 64 * 1024;
const PASSWORD_PASSES: u32 = 3;
const PASSWORD_LANES: u32 = 4;
const MAX_PICTURE_SIDE: usize = 2048;

#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum ConnectionStatus {
    Offline,
    Connecting { percent: u32 },
    Online,
}

#[derive(Clone, Copy, Debug, PartialEq, uniffi::Enum)]
pub enum ConversationState {
    Invited,
    Joining,
    Connected,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct Conversation {
    pub id: i64,
    pub name: String,
    pub is_group: bool,
    pub state: ConversationState,
    pub is_verified: bool,
    pub timer: u32,
    pub last_text: Option<String>,
    pub last_at: i64,
    pub unread: u32,
    pub is_muted: bool,
    pub is_pinned: bool,
    pub draft: String,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct GroupMember {
    pub name: String,
    pub contact: Option<i64>,
    pub conversation: Option<i64>,
    pub is_connected: bool,
    pub is_verified: bool,
    pub devices: u32,
    pub warning: Option<MemberWarning>,
}

#[derive(Clone, Copy, Debug, PartialEq, uniffi::Enum)]
pub enum MemberWarning {
    NameOfContact,
    OtherMembers,
}

#[derive(Clone, Copy, Debug, PartialEq, uniffi::Enum)]
pub enum MessageState {
    Sending,
    Sent,
    Delivered,
    Read,
    Received,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize, uniffi::Enum)]
pub enum Notice {
    DeviceAdded,
    DeviceRemoved,
    MemberAdded { name: String },
    TimerChanged { seconds: u32 },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize, uniffi::Enum)]
pub enum NotificationDetail {
    NameAndText,
    Name,
    Nothing,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize, uniffi::Record)]
#[serde(default)]
pub struct Settings {
    pub sends_read_receipts: bool,
    pub confirms_delivery: bool,
    pub default_timer: u32,
    pub lockdown: bool,
    pub notifications: NotificationDetail,
    pub allows_screenshots: bool,
    pub allows_keyboard_learning: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            sends_read_receipts: true,
            confirms_delivery: true,
            default_timer: 0,
            lockdown: false,
            notifications: NotificationDetail::Name,
            allows_screenshots: false,
            allows_keyboard_learning: false,
        }
    }
}

impl Settings {
    fn in_effect(self) -> Self {
        if !self.lockdown {
            return self;
        }
        Self {
            sends_read_receipts: false,
            confirms_delivery: false,
            notifications: NotificationDetail::Nothing,
            allows_screenshots: false,
            allows_keyboard_learning: false,
            ..self
        }
    }
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct Mailbox {
    pub address: String,
    pub is_own: bool,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct Device {
    pub id: i64,
    pub name: String,
    pub safety_number: String,
    pub is_confirmed: bool,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct StoredMessage {
    pub id: i64,
    pub sender: Option<String>,
    pub author: String,
    pub text: String,
    pub mime: Option<String>,
    pub notice: Option<Notice>,
    pub sent_at: i64,
    pub expires_at: Option<i64>,
    pub state: MessageState,
    pub reactions: Vec<Reaction>,
    pub poll: Option<PollResult>,
    pub quote: Option<Quote>,
    // The device that wrote a message has to be linked to delete it for the others.
    pub is_deletable_for_all: bool,
    pub is_from_this_device: bool,
    pub is_edited: bool,
    pub is_forwarded: bool,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct FoundMessage {
    pub id: i64,
    pub conversation: i64,
    pub name: String,
    pub sender: Option<String>,
    pub text: String,
    pub sent_at: i64,
    pub newer_messages: u32,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct Quote {
    pub sender: Option<String>,
    // Missing if the message was never received or has disappeared.
    pub text: Option<String>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct Reaction {
    pub emoji: String,
    pub names: Vec<String>,
    pub is_own: bool,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PollResult {
    pub allows_several: bool,
    pub options: Vec<PollOption>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PollOption {
    pub text: String,
    pub voters: Vec<String>,
    pub is_chosen: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, uniffi::Enum)]
pub enum CallState {
    Preparing,
    Ringing,
    Incoming,
    Connecting,
    Connected,
    Ended,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct CallStatus {
    pub conversation: i64,
    pub name: String,
    pub video: bool,
    pub state: CallState,
}

#[derive(Clone, Copy, Debug, PartialEq, uniffi::Enum)]
pub enum MediaKind {
    Audio,
    Video,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct Media {
    pub kind: MediaKind,
    pub bytes: Vec<u8>,
}

#[uniffi::export(with_foreign)]
pub trait Listener: Send + Sync {
    fn connection_changed(&self, status: ConnectionStatus);
    fn data_changed(&self);
    fn message_received(&self, conversation: i64, sender: String, text: String);
    fn message_deleted(&self, conversation: i64);
    fn call_changed(&self, status: CallStatus);
    fn media_received(&self, media: Media);
}

struct Core {
    database: Database,
    listener: Arc<dyn Listener>,
    mailboxes: Mutex<HashMap<String, Arc<Mailboxes>>>,
    call: Mutex<Option<ActiveCall>>,
    call_host: Mutex<Option<Host>>,
    call_pauses: Mutex<HashMap<i64, Instant>>,
}

struct Network {
    tor: Arc<dyn Dialer>,
    relay: AbortHandle,
}

#[derive(uniffi::Object)]
pub struct Latchat {
    core: Arc<Core>,
    directory: PathBuf,
    lyrebird: String,
    is_foreground: watch::Sender<bool>,
    network: tokio::sync::Mutex<Option<Network>>,
    moat: tokio::sync::Mutex<Option<Moat>>,
}

#[uniffi::export(async_runtime = "tokio")]
impl Latchat {
    #[uniffi::constructor]
    pub fn open(
        directory: String,
        lyrebird: String,
        key: Vec<u8>,
        listener: Arc<dyn Listener>,
    ) -> Result<Arc<Self>> {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let directory = PathBuf::from(directory);
        std::fs::create_dir_all(&directory)?;
        let database =
            Database::open(&directory.join("latchat.db"), &Zeroizing::new(key))?;
        let core = Arc::new(Core {
            database,
            listener,
            mailboxes: Mutex::default(),
            call: Mutex::default(),
            call_host: Mutex::default(),
            call_pauses: Mutex::default(),
        });
        let cleaned = Arc::downgrade(&core);
        thread::spawn(move || clean_regularly(&cleaned));
        Ok(Arc::new(Self {
            core,
            directory,
            lyrebird,
            is_foreground: watch::Sender::new(true),
            network: Default::default(),
            moat: Default::default(),
        }))
    }

    pub fn name(&self) -> Result<String> {
        self.read(own_name)
    }

    pub fn set_name(&self, name: String) -> Result<()> {
        self.core.database.transact(|connection| {
            store_setting(connection, "name", database::clean_name(&name).as_bytes())
        })
    }

    pub fn has_bridges(&self) -> Result<bool> {
        Ok(!self.core.bridges()?.is_empty())
    }

    pub async fn request_bridges(&self) -> Result<Option<Captcha>> {
        let moat = Moat::open(&self.directory, &self.lyrebird).await?;
        match moat.request_bridges().await? {
            Bridges::Received(bridges) => {
                self.add_bridges(bridges).await?;
                Ok(None)
            }
            Bridges::NeedsCaptcha(captcha) => {
                *self.moat.lock().await = Some(moat);
                Ok(Some(captcha))
            }
        }
    }

    pub async fn use_bridges(&self, lines: String) -> Result<()> {
        let bridges: Vec<String> = lines
            .lines()
            .map(|line| line.trim().trim_start_matches("Bridge ").to_owned())
            .filter(|line| line.starts_with("webtunnel "))
            .collect();
        self.change_bridges(&bridges).await
    }

    pub async fn solve_captcha(&self, challenge: String, solution: String) -> Result<()> {
        let mut moat = self.moat.lock().await;
        let open = moat.as_ref().ok_or(Error::Moat)?;
        let bridges = open.solve(&challenge, &solution).await?;
        self.add_bridges(bridges).await?;
        *moat = None;
        Ok(())
    }

    pub async fn connect(&self) -> Result<()> {
        let mut network = self.network.lock().await;
        if network.is_some() {
            return Ok(());
        }
        let bridges = self.core.bridges()?;
        let tor = Tor::open(&self.directory, &self.lyrebird, &bridges)?;
        let tor: Arc<dyn Dialer> = Arc::new(tor);
        let relay = self.start_relay(tor.clone(), Pace::default());
        *network = Some(Network { tor, relay });
        Ok(())
    }

    pub fn set_foreground(&self, is_foreground: bool) {
        self.is_foreground.send_replace(is_foreground);
    }

    pub fn settings(&self) -> Result<Settings> {
        self.read(|connection| Ok(database::settings(connection)?.in_effect()))
    }

    pub fn stored_settings(&self) -> Result<Settings> {
        self.read(database::settings)
    }

    pub fn change_settings(&self, settings: Settings) -> Result<()> {
        self.change(|connection| database::store_settings(connection, &settings))
    }

    pub fn mailboxes(&self) -> Result<Vec<Mailbox>> {
        self.read(database::mailboxes)
    }

    pub fn add_server(&self, address: String) -> Result<()> {
        let address = tor::parse_address(&address)?;
        self.change(|connection| database::add_mailbox(connection, &address, None))
    }

    pub fn add_hidden_service(&self) -> Result<String> {
        let seed = rand::random();
        let address = tor::address_of(&seed);
        self.change(|connection| {
            database::add_mailbox(connection, &address, Some(seed))?;
            Ok(address.clone())
        })
    }

    pub fn remove_mailbox(&self, address: String) -> Result<()> {
        self.change(|connection| {
            database::retire_mailbox(connection, &address)?;
            for contact in database::contacts(connection)? {
                if contact.reads_at != address || contact.state != ContactState::Connected
                {
                    continue;
                }
                let server = database::pick_mailbox(connection)?;
                database::read_at(connection, contact.id, &server)?;
                outbox::send(connection, contact.id, Content::Moved { server })?;
            }
            Ok(())
        })
    }

    pub fn create_invite(&self) -> Result<String> {
        self.change(|connection| {
            let conversation = SharedConversation::new("");
            let id = database::create_conversation(connection, &conversation)?;
            invite::create(connection, Some(id))
        })
    }

    pub fn unopened_invite(&self, conversation: i64) -> Result<Option<String>> {
        self.read(|connection| invite::unopened(connection, conversation))
    }

    pub fn accept_invite(&self, invite: String) -> Result<i64> {
        let invite = Invite::parse(&invite)?;
        if invite.is_device {
            return Err(Error::InvalidInvite);
        }
        self.change(|connection| {
            let conversation = SharedConversation::new("");
            let id = database::create_conversation(connection, &conversation)?;
            invite::join(connection, Some(id), &invite)?;
            Ok(id)
        })
    }

    pub fn create_device_invite(&self) -> Result<String> {
        self.change(|connection| {
            if !devices::is_primary(connection)? {
                return Err(Error::NotPrimary);
            }
            for unused in database::invited_devices(connection)? {
                devices::remove(connection, unused.id)?;
            }
            invite::create(connection, None)
        })
    }

    pub fn link_to(&self, invite: String, device: String) -> Result<()> {
        let invite = Invite::parse(&invite)?;
        if !invite.is_device {
            return Err(Error::InvalidInvite);
        }
        self.change(|connection| {
            if !database::contacts(connection)?.is_empty() {
                return Err(Error::NotEmpty);
            }
            let name = database::clean_name(&device);
            store_setting(connection, "device", name.as_bytes())?;
            devices::follow_primary(connection, &invite.identity)?;
            invite::join(connection, None, &invite)
        })
    }

    pub fn set_device_name(&self, name: String) -> Result<()> {
        self.change(|connection| {
            store_setting(connection, "device", database::clean_name(&name).as_bytes())
        })
    }

    pub fn devices(&self) -> Result<Vec<Device>> {
        self.read(|connection| {
            let own = [signal::own_identity(connection)?];
            let mut devices = Vec::new();
            for device in database::all_devices(connection, None)? {
                let is_confirmed = device.state == ContactState::Connected;
                let Some(identity) = device.identity else {
                    continue;
                };
                if !is_confirmed && device.state != ContactState::Waiting {
                    continue;
                }
                devices.push(Device {
                    id: device.id,
                    name: device.name,
                    safety_number: signal::safety_number(&own, &[identity])?,
                    is_confirmed,
                });
            }
            Ok(devices)
        })
    }

    pub fn is_primary_device(&self) -> Result<bool> {
        self.read(devices::is_primary)
    }

    pub fn confirm_device(&self, id: i64) -> Result<()> {
        self.change(|connection| devices::confirm(connection, id))
    }

    pub fn remove_device(&self, id: i64) -> Result<()> {
        self.change(|connection| devices::remove(connection, id))
    }

    pub fn conversations(&self) -> Result<Vec<Conversation>> {
        self.read(|connection| {
            database::forget_messages(connection)?;
            database::conversations(connection)
        })
    }

    pub fn messages(&self, conversation: i64, count: u32) -> Result<Vec<StoredMessage>> {
        self.read(|connection| database::messages(connection, conversation, count))
    }

    pub fn search(&self, text: String) -> Result<Vec<FoundMessage>> {
        self.read(|connection| database::search(connection, &text))
    }

    pub fn mark_read(&self, conversation: i64) -> Result<()> {
        let has_changed = self.read(|connection| {
            let messages = database::mark_read(connection, conversation)?;
            if messages.is_empty() {
                return Ok(false);
            }
            let shared = shared_conversation(connection, conversation)?;
            let is_group = groups::get(connection, conversation)?.is_some();
            let settings = database::settings(connection)?.in_effect();
            let tell = |devices, conversation| {
                messages.chunks(MAX_ENTRIES).try_for_each(|messages| {
                    let content = Content::Read {
                        conversation,
                        messages: messages.to_vec(),
                    };
                    outbox::send_to_devices(connection, devices, rand::random(), &content)
                })
            };
            tell(None, Some(shared.identifier))?;
            if !is_group && settings.sends_read_receipts {
                tell(Some(conversation), None)?;
            }
            Ok(true)
        })?;
        if has_changed {
            self.core.listener.data_changed();
        }
        Ok(())
    }

    pub fn set_timer(&self, conversation: i64, seconds: u32) -> Result<()> {
        self.change(|connection| change_timer(connection, conversation, seconds))
    }

    pub fn set_muted(&self, conversation: i64, is_muted: bool) -> Result<()> {
        self.change(|connection| database::set_muted(connection, conversation, is_muted))
    }

    pub fn set_pinned(&self, conversation: i64, is_pinned: bool) -> Result<()> {
        self.change(|connection| {
            database::set_pinned(connection, conversation, is_pinned)
        })
    }

    pub fn set_draft(&self, conversation: i64, text: String) -> Result<()> {
        self.change(|connection| database::set_draft(connection, conversation, &text))
    }

    pub fn file(&self, message: i64) -> Result<Vec<u8>> {
        self.read(|connection| {
            let statement = "SELECT file FROM messages WHERE id = ?";
            Ok(connection.query_row(statement, [message], |row| row.get(0))?)
        })
    }

    pub fn send_text(&self, conversation: i64, text: String) -> Result<()> {
        if text.len() > MAX_TEXT_SIZE {
            return Err(Error::TooLarge);
        }
        self.send(conversation, text, None, None, None, false)
    }

    pub fn reply(&self, message: i64, text: String) -> Result<()> {
        if text.len() > MAX_TEXT_SIZE {
            return Err(Error::TooLarge);
        }
        let (conversation, target) =
            self.read(|connection| responses::target(connection, message))?;
        self.send(conversation, text, None, None, Some(target), false)
    }

    pub fn edit(&self, message: i64, text: String) -> Result<()> {
        if text.len() > MAX_TEXT_SIZE {
            return Err(Error::TooLarge);
        }
        self.change(|connection| {
            let (conversation, target) = responses::target(connection, message)?;
            // Others only believe the device that wrote the message.
            if target.author != signal::own_identity(connection)? {
                return Err(Error::InvalidMessage);
            }
            let statement = "SELECT version + 1 FROM messages WHERE id = ?";
            let version = connection.query_row(statement, [message], |row| row.get(0))?;
            let edited = database::Edited {
                conversation,
                author: &target.author,
                identifier: target.message,
                version,
                text: &text,
            };
            database::edit_message(connection, &edited)?;
            share(connection, conversation, rand::random(), |conversation| {
                Content::Edit {
                    conversation,
                    message: target.message,
                    version,
                    text: text.clone(),
                }
            })
        })
    }

    pub fn forward(&self, message: i64, conversation: i64) -> Result<()> {
        let (text, mime, bytes): (_, Option<String>, _) = self.read(|connection| {
            let statement = "SELECT text, mime, file FROM messages WHERE id = ?
                 AND notice IS NULL AND poll IS NULL
                 AND (expires_at IS NULL OR expires_at > ?)";
            let found = connection.query_row(statement, (message, now()), |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            });
            found.optional()?.ok_or(Error::InvalidMessage)
        })?;
        let file = mime.zip(bytes).map(|(mime, bytes)| File { mime, bytes });
        self.send(conversation, text, file, None, None, true)
    }

    pub fn send_poll(
        &self,
        group: i64,
        question: String,
        options: Vec<String>,
        allows_several: bool,
    ) -> Result<()> {
        let options: Vec<String> = options
            .iter()
            .map(|option| database::clean_name(option))
            .filter(|option| !option.is_empty())
            .collect();
        let is_valid = (MIN_POLL_OPTIONS..=MAX_POLL_OPTIONS).contains(&options.len())
            && question.len() <= MAX_TEXT_SIZE
            && self
                .read(|connection| groups::get(connection, group))?
                .is_some();
        if !is_valid {
            return Err(Error::InvalidMessage);
        }
        let poll = Poll {
            options,
            allows_several,
        };
        self.send(group, question, None, Some(poll), None, false)
    }

    pub fn react(&self, message: i64, emoji: Option<String>) -> Result<()> {
        self.respond(message, &Answer::Reaction(emoji))
    }

    pub fn vote(&self, message: i64, options: Vec<u32>) -> Result<()> {
        self.respond(message, &Answer::Votes(options))
    }

    pub fn send_file(
        &self,
        conversation: i64,
        name: String,
        mime: String,
        bytes: Vec<u8>,
    ) -> Result<()> {
        if bytes.len() > MAX_FILE_SIZE {
            return Err(Error::TooLarge);
        }
        // Receivers clean the name too, and both need the same fingerprint.
        let name = database::clean_name(&name);
        self.send(
            conversation,
            name,
            Some(File { mime, bytes }),
            None,
            None,
            false,
        )
    }

    pub fn delete_message(&self, message: i64) -> Result<()> {
        self.change(|connection| deletions::delete(connection, message))
    }

    pub fn delete_conversation(&self, conversation: i64) -> Result<()> {
        self.change(|connection| {
            if groups::get(connection, conversation)?.is_some() {
                return groups::leave(connection, conversation);
            }
            database::delete_conversation(connection, conversation)
        })
    }

    pub fn create_group(&self, name: String, contacts: Vec<i64>) -> Result<i64> {
        self.change(|connection| groups::create(connection, name.trim(), &contacts))
    }

    pub fn add_to_group(&self, group: i64, contacts: Vec<i64>) -> Result<()> {
        self.change(|connection| groups::add(connection, group, &contacts))
    }

    pub fn remove_from_group(&self, group: i64, contact: i64) -> Result<()> {
        self.change(|connection| groups::remove(connection, group, contact))
    }

    pub fn group_members(&self, group: i64) -> Result<Vec<GroupMember>> {
        self.read(|connection| database::group_members(connection, group))
    }

    pub fn safety_number(&self, conversation: i64) -> Result<String> {
        self.read(|connection| safety_number(connection, conversation))
    }

    pub fn verify_number(&self, conversation: i64, number: String) -> Result<bool> {
        self.verify_if(conversation, |connection| {
            Ok(safety_number(connection, conversation)? == number)
        })
    }

    pub fn remove_verification(&self, conversation: i64) -> Result<()> {
        self.change(|connection| database::set_verified(connection, conversation, false))
    }

    pub fn public_key(&self) -> Result<String> {
        let identities = self.read(own_identities)?;
        Ok(BASE64_URL_SAFE_NO_PAD.encode(identities.concat()))
    }

    pub fn verify_key(&self, conversation: i64, public_key: String) -> Result<bool> {
        let Ok(scanned) = BASE64_URL_SAFE_NO_PAD.decode(public_key.trim()) else {
            return Ok(false);
        };
        self.verify_if(conversation, |connection| {
            let known = identities(connection, Some(conversation))?.concat();
            Ok(!known.is_empty() && known == scanned)
        })
    }

    pub async fn start_call(&self, conversation: i64, video: bool) -> Result<()> {
        let tor = self.tor().await?;
        self.core.start_call(tor, conversation, video)
    }

    pub async fn accept_call(&self) -> Result<()> {
        let tor = self.tor().await?;
        self.core.accept_call(&tor)
    }

    pub fn end_call(&self) {
        self.core.end_call();
    }

    pub fn send_media(&self, media: Media) -> bool {
        self.core.send_media(media)
    }
}

impl Latchat {
    fn start_relay(&self, dialer: Arc<dyn Dialer>, pace: Pace) -> AbortHandle {
        let core = self.core.clone();
        let is_foreground = self.is_foreground.subscribe();
        let relay = tokio::spawn(async move {
            loop {
                let connected = dialer.bootstrap(&core.listener).await;
                let ended = match connected {
                    Ok(()) => {
                        let is_foreground = is_foreground.clone();
                        let relay =
                            relay::run(core.clone(), dialer.clone(), pace, is_foreground);
                        // After a panic the app would otherwise stay offline.
                        let finished = AssertUnwindSafe(relay).catch_unwind().await;
                        finished.unwrap_or(Err(Error::Offline))
                    }
                    Err(error) => Err(error),
                };
                debug!("relay ended: {ended:?}");
                core.listener.connection_changed(ConnectionStatus::Offline);
                let _ = core.use_next_bridge(&*dialer);
                sleep(RECONNECT_DELAY).await;
            }
        });
        relay.abort_handle()
    }

    async fn tor(&self) -> Result<Arc<dyn Dialer>> {
        let network = self.network.lock().await;
        network
            .as_ref()
            .map(|network| network.tor.clone())
            .ok_or(Error::Offline)
    }

    async fn add_bridges(&self, mut bridges: Vec<String>) -> Result<()> {
        if bridges.is_empty() {
            return Err(Error::NoBridges);
        }
        let mut known = self.core.bridges()?;
        known.retain(|bridge| !bridges.contains(bridge));
        bridges.extend(known);
        bridges.truncate(MAX_BRIDGES);
        self.change_bridges(&bridges).await
    }

    async fn change_bridges(&self, bridges: &[String]) -> Result<()> {
        if bridges.is_empty() {
            return Err(Error::NoBridges);
        }
        tor::check_bridges(bridges)?;
        self.core.store_bridges(bridges)?;
        if let Some(network) = self.network.lock().await.as_mut() {
            network.tor.use_bridges(bridges)?;
            network.relay.abort();
            network.relay = self.start_relay(network.tor.clone(), Pace::default());
        }
        Ok(())
    }

    fn change<T>(&self, work: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let result = self.core.database.transact(work)?;
        self.core.listener.data_changed();
        Ok(result)
    }

    fn read<T>(&self, work: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.core.database.transact(work)
    }

    fn verify_if(
        &self,
        conversation: i64,
        is_right: impl FnOnce(&Connection) -> Result<bool>,
    ) -> Result<bool> {
        self.change(|connection| {
            let is_right = is_right(connection)?;
            if is_right {
                database::set_verified(connection, conversation, true)?;
            }
            Ok(is_right)
        })
    }

    fn respond(&self, message: i64, answer: &Answer) -> Result<()> {
        if !responses::is_valid(answer) {
            return Err(Error::InvalidMessage);
        }
        self.change(|connection| {
            let (id, target) = responses::target(connection, message)?;
            responses::store(connection, id, &target, None, answer, now())?;
            share(connection, id, rand::random(), |conversation| {
                Content::Response {
                    conversation,
                    target: target.clone(),
                    answer: answer.clone(),
                }
            })
        })
    }

    fn send(
        &self,
        conversation: i64,
        text: String,
        file: Option<File>,
        poll: Option<Poll>,
        reply_to: Option<Target>,
        is_forwarded: bool,
    ) -> Result<()> {
        self.change(|connection| {
            let shared = shared_conversation(connection, conversation)?;
            let identifier = rand::random();
            let message = NewMessage {
                conversation,
                identifier,
                author: &signal::own_identity(connection)?,
                sender: None,
                text: &text,
                mime: file.as_ref().map(|file| file.mime.as_str()),
                file: file.as_ref().map(|file| file.bytes.as_slice()),
                poll: poll.as_ref(),
                reply_to: reply_to.as_ref(),
                is_forwarded,
                sent_at: now(),
                timer: shared.timer,
                hides_delivery: false,
            };
            store_message(connection, &message)?;

            let content = |conversation| Content::Text {
                conversation,
                text: text.clone(),
                file: file.clone(),
                poll: poll.clone(),
                reply_to: reply_to.clone(),
                is_forwarded,
                timer: shared.timer,
            };
            share(connection, conversation, identifier, content)
        })
    }
}

impl Drop for Latchat {
    fn drop(&mut self) {
        if let Some(network) = self.network.get_mut().take() {
            network.relay.abort();
        }
    }
}

// Only while Tor does not run, because it still needs some of these files.
#[uniffi::export]
pub fn forget_tor_traces(directory: String) {
    tor::forget_traces(Path::new(&directory));
}

fn clean_regularly(core: &Weak<Core>) {
    for round in 1.. {
        thread::sleep(CLEANING_INTERVAL);
        let Some(core) = core.upgrade() else {
            return;
        };
        let is_thorough = round % THOROUGH_CLEANINGS == 0;
        if let Err(error) = core.clean(is_thorough) {
            debug!("cleaning failed: {error}");
        }
    }
}

impl Core {
    fn clean(&self, is_thorough: bool) -> Result<()> {
        let has_changed = self.database.transact(|connection| {
            let mut has_changed = database::forget_messages(connection)?;
            if is_thorough {
                has_changed |= database::forget_expired(connection)?;
                outbox::renew_secret(connection)?;
            }
            Ok(has_changed)
        })?;
        if is_thorough {
            for mailboxes in self.mailboxes().values() {
                mailboxes.remove_expired();
            }
        }
        if has_changed {
            self.listener.data_changed();
        }
        if has_changed || is_thorough {
            self.database.empty_log()?;
        }
        Ok(())
    }

    fn mailboxes(&self) -> MutexGuard<'_, HashMap<String, Arc<Mailboxes>>> {
        self.mailboxes
            .lock()
            .expect("no code panics while it holds the mailboxes")
    }

    fn hosted_mailboxes(&self, address: &str) -> Result<Arc<Mailboxes>> {
        let mut hosted = self.mailboxes();
        if let Some(mailboxes) = hosted.get(address) {
            return Ok(mailboxes.clone());
        }
        // Only contacts know the address, so nobody has to solve puzzles.
        let mailboxes = Arc::new(Mailboxes::new(MAX_HOSTED_BLOBS, 0)?);
        hosted.insert(address.to_owned(), mailboxes.clone());
        Ok(mailboxes)
    }

    fn bridges(&self) -> Result<Vec<String>> {
        let lines = self
            .database
            .transact(|connection| text_setting(connection, "bridges"))?;
        Ok(lines.lines().map(str::to_owned).collect())
    }

    fn store_bridges(&self, bridges: &[String]) -> Result<()> {
        let lines = bridges.join("\n");
        self.database
            .transact(|connection| store_setting(connection, "bridges", lines.as_bytes()))
    }

    fn use_next_bridge(&self, dialer: &dyn Dialer) -> Result<()> {
        let mut bridges = self.bridges()?;
        if bridges.len() < 2 {
            return Ok(());
        }
        bridges.rotate_left(1);
        self.store_bridges(&bridges)?;
        dialer.use_bridges(&bridges)
    }

    fn receive(self: &Arc<Self>, contact: i64, blob: &[u8]) -> Result<bool> {
        let events = self
            .database
            .transact(|connection| inbox::receive(connection, contact, blob))?;
        let is_new = !events.contains(&Event::Repeated);
        for event in events {
            self.handle(event)?;
        }
        Ok(is_new)
    }

    fn handle(self: &Arc<Self>, event: Event) -> Result<()> {
        match event {
            Event::Changed => self.listener.data_changed(),
            Event::Repeated => {}
            Event::Message {
                conversation,
                sender,
                text,
            } => {
                self.listener.data_changed();
                self.listener.message_received(conversation, sender, text);
            }
            Event::MessageDeleted { conversation } => {
                self.listener.data_changed();
                self.listener.message_deleted(conversation);
            }
            Event::Call {
                conversation,
                sent_at,
                offer,
                is_trusted,
            } => self.receive_call(conversation, sent_at, offer, is_trusted),
            Event::CallAnswered { call } => self.dismiss_call(call),
            Event::Unlinked => {
                self.database.transact(database::erase)?;
                self.listener.data_changed();
            }
            Event::CallEnded { conversation, call } => {
                self.receive_call_end(conversation, call);
            }
        }
        Ok(())
    }

    fn tell(&self, conversation: i64, content: &Content) -> Result<()> {
        let devices = Some(conversation);
        self.database.transact(|connection| {
            outbox::send_to_devices(connection, devices, rand::random(), content)
        })
    }
}

fn share(
    connection: &Connection,
    conversation: i64,
    identifier: Identifier,
    content: impl Fn(Option<Identifier>) -> Content,
) -> Result<()> {
    let shared = shared_conversation(connection, conversation)?;
    let everywhere = Some(shared.identifier);
    outbox::send_to_devices(connection, None, identifier, &content(everywhere))?;

    let is_group = groups::get(connection, conversation)?.is_some();
    if !is_group && database::devices(connection, Some(conversation))?.is_empty() {
        return Err(Error::NotConnected);
    }
    share_with_others(connection, conversation, identifier, content)
}

fn share_with_others(
    connection: &Connection,
    conversation: i64,
    identifier: Identifier,
    content: impl Fn(Option<Identifier>) -> Content,
) -> Result<()> {
    let Some(group) = groups::get(connection, conversation)? else {
        let devices = Some(conversation);
        return outbox::send_to_devices(connection, devices, identifier, &content(None));
    };
    let everywhere = Some(group.identifier);
    for member in groups::connected_members(connection, conversation)? {
        if !member.is_own_device() {
            outbox::send_as(connection, member.id, identifier, content(everywhere))?;
        }
    }
    Ok(())
}

fn change_timer(connection: &Connection, conversation: i64, seconds: u32) -> Result<()> {
    inbox::store_timer(connection, conversation, seconds)?;
    share(connection, conversation, rand::random(), |conversation| {
        Content::Timer {
            conversation,
            seconds,
        }
    })
}

fn safety_number(connection: &Connection, conversation: i64) -> Result<String> {
    if groups::get(connection, conversation)?.is_some() {
        return groups::safety_number(connection, conversation);
    }
    let others = identities(connection, Some(conversation))?;
    signal::safety_number(&own_identities(connection)?, &others)
}

fn own_identities(connection: &Connection) -> Result<Vec<Vec<u8>>> {
    let mut own = identities(connection, None)?;
    own.push(signal::own_identity(connection)?);
    own.sort();
    Ok(own)
}

fn identities(
    connection: &Connection,
    conversation: Option<i64>,
) -> Result<Vec<Vec<u8>>> {
    let devices = database::devices(connection, conversation)?;
    let mut identities: Vec<Vec<u8>> = devices
        .into_iter()
        .filter_map(|device| device.identity)
        .collect();
    identities.sort();
    Ok(identities)
}

#[uniffi::export]
pub fn available_reactions() -> Vec<String> {
    responses::REACTIONS.map(str::to_owned).to_vec()
}

#[uniffi::export]
pub fn derive_key(password: String, salt: Vec<u8>) -> Result<Vec<u8>> {
    let mut key = vec![0; 32];
    let password = Zeroizing::new(password);
    let parameters = Params::new(
        PASSWORD_MEMORY_KIBIBYTES,
        PASSWORD_PASSES,
        PASSWORD_LANES,
        None,
    )
    .map_err(|_| Error::Storage)?;
    Argon2::new(Algorithm::Argon2id, Version::V0x13, parameters)
        .hash_password_into(password.as_bytes(), &salt, &mut key)
        .map_err(|_| Error::Storage)?;
    Ok(key)
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

#[uniffi::export]
// Received pictures are decoded in Rust, because parsers in C are often attacked.
pub fn decode_picture(jpeg: Vec<u8>) -> Option<Picture> {
    let options = DecoderOptions::default()
        .set_max_width(MAX_PICTURE_SIDE)
        .set_max_height(MAX_PICTURE_SIDE)
        .jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(jpeg), options);
    let pixels = decoder.decode().ok()?;
    let (width, height) = decoder.dimensions()?;
    Some(Picture {
        width: width as u32,
        height: height as u32,
        pixels,
    })
}

fn now() -> i64 {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    elapsed.as_millis() as i64
}
