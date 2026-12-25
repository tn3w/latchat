mod call;
mod content;
mod database;
mod devices;
mod groups;
mod inbox;
mod moat;
mod outbox;
mod relay;
mod secret;
mod signal;
#[cfg(test)]
mod tests;
mod tor;

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use argon2::{Algorithm, Argon2, Params, Version};
use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine};
use futures::FutureExt;
use latchat_server::Mailboxes;
use libsignal_core::curve::CurveError;
use libsignal_protocol::SignalProtocolError;
use rusqlite::{Connection, ErrorCode};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::sleep;
use tracing::debug;
use zeroize::Zeroizing;
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use call::{Host, Microphone, Outgoing, RING_TIMEOUT, media_queue};
use content::{
    CallOffer, Content, File, Identifier, MAX_ENTRIES, MAX_FILE_SIZE, MAX_TEXT_SIZE,
    SharedConversation,
};
use database::{
    ContactState, Database, NewContact, NewMessage, own_name, setting,
    shared_conversation, store_message, store_setting,
};
use inbox::Event;
use moat::{Bridges, Captcha, Moat};
use relay::Pace;
use secret::{Secret, Side};
use tor::{Dialer, Tor};

uniffi::setup_scaffolding!();

const INVITE_PREFIX: &str = "latchat:";
const MAX_CALL_OFFER_AGE: u64 = 2 * 60 * 1000;
const MAX_BRIDGES: usize = 6;
const MAX_HOSTED_BLOBS: usize = 8_000;
const KEY_PREFIX: &str = "latchat-key:";
const RECONNECT_DELAY: Duration = Duration::from_secs(5);
const CLEANING_INTERVAL: Duration = Duration::from_secs(5);
const THOROUGH_CLEANINGS: usize = 12;
const PASSWORD_MEMORY_KIBIBYTES: u32 = 64 * 1024;
const PASSWORD_PASSES: u32 = 3;
const PASSWORD_LANES: u32 = 4;
const MAX_PICTURE_SIDE: usize = 2048;

