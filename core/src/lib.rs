mod call;
mod content;
mod database;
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

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine};
use libsignal_core::curve::CurveError;
use libsignal_protocol::SignalProtocolError;
use rusqlite::params;
use tokio::sync::watch;
use tokio::task::AbortHandle;
use tokio::time::sleep;
use tracing::debug;

use call::{Host, Microphone, Outgoing, RING_TIMEOUT, media_queue};
use content::{CallOffer, Content, File, Identifier, MAX_FILE_SIZE, MAX_TEXT_SIZE};
use database::{Database, NewMessage, own_name, setting, store_message, store_setting};
use inbox::Event;
use moat::{Bridges, Captcha, Moat};
use relay::Pace;
use secret::{Secret, Side};
use tor::{Dialer, Tor};

uniffi::setup_scaffolding!();

const INVITE_PREFIX: &str = "latchat:";
const MAX_CALL_OFFER_AGE: i64 = 2 * 60 * 1000;
const MAX_BRIDGES: usize = 6;
const RECONNECT_DELAY: Duration = Duration::from_secs(5);

use LatchatError as Error;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum LatchatError {
    #[error("the database is damaged or locked")]
    Storage,
    #[error("database: {0}")]
    Database(#[from] rusqlite::Error),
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
    #[error("the call could not be set up")]
    Call,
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
    pub last_text: Option<String>,
    pub last_at: i64,
    pub unread: u32,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct GroupMember {
    pub name: String,
    pub contact: Option<i64>,
    pub is_connected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, uniffi::Enum)]
pub enum MessageState {
    Sending,
    Sent,
    Delivered,
    Received,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct StoredMessage {
    pub id: i64,
    pub sender: Option<String>,
    pub text: String,
    pub mime: Option<String>,
    pub sent_at: i64,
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
    pub contact: i64,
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
    microphone: Microphone,
    outgoing: Option<Outgoing>,
    task: Option<AbortHandle>,
}

struct Core {
    database: Database,
    listener: Arc<dyn Listener>,
    call: Mutex<Option<ActiveCall>>,
}

struct Network {
    tor: Arc<Tor>,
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
        let database = Database::open(&directory.join("latchat.db"), &key)?;
        Ok(Arc::new(Self {
            core: Arc::new(Core {
                database,
                listener,
                call: Mutex::default(),
            }),
            directory,
            lyrebird,
            is_foreground: watch::Sender::new(true),
            network: Default::default(),
            moat: Default::default(),
        }))
    }

    pub fn name(&self) -> Result<String> {
        self.core
            .database
            .transact(|connection| own_name(connection))
    }

    pub fn set_name(&self, name: String) -> Result<()> {
        self.core.database.transact(|connection| {
            store_setting(connection, "name", name.trim().as_bytes())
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
        let tor = Arc::new(tor);
        let relay = self.start_relay(tor.clone(), Pace::default());
        *network = Some(Network { tor, relay });
        Ok(())
    }

    pub fn set_foreground(&self, is_foreground: bool) {
        self.is_foreground.send_replace(is_foreground);
    }

    pub fn create_invite(&self) -> Result<String> {
        self.change(|connection| {
            let (_, secret) = groups::create_invite(connection, "", None)?;
            Ok(format!(
                "{INVITE_PREFIX}{}",
                BASE64_URL_SAFE_NO_PAD.encode(secret.0)
            ))
        })
    }

    pub fn accept_invite(&self, invite: String) -> Result<i64> {
        let encoded = invite.trim().strip_prefix(INVITE_PREFIX);
        let bytes = BASE64_URL_SAFE_NO_PAD.decode(encoded.ok_or(Error::InvalidInvite)?);
        let secret: [u8; 32] = bytes
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or(Error::InvalidInvite)?;
        self.change(|connection| {
            let is_known = database::contacts(connection)?
                .iter()
                .any(|contact| contact.secret.0 == secret);
            if is_known {
                return Err(Error::InvalidInvite);
            }
            database::create_contact(connection, "", Side::Joiner, Secret(secret), None)
        })
    }

    pub fn conversations(&self) -> Result<Vec<Conversation>> {
        self.core
            .database
            .transact(|connection| database::conversations(connection))
    }

    pub fn messages(&self, conversation: i64) -> Result<Vec<StoredMessage>> {
        self.core
            .database
            .transact(|connection| database::messages(connection, conversation))
    }

    pub fn mark_read(&self, conversation: i64) -> Result<()> {
        self.change(|connection| {
            connection.execute(
                "UPDATE messages SET is_read = 1 WHERE conversation = ?",
                [conversation],
            )?;
            Ok(())
        })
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
        self.send(conversation, &text, None, |group| Content::Text {
            group,
            text: text.clone(),
        })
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
        let file = File { name, mime, bytes };
        self.send(conversation, &file.name, Some(&file), |group| {
            Content::File {
                group,
                file: file.clone(),
            }
        })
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

    pub fn safety_number(&self, contact: i64) -> Result<String> {
        self.core.database.transact(|connection| {
            let contact = database::contact(connection, contact)?;
            let identity = contact.identity.ok_or(Error::NotConnected)?;
            signal::safety_number(connection, &identity)
        })
    }

    pub fn set_verified(&self, contact: i64, is_verified: bool) -> Result<()> {
        self.change(|connection| {
            connection.execute(
                "UPDATE contacts SET is_verified = ? WHERE id = ?",
                params![is_verified, contact],
            )?;
            Ok(())
        })
    }

    pub async fn start_call(&self, contact: i64, video: bool) -> Result<()> {
        let tor = self.tor().await?;
        let id = rand::random();
        let outgoing =
            self.core
                .begin_call(id, contact, video, CallState::Preparing, None)?;

        let core = self.core.clone();
        let outgoing = outgoing.ok_or(Error::Call)?;
        self.core.run_call(id, async move {
            let mut host = Host::open(&tor).await?;
            let offer = Content::Call(host.offer(id, video));
            core.database
                .transact(|connection| outbox::send(connection, contact, offer))?;
            core.set_call_state(CallState::Ringing);

            let stream = host.wait_for_answer().await?;
            core.set_call_state(CallState::Connected);
            call::talk(stream, video, outgoing, core.listener.clone()).await
        });
        Ok(())
    }

    pub async fn accept_call(&self) -> Result<()> {
        let tor = self.tor().await?;
        let accepted = self
            .core
            .call()
            .as_mut()
            .and_then(|call| Some((call.offer.take()?, call.outgoing.take()?)));
        let (offer, outgoing) = accepted.ok_or(Error::Call)?;

        let core = self.core.clone();
        self.core.run_call(offer.call, async move {
            core.set_call_state(CallState::Connecting);
            let stream = call::answer(&tor, &offer).await?;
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
                        relay::run(core.clone(), dialer.clone(), pace, is_foreground)
                            .await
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

    async fn tor(&self) -> Result<Arc<Tor>> {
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
        self.core.store_bridges(bridges)?;
        if let Some(network) = self.network.lock().await.as_mut() {
            network.tor.use_bridges(bridges)?;
            network.relay.abort();
            network.relay = self.start_relay(network.tor.clone(), Pace::default());
        }
        Ok(())
    }

    fn change<T>(
        &self,
        work: impl FnOnce(&rusqlite::Transaction) -> Result<T>,
    ) -> Result<T> {
        let result = self.core.database.transact(work)?;
        self.core.listener.data_changed();
        Ok(result)
    }

    fn send(
        &self,
        conversation: i64,
        text: &str,
        file: Option<&File>,
        content: impl Fn(Option<Identifier>) -> Content,
    ) -> Result<()> {
        self.change(|connection| {
            let identifier = rand::random();
            let message = NewMessage {
                conversation,
                identifier,
                sender: None,
                text,
                mime: file.map(|file| file.mime.as_str()),
                file: file.map(|file| file.bytes.as_slice()),
                sent_at: now(),
            };
            store_message(connection, &message)?;

            let Some(group) = groups::get(connection, conversation)? else {
                return outbox::send_as(
                    connection,
                    conversation,
                    identifier,
                    content(None),
                );
            };
            for member in groups::connected_members(connection, group.id)? {
                let content = content(Some(group.identifier));
                outbox::send_as(connection, member, identifier, content)?;
            }
            Ok(())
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

impl Core {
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
        let event = self
            .database
            .transact(|connection| inbox::receive(connection, contact, blob))?;
        match event {
            None => {}
            Some(Event::Changed) => self.listener.data_changed(),
            Some(Event::Message {
                conversation,
                sender,
                text,
            }) => {
                self.listener.data_changed();
                self.listener.message_received(conversation, sender, text);
            }
            Some(Event::Call {
                contact,
                sent_at,
                offer,
            }) => {
                self.receive_call(contact, sent_at, offer)?;
            }
            Some(Event::CallEnded { contact, call }) => {
                let is_current = self
                    .call()
                    .as_ref()
                    .is_some_and(|active| active.status.contact == contact);
                if is_current {
                    self.finish_call(call, false);
                }
            }
        }
        Ok(())
    }

    fn receive_call(
        self: &Arc<Self>,
        contact: i64,
        sent_at: i64,
        offer: CallOffer,
    ) -> Result<()> {
        if now() - sent_at > MAX_CALL_OFFER_AGE {
            return Ok(());
        }

        let call = offer.call;
        let video = offer.video;
        let began =
            self.begin_call(call, contact, video, CallState::Incoming, Some(offer));
        if began.is_err() {
            return self.send_end(contact, call);
        }

        let core = self.clone();
        tokio::spawn(async move {
            sleep(RING_TIMEOUT).await;
            let is_unanswered = core
                .call()
                .as_ref()
                .is_some_and(|active| active.offer.is_some());
            if is_unanswered {
                core.finish_call(call, false);
            }
        });
        Ok(())
    }

    fn call(&self) -> MutexGuard<'_, Option<ActiveCall>> {
        self.call
            .lock()
            .expect("no code panics while it holds the call")
    }

    fn begin_call(
        &self,
        id: Identifier,
        contact: i64,
        video: bool,
        state: CallState,
        offer: Option<CallOffer>,
    ) -> Result<Option<Outgoing>> {
        let known = self
            .database
            .transact(|connection| database::contact(connection, contact))?;
        if known.state != ConversationState::Connected {
            return Err(Error::NotConnected);
        }
        let status = CallStatus {
            contact,
            name: known.name,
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
            microphone,
            outgoing: kept,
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
            let _ = self.send_end(call.status.contact, id);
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

    fn send_end(&self, contact: i64, call: Identifier) -> Result<()> {
        self.database.transact(|connection| {
            outbox::send(connection, contact, Content::EndCall { call })
        })
    }
}

fn now() -> i64 {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    elapsed.as_millis() as i64
}