use LatchatError as Error;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum LatchatError {
    #[error("the database is damaged or locked")]
    Storage,
    #[error("database: {0}")]
    Database(rusqlite::Error),
    #[error("signal protocol: {0}")]
    Signal(SignalProtocolError),
    #[error("the message is invalid")]
    InvalidMessage,
    #[error("the session is not post-quantum")]
    NotPostQuantum,
    #[error("the invite is invalid")]
    InvalidInvite,
    #[error("this conversation does not exist")]
    UnknownConversation,
    #[error("this contact is not connected yet")]
    NotConnected,
    #[error("only the admin of a group can change it")]
    NotAdmin,
    #[error("this is too large")]
    TooLarge,
    #[error("no bridges are set up")]
    NoBridges,
    #[error("the bridge service sent no usable answer")]
    Moat,
    #[error("the bridge service cannot be reached: {0}")]
    Http(#[from] reqwest::Error),
    #[error("tor: {0}")]
    Tor(#[from] arti_client::Error),
    #[error("tls: {0}")]
    Tls(#[from] rustls::Error),
    #[error("network: {0}")]
    Network(#[from] std::io::Error),
    #[error("not connected to the network")]
    Offline,
    #[error("this contact is offline")]
    PeerOffline,
    #[error("this is not the address of an onion service")]
    InvalidServer,
    #[error("one server or hidden service is needed to receive messages")]
    LastMailbox,
    #[error("only the first device can link and remove devices")]
    NotPrimary,
    #[error("only an app without chats can become another device")]
    NotEmpty,
    #[error("the call could not be set up")]
    Call,
}

impl Error {
    fn is_storage(&self) -> bool {
        matches!(self, Self::Database(_) | Self::Storage)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        match error.sqlite_error_code() {
            None | Some(ErrorCode::ConstraintViolation) => Self::InvalidMessage,
            Some(_) => Self::Database(error),
        }
    }
}

impl From<SignalProtocolError> for Error {
    fn from(error: SignalProtocolError) -> Self {
        match error {
            SignalProtocolError::InvalidState(signal::STORAGE, _) => Self::Storage,
            other => Self::Signal(other),
        }
    }
}

impl From<CurveError> for Error {
    fn from(error: CurveError) -> Self {
        Self::Signal(error.into())
    }
}

impl From<postcard::Error> for Error {
    fn from(_: postcard::Error) -> Self {
        Self::InvalidMessage
    }
}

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
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct GroupMember {
    pub name: String,
    pub contact: Option<i64>,
    pub conversation: Option<i64>,
    pub is_connected: bool,
    pub is_verified: bool,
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

#[derive(Deserialize, Serialize)]
struct Invite {
    secret: [u8; 32],
    identity: Vec<u8>,
    server: Option<String>,
    is_device: bool,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct StoredMessage {
    pub id: i64,
    pub sender: Option<String>,
    pub text: String,
    pub mime: Option<String>,
    pub notice: Option<Notice>,
    pub sent_at: i64,
    pub expires_at: Option<i64>,
    pub state: MessageState,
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
    fn call_changed(&self, status: CallStatus);
    fn media_received(&self, media: Media);
}

struct ActiveCall {
    id: Identifier,
    status: CallStatus,
    offer: Option<CallOffer>,
    is_trusted: bool,
    microphone: Microphone,
    outgoing: Option<Outgoing>,
    reaching: JoinSet<Result<Box<dyn tor::Connection>>>,
    task: Option<AbortHandle>,
}

struct Core {
    database: Database,
    listener: Arc<dyn Listener>,
    mailboxes: Mutex<HashMap<String, Arc<Mailboxes>>>,
    call: Mutex<Option<ActiveCall>>,
    call_host: Mutex<Option<Host>>,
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
        self.core.database.transact(own_name)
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
                let is_affected = contact.reads_at == address;
                if is_affected && contact.state == ContactState::Connected {
                    let server = database::pick_mailbox(connection)?;
                    database::read_at(connection, contact.id, &server)?;
                    outbox::send(connection, contact.id, Content::Moved { server })?;
                }
            }
            Ok(())
        })
    }

    pub fn create_invite(&self) -> Result<String> {
        self.change(|connection| {
            let conversation = SharedConversation {
                identifier: rand::random(),
                name: String::new(),
                is_hidden: false,
                timer: 0,
            };
            let id = database::create_conversation(connection, &conversation)?;
            create_invite(connection, Some(id))
        })
    }

    pub fn accept_invite(&self, invite: String) -> Result<i64> {
        let invite = parse_invite(&invite)?;
        if invite.is_device {
            return Err(Error::InvalidInvite);
        }
        self.change(|connection| {
            let conversation = SharedConversation {
                identifier: rand::random(),
                name: String::new(),
                is_hidden: false,
                timer: 0,
            };
            let id = database::create_conversation(connection, &conversation)?;
            join(connection, Some(id), &invite)?;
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
            create_invite(connection, None)
        })
    }

    pub fn link_to(&self, invite: String, device: String) -> Result<()> {
        let invite = parse_invite(&invite)?;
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
            join(connection, None, &invite)
        })
    }

    pub fn set_device_name(&self, name: String) -> Result<()> {
        self.change(|connection| store_setting(connection, "device", name.as_bytes()))
    }

    pub fn devices(&self) -> Result<Vec<Device>> {
        self.read(|connection| {
            let own = own_identity(connection)?;
            let mut devices = Vec::new();
            for device in database::all_devices(connection, None)? {
                let is_confirmed = device.state == ContactState::Connected;
                let Some(identity) = device.identity else {
                    continue;
                };
                if !is_confirmed && device.state != ContactState::Waiting {
                    continue;
                }
                let own = std::slice::from_ref(&own);
                devices.push(Device {
                    id: device.id,
                    name: device.name,
                    safety_number: signal::safety_number(own, &[identity])?,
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

    pub fn messages(&self, conversation: i64) -> Result<Vec<StoredMessage>> {
        self.core
            .database
            .transact(|connection| database::messages(connection, conversation))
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

    pub fn file(&self, message: i64) -> Result<Vec<u8>> {
        self.core.database.transact(|connection| {
            let statement = "SELECT file FROM messages WHERE id = ?";
            Ok(connection.query_row(statement, [message], |row| row.get(0))?)
        })
    }

    pub fn send_text(&self, conversation: i64, text: String) -> Result<()> {
        if text.len() > MAX_TEXT_SIZE {
            return Err(Error::TooLarge);
        }
        self.send(conversation, text, None)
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
        self.send(conversation, name, Some(File { mime, bytes }))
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
        self.core
            .database
            .transact(|connection| database::group_members(connection, group))
    }

    pub fn safety_number(&self, conversation: i64) -> Result<String> {
        self.read(|connection| safety_number(connection, conversation))
    }

    pub fn verify_number(&self, conversation: i64, number: String) -> Result<bool> {
        self.change(|connection| {
            let is_right = safety_number(connection, conversation)? == number;
            if is_right {
                database::set_verified(connection, conversation, true)?;
            }
            Ok(is_right)
        })
    }

    pub fn remove_verification(&self, conversation: i64) -> Result<()> {
        self.change(|connection| database::set_verified(connection, conversation, false))
    }

    pub fn public_key(&self) -> Result<String> {
        let identities = self.read(own_identities)?;
        let encoded = BASE64_URL_SAFE_NO_PAD.encode(identities.concat());
        Ok(format!("{KEY_PREFIX}{encoded}"))
    }

    pub fn verify_key(&self, conversation: i64, public_key: String) -> Result<bool> {
        let encoded = public_key.trim().trim_start_matches(KEY_PREFIX);
        let Ok(scanned) = BASE64_URL_SAFE_NO_PAD.decode(encoded) else {
            return Ok(false);
        };
        self.change(|connection| {
            let known = identities(connection, Some(conversation))?.concat();
            let is_right = !known.is_empty() && known == scanned;
            if is_right {
                database::set_verified(connection, conversation, true)?;
            }
            Ok(is_right)
        })
    }

    pub async fn start_call(&self, conversation: i64, video: bool) -> Result<()> {
        let tor = self.tor().await?;
        let id = rand::random();
        let outgoing = self.core.begin_call(
            id,
            conversation,
            video,
            CallState::Preparing,
            None,
            false,
        )?;

        let core = self.core.clone();
        let outgoing = outgoing.ok_or(Error::Call)?;
        self.core.run_call(id, async move {
            let prepared = core.call_host().take();
            let mut host = match prepared {
                Some(host) => host,
                None => Host::open(&*tor).await?,
            };
            core.tell(conversation, &Content::Call(host.offer(id, video)))?;
            core.set_call_state(CallState::Ringing);

            let stream = host.wait_for_answer().await?;
            core.tell(conversation, &Content::CallAnswered { call: id })?;
            core.set_call_state(CallState::Connected);
            call::talk(stream, video, outgoing, core.listener.clone()).await
        });
        Ok(())
    }

    pub async fn accept_call(&self) -> Result<()> {
        let tor = self.tor().await?;
        if let Some(call) = self.core.call().as_mut() {
            call.is_trusted = true;
        }
        self.core.reach_caller(&tor);
        let accepted = self.core.call().as_mut().and_then(|call| {
            let reaching = std::mem::take(&mut call.reaching);
            Some((call.offer.take()?, call.outgoing.take()?, reaching))
        });
        let (offer, outgoing, mut reaching) = accepted.ok_or(Error::Call)?;

        let core = self.core.clone();
        self.core.run_call(offer.call, async move {
            core.set_call_state(CallState::Connecting);
            let reached = reaching.join_next().await.ok_or(Error::Offline)?;
            let stream = reached.map_err(|_| Error::Offline)??;
            let stream = call::connect(stream, offer.certificate, &offer.token).await?;
            core.set_call_state(CallState::Connected);
            call::talk(stream, offer.video, outgoing, core.listener.clone()).await
        });
        Ok(())
    }

    pub fn end_call(&self) {
        let id = self.core.call().as_ref().map(|call| call.id);
        if let Some(id) = id {
            self.core.finish_call(id, true);
        }
    }

    pub fn send_media(&self, media: Media) -> bool {
        let call = self.core.call();
        call.as_ref()
            .is_some_and(|call| call.microphone.send(media))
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

    fn send(&self, conversation: i64, text: String, file: Option<File>) -> Result<()> {
        self.change(|connection| {
            let shared = shared_conversation(connection, conversation)?;
            let identifier = rand::random();
            let message = NewMessage {
                conversation,
                identifier,
                sender: None,
                text: &text,
                mime: file.as_ref().map(|file| file.mime.as_str()),
                file: file.as_ref().map(|file| file.bytes.as_slice()),
                sent_at: now(),
                timer: shared.timer,
                hides_delivery: false,
            };
            store_message(connection, &message)?;

            let content = |conversation| Content::Text {
                conversation,
                text: text.clone(),
                file: file.clone(),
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

fn clean_regularly(core: &Weak<Core>) {
    for round in 1.. {
        thread::sleep(CLEANING_INTERVAL);
        let Some(core) = core.upgrade() else {
            return;
        };
        if let Err(error) = core.clean(round % THOROUGH_CLEANINGS == 0) {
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
        let mailboxes = Arc::new(Mailboxes::new(MAX_HOSTED_BLOBS, 1)?);
        hosted.insert(address.to_owned(), mailboxes.clone());
        Ok(mailboxes)
    }

    fn bridges(&self) -> Result<Vec<String>> {
        let stored = self
            .database
            .transact(|connection| setting(connection, "bridges"))?;
        let lines = String::from_utf8(stored.unwrap_or_default());
        Ok(lines
            .map_err(|_| Error::Storage)?
            .lines()
            .map(str::to_owned)
            .collect())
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

    fn receive(self: &Arc<Self>, contact: i64, blob: &[u8]) -> Result<()> {
        let events = self
            .database
            .transact(|connection| inbox::receive(connection, contact, blob))?;
        events.into_iter().try_for_each(|event| self.handle(event))
    }

    fn handle(self: &Arc<Self>, event: Event) -> Result<()> {
        match event {
            Event::Changed => self.listener.data_changed(),
            Event::Message {
                conversation,
                sender,
                text,
            } => {
                self.listener.data_changed();
                self.listener.message_received(conversation, sender, text);
            }
            Event::Call {
                conversation,
                sent_at,
                offer,
                is_trusted,
            } => {
                self.receive_call(conversation, sent_at, offer, is_trusted)?;
            }
            Event::CallAnswered { call } => self.dismiss_call(call),
            Event::Unlinked => {
                self.database.transact(database::erase)?;
                self.listener.data_changed();
            }
            Event::CallEnded { conversation, call } => {
                let is_current = self
                    .call()
                    .as_ref()
                    .is_some_and(|active| active.status.conversation == conversation);
                if is_current {
                    self.finish_call(call, false);
                }
            }
        }
        Ok(())
    }

    fn receive_call(
        self: &Arc<Self>,
        conversation: i64,
        sent_at: i64,
        offer: CallOffer,
        is_trusted: bool,
    ) -> Result<()> {
        if now().abs_diff(sent_at) > MAX_CALL_OFFER_AGE {
            return Ok(());
        }

        let call = offer.call;
        let video = offer.video;
        let state = CallState::Incoming;
        let offer = Some(offer);
        let began = self.begin_call(call, conversation, video, state, offer, is_trusted);
        if began.is_err() {
            return Ok(());
        }

        let core = self.clone();
        tokio::spawn(async move {
            sleep(RING_TIMEOUT).await;
            core.dismiss_call(call);
        });
        Ok(())
    }

    fn dismiss_call(&self, id: Identifier) {
        let is_unanswered = self
            .call()
            .as_ref()
            .is_some_and(|active| active.offer.is_some());
        if is_unanswered {
            self.finish_call(id, false);
        }
    }

    fn call(&self) -> MutexGuard<'_, Option<ActiveCall>> {
        self.call
            .lock()
            .expect("no code panics while it holds the call")
    }

    fn reach_caller(&self, dialer: &Arc<dyn Dialer>) {
        let mut active = self.call();
        let Some(call) = active.as_mut().filter(|call| call.is_trusted) else {
            return;
        };
        let onion = call.offer.as_ref().map(|offer| offer.onion.clone());
        if let Some(onion) = onion
            && call.reaching.is_empty()
        {
            call.reaching.spawn(call::reach(dialer.clone(), onion));
        }
    }

    fn call_host(&self) -> MutexGuard<'_, Option<Host>> {
        self.call_host
            .lock()
            .expect("no code panics while it holds the host")
    }

    fn has_call_host(&self) -> bool {
        self.call_host().is_some()
    }

    fn keep_call_host(&self, host: Host) {
        *self.call_host() = Some(host);
    }

    fn is_talking(&self) -> bool {
        self.call()
            .as_ref()
            .is_some_and(|call| call.status.state == CallState::Connected)
    }

    fn begin_call(
        &self,
        id: Identifier,
        conversation: i64,
        video: bool,
        state: CallState,
        offer: Option<CallOffer>,
        is_trusted: bool,
    ) -> Result<Option<Outgoing>> {
        let name = self.database.transact(|connection| {
            if database::devices(connection, Some(conversation))?.is_empty() {
                return Err(Error::NotConnected);
            }
            Ok(shared_conversation(connection, conversation)?.name)
        })?;
        let status = CallStatus {
            conversation,
            name,
            video,
            state,
        };

        let mut call = self.call();
        if call.is_some() {
            return Err(Error::Call);
        }
        let (microphone, outgoing) = media_queue();
        let (kept, returned) = match offer {
            Some(_) => (Some(outgoing), None),
            None => (None, Some(outgoing)),
        };
        *call = Some(ActiveCall {
            id,
            status: status.clone(),
            offer,
            is_trusted,
            microphone,
            outgoing: kept,
            reaching: JoinSet::new(),
            task: None,
        });
        drop(call);
        self.listener.call_changed(status);
        Ok(returned)
    }

    fn run_call(
        self: &Arc<Self>,
        id: Identifier,
        work: impl Future<Output = Result<()>> + Send + 'static,
    ) {
        let core = self.clone();
        let task = tokio::spawn(async move {
            let _ = work.await;
            core.finish_call(id, true);
        });
        if let Some(call) = self.call().as_mut() {
            call.task = Some(task.abort_handle());
        }
    }

    fn set_call_state(&self, state: CallState) {
        let status = self.call().as_mut().map(|call| {
            call.status.state = state;
            call.status.clone()
        });
        if let Some(status) = status {
            self.listener.call_changed(status);
        }
    }

    fn finish_call(&self, id: Identifier, tells_contact: bool) {
        let Some(call) = self.call().take_if(|call| call.id == id) else {
            return;
        };
        if tells_contact {
            let _ = self.tell(call.status.conversation, &Content::EndCall { call: id });
        }
        let status = CallStatus {
            state: CallState::Ended,
            ..call.status
        };
        self.listener.call_changed(status);
        if let Some(task) = call.task {
            task.abort();
        }
    }

    fn tell(&self, conversation: i64, content: &Content) -> Result<()> {
        let devices = Some(conversation);
        self.database.transact(|connection| {
            outbox::send_to_devices(connection, devices, rand::random(), content)
        })
    }
}

fn create_invite(connection: &Connection, conversation: Option<i64>) -> Result<String> {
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
    let invite = Invite {
        secret: secret.0,
        identity: own_identity(connection)?,
        server: Some(server).filter(|server| server != tor::DEFAULT_SERVER),
        is_device: conversation.is_none(),
    };
    encode_invite(&invite)
}

fn encode_invite(invite: &Invite) -> Result<String> {
    let encoded = BASE64_URL_SAFE_NO_PAD.encode(postcard::to_stdvec(invite)?);
    Ok(format!("{INVITE_PREFIX}{encoded}"))
}

fn parse_invite(invite: &str) -> Result<Invite> {
    let encoded = invite.trim().strip_prefix(INVITE_PREFIX);
    let bytes = BASE64_URL_SAFE_NO_PAD
        .decode(encoded.ok_or(Error::InvalidInvite)?)
        .map_err(|_| Error::InvalidInvite)?;
    let mut invite: Invite =
        postcard::from_bytes(&bytes).map_err(|_| Error::InvalidInvite)?;
    if let Some(server) = &invite.server {
        invite.server = Some(tor::parse_address(server)?);
    }
    Ok(invite)
}

fn join(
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

fn share(
    connection: &Connection,
    conversation: i64,
    identifier: Identifier,
    content: impl Fn(Option<Identifier>) -> Content,
) -> Result<()> {
    let shared = shared_conversation(connection, conversation)?;
    let everywhere = Some(shared.identifier);
    outbox::send_to_devices(connection, None, identifier, &content(everywhere))?;

    if groups::get(connection, conversation)?.is_none() {
        if database::devices(connection, Some(conversation))?.is_empty() {
            return Err(Error::NotConnected);
        }
        let devices = Some(conversation);
        return outbox::send_to_devices(connection, devices, identifier, &content(None));
    }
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
    let others = identities(connection, Some(conversation))?;
    signal::safety_number(&own_identities(connection)?, &others)
}

fn own_identities(connection: &Connection) -> Result<Vec<Vec<u8>>> {
    let mut own = identities(connection, None)?;
    own.push(own_identity(connection)?);
    own.sort();
    Ok(own)
}

fn own_identity(connection: &Connection) -> Result<Vec<u8>> {
    let identity = signal::own_identity(connection)?;
    Ok(identity.identity_key().serialize().into())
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
pub fn derive_key(password: String, salt: Vec<u8>) -> Result<Vec<u8>> {
    let mut key = vec![0; 32];
    let password = Zeroizing::new(password);
    let parameters = Params::new(
        PASSWORD_MEMORY_KIBIBYTES,
        PASSWORD_PASSES,
        PASSWORD_LANES,
        None,
    );
    let parameters = parameters.map_err(|_| Error::Storage)?;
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
