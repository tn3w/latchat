// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::stream::unfold;
use latchat_server::Mailboxes;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::AbortHandle;
use tokio::time::{sleep, timeout};

use crate::content::{
    Answer, CallOffer, Content, Identifier, Introduction, MAX_TEXT_SIZE, Member,
    SharedConversation, Standing, Target,
};
use crate::database::{Contact, ContactState, NewContact};
use crate::groups;
use crate::invite::Invite;
use crate::relay::Pace;
use crate::secret::{Secret, Side};
use crate::tor::{self, Connection, DEFAULT_SERVER, Dialer, OnionService, Tor};
use crate::{
    CallState, CallStatus, ConnectionStatus, ConversationState, Error, Latchat, Listener,
    Media, MediaKind, MemberWarning, MessageState, Notice, Quote, Result, Settings,
    StoredMessage, database, outbox,
};

const FAST: Pace = Pace {
    receive: Duration::from_millis(4),
    send: Duration::from_millis(3),
    bulk: Duration::from_millis(5),
    background_receive: Duration::from_millis(4),
    background_send: Duration::from_millis(3),
    visit: Duration::from_millis(5),
    receipt: Duration::from_millis(10),
    late_receipt: Duration::from_millis(10),
    resend: Duration::from_millis(50),
    warm_up: Duration::from_millis(50),
    retry: Duration::from_millis(50),
};

#[derive(Default)]
pub struct Recorder {
    pub media: Mutex<Vec<Media>>,
    announced: Mutex<Vec<String>>,
}

impl Listener for Recorder {
    fn connection_changed(&self, _: ConnectionStatus) {}
    fn data_changed(&self) {}
    fn message_received(&self, _: i64, _: String, text: String) {
        self.announced.lock().unwrap().push(text);
    }
    fn message_deleted(&self, _: i64) {}
    fn call_changed(&self, _: CallStatus) {}
    fn media_received(&self, media: Media) {
        self.media.lock().unwrap().push(media);
    }
}

#[derive(Default)]
struct Network(Mutex<HashMap<String, SocketAddr>>);

impl Network {
    fn add(&self, address: &str, server: SocketAddr) {
        self.0.lock().unwrap().insert(address.into(), server);
    }
}

#[async_trait]
impl Dialer for Network {
    async fn dial(&self, server: &str) -> Result<Box<dyn Connection>> {
        let address = self.0.lock().unwrap().get(server).copied();
        let stream = TcpStream::connect(address.ok_or(Error::PeerOffline)?).await?;
        Ok(Box::new(stream))
    }

    async fn host(&self, seed: &[u8; 32]) -> Result<OnionService> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = tor::address_of(seed);
        self.add(&address, listener.local_addr()?);
        let streams = unfold(listener, |listener| async {
            let (stream, _) = listener.accept().await.ok()?;
            Some((Box::new(stream) as Box<dyn Connection>, listener))
        });
        Ok(OnionService {
            address,
            streams: Box::pin(streams),
            _service: None,
            _state: None,
        })
    }
}

struct ThroughBridge {
    network: Arc<Network>,
    bridge: Mutex<String>,
}

#[async_trait]
impl Dialer for ThroughBridge {
    fn use_bridges(&self, bridges: &[String]) -> Result<()> {
        *self.bridge.lock().unwrap() = bridges[0].clone();
        Ok(())
    }

    async fn dial(&self, server: &str) -> Result<Box<dyn Connection>> {
        if *self.bridge.lock().unwrap() != "working" {
            return Err(Error::Offline);
        }
        self.network.dial(server).await
    }

    async fn host(&self, seed: &[u8; 32]) -> Result<OnionService> {
        self.network.host(seed).await
    }
}

struct Server {
    address: SocketAddr,
    network: Arc<Network>,
    runtime: Option<tokio::runtime::Runtime>,
}

impl Server {
    fn start() -> Self {
        Self::start_at("127.0.0.1:0")
    }

    fn start_at(address: &str) -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let bound = std::net::TcpListener::bind(address).unwrap();
        bound.set_nonblocking(true).unwrap();
        let address = bound.local_addr().unwrap();
        runtime.spawn(async move {
            let listener = TcpListener::from_std(bound).unwrap();
            let mailboxes = Mailboxes::new(latchat_server::MAX_BLOBS, 1).unwrap();
            latchat_server::serve(listener.into(), mailboxes.into()).await;
        });
        let network = Arc::new(Network::default());
        network.add(DEFAULT_SERVER, address);
        Self {
            address,
            network,
            runtime: Some(runtime),
        }
    }

    fn stop(self) -> String {
        self.address.to_string()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.runtime.take().unwrap().shutdown_background();
    }
}

// SQLCipher is not ready for two threads that open the first database at once.
static SQLCIPHER: LazyLock<()> = LazyLock::new(|| {
    rusqlite::Connection::open_in_memory().unwrap();
});

struct Phone {
    app: Arc<Latchat>,
    recorder: Arc<Recorder>,
    directory: PathBuf,
}

impl Phone {
    fn new(name: &str) -> Self {
        LazyLock::force(&SQLCIPHER);
        let directory =
            std::env::temp_dir().join(format!("latchat-{:x}", rand::random::<u64>()));
        let recorder = Arc::new(Recorder::default());
        let app = Latchat::open(
            directory.to_string_lossy().into(),
            String::new(),
            vec![7; 32],
            recorder.clone(),
        )
        .unwrap();
        app.set_name(name.into()).unwrap();
        Self {
            app,
            recorder,
            directory,
        }
    }

    fn connect(&self, network: &Arc<Network>) -> AbortHandle {
        let relay = self.app.start_relay(network.clone(), FAST);
        *self.app.network.try_lock().unwrap() = Some(crate::Network {
            tor: network.clone(),
            relay: relay.clone(),
        });
        relay
    }

    fn online(name: &str, network: &Arc<Network>) -> Self {
        let phone = Self::new(name);
        phone.connect(network);
        phone
    }

    async fn link(&self, network: &Arc<Network>) -> Self {
        let device = Self::online("", network);
        let invite = self.app.create_device_invite().unwrap();
        device.app.link_to(invite, "Tablet".into()).unwrap();
        eventually("the device waits", || {
            self.app.devices().unwrap().len() == 1
                && device.app.devices().unwrap().len() == 1
        })
        .await;
        let waiting = self.app.devices().unwrap().remove(0);
        assert!(!waiting.is_confirmed);
        let shown = device.app.devices().unwrap().remove(0).safety_number;
        assert_eq!(waiting.safety_number, shown);
        self.app.confirm_device(waiting.id).unwrap();
        eventually("the device is linked", || {
            self.app.devices().unwrap().len() == 1
                && device.app.name().unwrap() == self.app.name().unwrap()
        })
        .await;
        device
    }

    fn identity(&self) -> Vec<u8> {
        self.app.read(crate::signal::own_identity).unwrap()
    }

    fn member(&self) -> Member {
        Member {
            identity: self.identity(),
            person: rand::random(),
            name: self.app.name().unwrap(),
        }
    }

    fn contact_with(&self, other: &Phone) -> Contact {
        let identity = other.identity();
        self.app
            .read(|connection| database::connected_contact(connection, &identity))
            .unwrap()
            .unwrap()
    }

    fn send_to(&self, other: &Phone, content: Content) {
        let id = self.contact_with(other).id;
        self.app
            .change(|connection| outbox::send(connection, id, content))
            .unwrap();
    }

    fn sequence_to(&self, other: &Phone) -> i64 {
        let id = self.contact_with(other).id;
        count(
            self,
            &format!("SELECT sequence FROM contacts WHERE id = {id}"),
        )
    }

    fn send_large_file(&self, conversation: i64, size: usize) {
        let mime = "application/octet-stream".into();
        self.app
            .send_file(conversation, "large.bin".into(), mime, vec![1; size])
            .unwrap();
    }

    async fn ring(&self, other: &Phone, conversation: i64) {
        self.app.start_call(conversation, false).await.unwrap();
        eventually("the other phone rings", || other.call_state().is_some()).await;
    }

    fn is_settled(&self) -> bool {
        let statement = "SELECT (SELECT count(*) FROM outbox)
             + (SELECT count(*) FROM receipts)";
        count(self, statement) == 0
    }

    fn contact_devices(&self) -> usize {
        let conversations = self.app.conversations().unwrap();
        let Some(first) = conversations.first() else {
            return 0;
        };
        self.app
            .read(|connection| database::devices(connection, Some(first.id)))
            .unwrap()
            .len()
    }

    fn servers(&self) -> Vec<String> {
        let mailboxes = self.app.mailboxes().unwrap();
        mailboxes
            .into_iter()
            .map(|mailbox| mailbox.address)
            .collect()
    }

    fn use_only_hidden_service(&self) {
        self.app.add_hidden_service().unwrap();
        self.app.remove_mailbox(DEFAULT_SERVER.into()).unwrap();
    }

    fn group_identifier(&self, group: i64) -> Identifier {
        let shared = |connection: &_| crate::shared_conversation(connection, group);
        self.app.read(shared).unwrap().identifier
    }

    fn identifier_of(&self, text: &str) -> Identifier {
        let statement = "SELECT identifier FROM messages WHERE text = ?";
        self.app
            .read(|connection| {
                Ok(connection.query_row(statement, [text], |row| row.get(0))?)
            })
            .unwrap()
    }

    fn states(&self, conversation: i64) -> Vec<MessageState> {
        let messages = self.app.messages(conversation, 100).unwrap();
        messages
            .into_iter()
            .filter(|message| message.notice.is_none())
            .map(|message| message.state)
            .collect()
    }

    fn call_state(&self) -> Option<CallState> {
        self.app.core.call().as_ref().map(|call| call.status.state)
    }

    fn conversation(&self, name: &str) -> Option<i64> {
        let conversations = self.app.conversations().unwrap();
        conversations
            .iter()
            .find(|conversation| {
                conversation.name == name
                    && conversation.state == ConversationState::Connected
            })
            .map(|conversation| conversation.id)
    }

    fn is_on_trip(&self) -> bool {
        self.conversation("Trip").is_some_and(|group| {
            let members = self.app.group_members(group).unwrap();
            members.len() == 2 && members.iter().all(|member| member.is_connected)
        })
    }

    fn texts(&self, conversation: i64) -> Vec<String> {
        let messages = self.app.messages(conversation, 100).unwrap();
        messages
            .into_iter()
            .filter(|message| message.notice.is_none())
            .map(|message| message.text)
            .collect()
    }

    fn last(&self, conversation: i64) -> StoredMessage {
        self.app.messages(conversation, 1).unwrap().remove(0)
    }

    fn is_delivered(&self, conversation: i64) -> bool {
        let messages = self.app.messages(conversation, 100).unwrap();
        messages.iter().all(|message| {
            matches!(
                message.state,
                MessageState::Delivered | MessageState::Read | MessageState::Received
            )
        })
    }
}

impl Drop for Phone {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

async fn eventually(what: &str, condition: impl Fn() -> bool) {
    let waiting = async {
        while !condition() {
            sleep(Duration::from_millis(5)).await;
        }
    };
    // Only catches hangs: all tests at once keep a small CI runner busy for over a
    // minute.
    let result = timeout(Duration::from_secs(300), waiting).await;
    result.unwrap_or_else(|_| panic!("timed out: {what}"));
}

async fn introduce(first: &Phone, second: &Phone) -> (i64, i64) {
    let second_name = second.app.name().unwrap();
    let first_name = first.app.name().unwrap();
    let invite = first.app.create_invite().unwrap();
    second.app.accept_invite(invite).unwrap();
    eventually("both know each other", || {
        first.conversation(&second_name).is_some()
            && second.conversation(&first_name).is_some()
    })
    .await;
    (
        first.conversation(&second_name).unwrap(),
        second.conversation(&first_name).unwrap(),
    )
}

async fn friends(network: &Arc<Network>) -> (Phone, Phone, i64, i64) {
    let alice = Phone::online("Alice", network);
    let bob = Phone::online("Bob", network);
    let (to_bob, to_alice) = introduce(&alice, &bob).await;
    (alice, bob, to_bob, to_alice)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blocked_bridge_is_replaced_by_the_next_one() {
    let server = Server::start();
    let alice = Phone::new("Alice");
    let bob = Phone::online("Bob", &server.network);

    let bridges = ["blocked".to_owned(), "working".to_owned()];
    alice.app.core.store_bridges(&bridges).unwrap();
    let dialer = ThroughBridge {
        network: server.network.clone(),
        bridge: Mutex::new("blocked".into()),
    };
    alice.app.start_relay(Arc::new(dialer), FAST);

    introduce(&alice, &bob).await;
    assert_eq!(alice.app.core.bridges().unwrap()[0], "working");
}

#[tokio::test(flavor = "multi_thread")]
async fn contacts_exchange_texts_and_files() {
    let server = Server::start();
    let (alice, bob, to_bob, to_alice) = friends(&server.network).await;

    alice.app.send_text(to_bob, "Hello Bob".into()).unwrap();
    bob.app.send_text(to_alice, "Hello Alice".into()).unwrap();
    let file: Vec<u8> = (0..1024 * 1024).map(|_| rand::random()).collect();
    bob.app
        .send_file(
            to_alice,
            "photo.jpg".into(),
            "image/jpeg".into(),
            file.clone(),
        )
        .unwrap();

    eventually("everything is delivered", || {
        alice.is_delivered(to_bob)
            && bob.is_delivered(to_alice)
            && alice.texts(to_bob).len() == 3
            && bob.texts(to_alice).len() == 3
    })
    .await;
    assert!(bob.texts(to_alice).contains(&"Hello Bob".into()));
    eventually("no receipt is answered with another", || {
        alice.is_settled() && bob.is_settled()
    })
    .await;

    let received = alice.app.messages(to_bob, 100).unwrap();
    let received = received
        .iter()
        .find(|message| message.mime.is_some())
        .unwrap();
    assert_eq!(alice.app.file(received.id).unwrap(), file);
    assert_eq!(
        alice.app.safety_number(to_bob).unwrap(),
        bob.app.safety_number(to_alice).unwrap(),
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn texts_overtake_a_large_file() {
    let server = Server::start();
    let pace = Pace {
        receive: Duration::from_millis(100),
        bulk: Duration::from_millis(130),
        ..FAST
    };
    let (alice, bob) = (Phone::new("Alice"), Phone::new("Bob"));
    alice.app.start_relay(server.network.clone(), pace);
    bob.app.start_relay(server.network.clone(), pace);
    let (to_bob, to_alice) = introduce(&alice, &bob).await;

    alice.send_large_file(to_bob, 300 * 1024);
    eventually("a part of the file arrives", || {
        count(&bob, "SELECT count(*) FROM fragments") >= 10
    })
    .await;

    alice.app.send_text(to_bob, "Hello".into()).unwrap();
    eventually("the text arrives", || {
        bob.texts(to_alice).contains(&"Hello".into())
    })
    .await;
    assert_eq!(bob.texts(to_alice), ["Hello"]);
    let arrived = count(&bob, "SELECT count(*) FROM fragments");
    assert!(
        arrived < 20,
        "the text waited behind {arrived} parts of the file"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn files_survive_a_lively_chat() {
    const TURNS: usize = 8;
    let server = Server::start();
    let slow_files = Pace {
        bulk: Duration::from_millis(300),
        ..FAST
    };
    let (alice, bob) = (Phone::new("Alice"), Phone::online("Bob", &server.network));
    let relay = alice.app.start_relay(server.network.clone(), slow_files);
    let (to_bob, to_alice) = introduce(&alice, &bob).await;

    alice.send_large_file(to_bob, 300 * 1024);
    for turn in 0..TURNS {
        let (question, answer) = (format!("Question {turn}"), format!("Answer {turn}"));
        alice.app.send_text(to_bob, question.clone()).unwrap();
        eventually("the question arrives", || {
            bob.texts(to_alice).contains(&question)
        })
        .await;
        bob.app.send_text(to_alice, answer.clone()).unwrap();
        eventually("the answer arrives", || {
            alice.texts(to_bob).contains(&answer)
        })
        .await;
    }
    assert!(!bob.texts(to_alice).contains(&"large.bin".into()));

    relay.abort();
    alice.connect(&server.network);
    eventually("the file arrives", || {
        bob.texts(to_alice).contains(&"large.bin".into())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_survive_a_server_that_forgets_everything() {
    let server = Server::start();
    let alice = Phone::online("Alice", &server.network);
    let bob = Phone::new("Bob");
    let bob_online = bob.connect(&server.network);
    let (to_bob, to_alice) = introduce(&alice, &bob).await;

    bob_online.abort();
    alice
        .app
        .send_text(to_bob, "Are you there?".into())
        .unwrap();
    eventually("the server has the message", || {
        let messages = alice.app.messages(to_bob, 100).unwrap();
        messages[0].state == MessageState::Sent
    })
    .await;

    let address = server.stop();
    sleep(Duration::from_millis(200)).await;
    let server = Server::start_at(&address);
    bob.connect(&server.network);
    eventually("the message arrives", || {
        bob.texts(to_alice) == ["Are you there?"] && alice.is_delivered(to_bob)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn groups_connect_members_who_never_met() {
    let server = Server::start();
    let trip = trip(&server.network).await;
    assert_eq!(trip.bob.conversation("Carol"), None);

    trip.bob.app.send_text(trip.bobs, "Hi all".into()).unwrap();
    eventually("the message reaches everybody", || {
        trip.alice.texts(trip.alices) == ["Hi all"]
            && trip.carol.texts(trip.carols) == ["Hi all"]
    })
    .await;

    let to_bob = trip.alice.contact_with(&trip.bob).id;
    trip.alice
        .app
        .remove_from_group(trip.alices, to_bob)
        .unwrap();
    eventually("bob is removed", || {
        trip.bob.app.group_members(trip.bobs).unwrap().is_empty()
            && trip.carol.app.group_members(trip.carols).unwrap().len() == 1
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn invites_work_once() {
    let server = Server::start();
    let alice = Phone::online("Alice", &server.network);
    let bob = Phone::online("Bob", &server.network);
    let mallory = Phone::online("Mallory", &server.network);

    let invite = alice.app.create_invite().unwrap();
    let to_bob = alice.app.conversations().unwrap()[0].id;
    let shown_again = alice.app.unopened_invite(to_bob).unwrap();
    assert_eq!(shown_again.as_ref(), Some(&invite));

    bob.app.accept_invite(invite.clone()).unwrap();
    let to_alice = bob.app.conversations().unwrap()[0].id;
    assert_eq!(bob.app.unopened_invite(to_alice).unwrap(), None);
    eventually("bob joined", || alice.conversation("Bob").is_some()).await;
    assert_eq!(alice.app.unopened_invite(to_bob).unwrap(), None);
    sleep(Duration::from_millis(200)).await;
    mallory.app.accept_invite(invite).unwrap();
    sleep(Duration::from_millis(300)).await;
    assert_eq!(mallory.conversation("Alice"), None);
    assert_eq!(alice.conversation("Mallory"), None);

    assert!(alice.app.accept_invite("broken".into()).is_err());
}

#[test]
fn the_database_is_encrypted() {
    let phone = Phone::new("Findable name");
    let bytes = std::fs::read(phone.directory.join("latchat.db")).unwrap();
    assert!(!bytes.starts_with(b"SQLite format 3"));

    let opened = Latchat::open(
        phone.directory.to_string_lossy().into(),
        String::new(),
        vec![8; 32],
        Arc::new(Recorder::default()),
    );
    assert!(opened.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn phones_talk_without_any_server() {
    let network = Arc::new(Network::default());
    let alice = Phone::online("Alice", &network);
    let bob = Phone::online("Bob", &network);
    alice.use_only_hidden_service();
    bob.use_only_hidden_service();

    let (to_bob, to_alice) = introduce(&alice, &bob).await;
    alice.app.send_text(to_bob, "Just us".into()).unwrap();
    bob.app.send_text(to_alice, "Nobody else".into()).unwrap();
    eventually("both messages arrive", || {
        alice.is_delivered(to_bob)
            && bob.is_delivered(to_alice)
            && alice.texts(to_bob).len() == 2
            && bob.texts(to_alice).len() == 2
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_offline_contact_does_not_hold_up_the_others() {
    let server = Server::start();
    let network = &server.network;
    let alice = Phone::online("Alice", network);
    let bob = Phone::online("Bob", network);
    let carol = Phone::new("Carol");
    let carol_online = carol.connect(network);
    carol.use_only_hidden_service();
    let (to_bob, _) = introduce(&alice, &bob).await;
    let (to_carol, _) = introduce(&alice, &carol).await;

    carol_online.abort();
    alice.send_large_file(to_carol, 1024 * 1024);
    alice.app.send_text(to_bob, "Still here".into()).unwrap();
    eventually("Bob gets his message", || alice.is_delivered(to_bob)).await;
    assert!(!alice.is_delivered(to_carol));
}

#[tokio::test(flavor = "multi_thread")]
async fn contacts_follow_to_another_server() {
    let old = Server::start();
    let new = Server::start();
    let custom = tor::address_of(&[1; 32]);
    let network = &old.network;
    network.add(&custom, new.address);
    let (alice, bob, to_bob, to_alice) = friends(network).await;

    for phone in [&alice, &bob] {
        phone.app.add_server(custom.to_uppercase()).unwrap();
        phone.app.remove_mailbox(DEFAULT_SERVER.into()).unwrap();
        assert_eq!(phone.servers(), std::slice::from_ref(&custom));
    }
    eventually("both moved", || {
        [&alice, &bob].iter().all(|phone| {
            let contacts = phone.app.read(database::contacts);
            contacts.unwrap()[0].writes_to == custom
        })
    })
    .await;

    old.stop();
    alice.app.send_text(to_bob, "Moved".into()).unwrap();
    eventually("the message arrives", || bob.texts(to_alice) == ["Moved"]).await;

    let last = alice.app.remove_mailbox(custom);
    assert!(matches!(last, Err(Error::LastMailbox)));
    assert!(alice.app.add_server("example.com".into()).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn all_devices_of_two_people_share_their_conversation() {
    let server = Server::start();
    let network = &server.network;
    let (alice, bob, to_bob, to_alice) = friends(network).await;
    let alices_tablet = alice.link(network).await;
    let bobs_tablet = bob.link(network).await;

    eventually("every device knows every other", || {
        let phones = [&alice, &alices_tablet, &bob, &bobs_tablet];
        phones.iter().all(|phone| phone.contact_devices() == 2)
    })
    .await;
    sleep(Duration::from_millis(500)).await;
    let channels = alice.app.read(database::contacts);
    assert!(channels.unwrap().len() < 8);

    let tablet_to_bob = alices_tablet.conversation("Bob").unwrap();
    let tablet_to_alice = bobs_tablet.conversation("Alice").unwrap();
    alices_tablet
        .app
        .send_text(tablet_to_bob, "From my tablet".into())
        .unwrap();
    eventually("all four devices show the message", || {
        alice.texts(to_bob) == ["From my tablet"]
            && alices_tablet.texts(tablet_to_bob) == ["From my tablet"]
            && bob.texts(to_alice) == ["From my tablet"]
            && bobs_tablet.texts(tablet_to_alice) == ["From my tablet"]
    })
    .await;
    assert_ne!(alice.states(to_bob), [MessageState::Received]);
    assert_eq!(bob.states(to_alice), [MessageState::Received]);

    bobs_tablet.app.mark_read(tablet_to_alice).unwrap();
    eventually("the other phone of bob has no unread message", || {
        bob.app.conversations().unwrap()[0].unread == 0
    })
    .await;

    let linked = alices_tablet.app.create_device_invite();
    assert!(matches!(linked, Err(Error::NotPrimary)));

    let number = alice.app.safety_number(to_bob).unwrap();
    for (phone, conversation) in [
        (&alices_tablet, tablet_to_bob),
        (&bob, to_alice),
        (&bobs_tablet, tablet_to_alice),
    ] {
        assert_eq!(phone.app.safety_number(conversation).unwrap(), number);
    }
}

fn introduction(name: &str, identity: Vec<u8>, standing: Standing) -> Introduction {
    Introduction {
        name: name.into(),
        identity,
        secret: [1; 32],
        server: DEFAULT_SERVER.into(),
        standing,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn one_of_two_devices_that_invite_each_other_gives_in() {
    let server = Server::start();
    let (alice, bob, _, _) = friends(&server.network).await;
    let bobs_tablet = Phone::new("Bob");
    let identity = bobs_tablet.identity();
    let endorsement = bobs_tablet
        .app
        .read(|connection| crate::signal::endorse(connection, &bob.identity()))
        .unwrap();
    let standing = Standing {
        is_primary: false,
        endorsement: Some(endorsement),
    };
    let introduced = introduction("Bob", identity.clone(), standing);

    // A second device may introduce a device that is known already.
    let sender = Contact {
        is_primary: false,
        ..alice.contact_with(&bob)
    };
    let entries = alice.app.core.database.transact(|connection| {
        let invited = NewContact {
            conversation: sender.conversation,
            name: "Bob",
            side: Side::Inviter,
            secret: Secret([2; 32]),
            server: DEFAULT_SERVER,
            identity: Some(&identity),
            is_synced: true,
            is_primary: false,
        };
        database::create_contact(connection, &invited)?;
        crate::devices::join_device(connection, &sender, &introduced)?;
        crate::devices::join_device(connection, &sender, &introduced)?;
        let known = database::all_devices(connection, sender.conversation)?;
        let is_tablet = |known: &&Contact| known.identity.as_ref() == Some(&identity);
        Ok(known.iter().filter(is_tablet).count())
    });
    let expected = if alice.identity() < identity { 2 } else { 1 };
    assert_eq!(entries.unwrap(), expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_of_two_devices_that_wait_for_each_other_sends_the_invite() {
    let server = Server::start();
    let (alice, _bob, to_bob, _) = friends(&server.network).await;
    let alices_tablet = alice.link(&server.network).await;
    let bobs_tablet = Phone::new("Bob");
    let identity = bobs_tablet.identity();
    let introduced = introduction("Bob", identity.clone(), Standing::default());

    let own_device = alice.contact_with(&alices_tablet);
    let states = alice.app.core.database.transact(|connection| {
        let joined = NewContact {
            conversation: Some(to_bob),
            name: "Bob",
            side: Side::Joiner,
            secret: Secret([2; 32]),
            server: DEFAULT_SERVER,
            identity: Some(&identity),
            is_synced: false,
            is_primary: false,
        };
        database::create_contact(connection, &joined)?;
        let shared = database::shared_conversation(connection, to_bob)?;
        crate::devices::invite_contact(
            connection,
            &own_device,
            Some(&shared),
            &introduced,
        )?;
        let known = database::all_devices(connection, Some(to_bob))?;
        let is_tablet = |known: &Contact| known.identity.as_ref() == Some(&identity);
        let tablets = known.into_iter().filter(is_tablet);
        Ok(tablets.map(|tablet| tablet.state).collect::<Vec<_>>())
    });
    let expected: &[ContactState] = if alice.identity() < identity {
        &[ContactState::Joining]
    } else {
        &[ContactState::Joining, ContactState::Invited]
    };
    assert!(states.unwrap() == expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn every_channel_of_a_first_device_counts_as_the_first_device() {
    let server = Server::start();
    let (alice, bob, _, _) = friends(&server.network).await;
    let first_channel = alice.contact_with(&bob);
    assert!(first_channel.is_primary);

    let mallory = Phone::new("Mallory");
    for (identity, expected) in [(bob.identity(), true), (mallory.identity(), false)] {
        let mut channel = Contact {
            identity: Some(identity),
            is_primary: false,
            ..first_channel.clone()
        };
        let standing = Standing {
            is_primary: true,
            endorsement: None,
        };
        let accepted = alice.app.read(|connection| {
            crate::devices::accept_standing(connection, &mut channel, standing)
        });
        accepted.unwrap();
        assert_eq!(channel.is_primary, expected);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_device_removes_another_that_started_the_chat() {
    let server = Server::start();
    let network = &server.network;
    let (alice, bob) = (
        Phone::online("Alice", network),
        Phone::online("Bob", network),
    );
    let alices_tablet = alice.link(network).await;
    let bobs_tablet = bob.link(network).await;
    introduce(&alices_tablet, &bobs_tablet).await;
    eventually("every device knows every other", || {
        let phones = [&alice, &alices_tablet, &bob, &bobs_tablet];
        phones.iter().all(|phone| phone.contact_devices() == 2)
    })
    .await;

    let device = alice.app.devices().unwrap()[0].id;
    alice.app.remove_device(device).unwrap();
    eventually("both devices of bob forget the tablet", || {
        bob.contact_devices() == 1 && bobs_tablet.contact_devices() == 1
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_device_loses_everything() {
    let server = Server::start();
    let network = &server.network;
    let (alice, bob, _, to_alice) = friends(network).await;
    let tablet = alice.link(network).await;
    eventually("bob knows the tablet", || {
        bob.contact_devices() == 2 && tablet.conversation("Bob").is_some()
    })
    .await;

    let device = alice.app.devices().unwrap()[0].id;
    alice.app.remove_device(device).unwrap();
    eventually("the tablet is empty and forgotten", || {
        tablet.app.conversations().unwrap().is_empty() && bob.contact_devices() == 1
    })
    .await;
    let notices: Vec<Notice> = bob
        .app
        .messages(to_alice, 100)
        .unwrap()
        .into_iter()
        .filter_map(|message| message.notice)
        .collect();
    assert_eq!(notices, [Notice::DeviceAdded, Notice::DeviceRemoved]);
}

#[tokio::test(flavor = "multi_thread")]
async fn contacts_who_connect_late_hear_of_removed_devices() {
    let server = Server::start();
    let (alice, bob, _, _) = friends(&server.network).await;
    let tablet = alice.link(&server.network).await;
    eventually("bob knows the tablet", || bob.contact_devices() == 2).await;

    let bobs_channel = alice.contact_with(&bob).id;
    let set_state = |state: &str| {
        let statement =
            format!("UPDATE contacts SET state = '{state}' WHERE id = {bobs_channel}");
        run_sql(&alice, &statement);
    };
    set_state("invited");
    let device = alice.contact_with(&tablet).id;
    alice.app.remove_device(device).unwrap();
    assert_eq!(bob.contact_devices(), 2);

    set_state("connected");
    alice
        .app
        .change(|connection| crate::devices::connected(connection, bobs_channel))
        .unwrap();
    eventually("bob forgets the tablet", || bob.contact_devices() == 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_linked_long_ago_is_still_told_to_erase_itself() {
    let server = Server::start();
    let alice = Phone::online("Alice", &server.network);
    let tablet = alice.link(&server.network).await;
    let device = alice.contact_with(&tablet).id;

    let waiting = alice.app.core.database.transact(|connection| {
        connection.execute("UPDATE contacts SET created_at = 1", [])?;
        crate::devices::remove(connection, device)?;
        database::forget_expired(connection)?;
        let statement = "SELECT count(*) FROM outbox WHERE contact = ?";
        let count: i64 = connection.query_row(statement, [device], |row| row.get(0))?;
        Ok(count)
    });
    assert!(waiting.unwrap() > 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn groups_include_every_device_of_a_member() {
    let server = Server::start();
    let network = &server.network;
    let (alice, bob, to_bob, _) = friends(network).await;
    let carol = Phone::online("Carol", network);
    let (to_carol, _) = introduce(&alice, &carol).await;
    let group = alice
        .app
        .create_group("Trip".into(), vec![to_bob, to_carol])
        .unwrap();
    eventually("the group is known", || {
        bob.conversation("Trip").is_some() && carol.conversation("Trip").is_some()
    })
    .await;

    let tablet = bob.link(network).await;
    let carols_group = carol.conversation("Trip").unwrap();
    eventually("the tablet joins the group", || {
        let is_complete = |phone: &Phone| {
            phone.conversation("Trip").is_some_and(|id| {
                let members = phone
                    .app
                    .read(|connection| groups::connected_members(connection, id));
                members.unwrap().len() == 3
            })
        };
        is_complete(&tablet) && is_complete(&carol)
    })
    .await;
    assert_eq!(carol.app.group_members(carols_group).unwrap().len(), 2);

    let tablets_group = tablet.conversation("Trip").unwrap();
    tablet.app.send_text(tablets_group, "Hi".into()).unwrap();
    let bobs_group = bob.conversation("Trip").unwrap();
    eventually("everybody gets the message once", || {
        alice.texts(group) == ["Hi"]
            && carol.texts(carols_group) == ["Hi"]
            && bob.texts(bobs_group) == ["Hi"]
    })
    .await;
    assert_ne!(bob.states(bobs_group), [MessageState::Received]);
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_disappear_on_both_sides() {
    let server = Server::start();
    let (alice, bob, to_bob, to_alice) = friends(&server.network).await;

    alice.app.set_timer(to_bob, 30).unwrap();
    alice.app.send_text(to_bob, "Burn this".into()).unwrap();
    eventually("the message arrives", || !bob.texts(to_alice).is_empty()).await;
    assert_eq!(bob.app.conversations().unwrap()[0].timer, 30);

    let pass_time = "UPDATE messages SET expires_at = expires_at - 30000";
    run_sql(&alice, pass_time);
    run_sql(&bob, pass_time);
    assert!(alice.texts(to_bob).is_empty());
    assert_eq!(bob.texts(to_alice), ["Burn this"]);

    bob.app.mark_read(to_alice).unwrap();
    run_sql(&bob, pass_time);
    assert!(bob.texts(to_alice).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn receipts_follow_the_settings() {
    let server = Server::start();
    let (alice, bob, to_bob, to_alice) = friends(&server.network).await;

    alice.app.send_text(to_bob, "One".into()).unwrap();
    eventually("the message arrives", || bob.texts(to_alice).len() == 1).await;
    bob.app.mark_read(to_alice).unwrap();
    eventually("alice sees that it is read", || {
        alice.states(to_bob) == [MessageState::Read]
    })
    .await;

    let settings = Settings {
        sends_read_receipts: false,
        confirms_delivery: false,
        ..Settings::default()
    };
    bob.app.change_settings(settings).unwrap();
    alice.app.send_text(to_bob, "Two".into()).unwrap();
    eventually("the message arrives", || bob.texts(to_alice).len() == 2).await;
    bob.app.mark_read(to_alice).unwrap();
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        alice.states(to_bob),
        [MessageState::Read, MessageState::Sent]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn lockdown_ignores_groups_of_unverified_contacts() {
    let server = Server::start();
    let (alice, bob, to_bob, to_alice) = friends(&server.network).await;
    let settings = Settings {
        lockdown: true,
        ..Settings::default()
    };
    bob.app.change_settings(settings).unwrap();
    assert!(!bob.app.settings().unwrap().sends_read_receipts);

    alice.app.create_group("Spam".into(), vec![to_bob]).unwrap();
    alice.app.send_text(to_bob, "Hello".into()).unwrap();
    eventually("the text arrives", || !bob.texts(to_alice).is_empty()).await;
    assert_eq!(bob.conversation("Spam"), None);

    let stranger = bob.app.public_key().unwrap();
    assert!(!bob.app.verify_key(to_alice, stranger.clone()).unwrap());
    let key = alice.app.public_key().unwrap();
    let both = format!("{key}{stranger}");
    assert!(!bob.app.verify_key(to_alice, both).unwrap());
    assert!(!bob.app.verify_number(to_alice, "12345".into()).unwrap());
    assert!(bob.app.verify_key(to_alice, key).unwrap());
    alice
        .app
        .create_group("Friends".into(), vec![to_bob])
        .unwrap();
    eventually("the group is accepted", || {
        bob.conversation("Friends").is_some()
    })
    .await;
}

#[test]
fn only_empty_apps_become_devices() {
    let alice = Phone::new("Alice");
    let mallory = Phone::new("Mallory");
    let device_invite = mallory.app.create_device_invite().unwrap();
    assert!(alice.app.accept_invite(device_invite.clone()).is_err());

    alice.app.create_invite().unwrap();
    let linked = alice.app.link_to(device_invite, "Phone".into());
    assert!(matches!(linked, Err(Error::NotEmpty)));
}

#[tokio::test(flavor = "multi_thread")]
async fn calls_carry_sound_in_both_directions() {
    let server = Server::start();
    let (alice, bob, to_bob, _) = friends(&server.network).await;

    alice.ring(&bob, to_bob).await;
    bob.app.accept_call().await.unwrap();
    eventually("both are connected", || {
        [&alice, &bob]
            .iter()
            .all(|phone| phone.call_state() == Some(CallState::Connected))
    })
    .await;

    for (speaker, hearer) in [(&alice, &bob), (&bob, &alice)] {
        speaker.app.send_media(Media {
            kind: MediaKind::Audio,
            bytes: vec![1, 2, 3],
        });
        eventually("the sound arrives", || {
            let media = hearer.recorder.media.lock().unwrap();
            media.iter().any(|media| media.bytes == [1, 2, 3])
        })
        .await;
    }

    alice.app.end_call();
    eventually("the call ends", || bob.call_state().is_none()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_declined_call_ends_for_the_caller() {
    let server = Server::start();
    let (alice, bob, to_bob, _) = friends(&server.network).await;

    alice.ring(&bob, to_bob).await;
    bob.app.end_call();
    eventually("Alice stops ringing", || alice.call_state().is_none()).await;
}

fn text_to(conversation: Option<Identifier>, text: &str) -> Content {
    Content::Text {
        conversation,
        text: text.into(),
        file: None,
        poll: None,
        reply_to: None,
        is_forwarded: false,
        timer: 0,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn who_reads_an_invite_cannot_pose_as_its_sender() {
    let server = Server::start();
    let mallory = Phone::online("Mallory", &server.network);
    let bob = Phone::online("Bob", &server.network);

    let invite = mallory.app.create_invite().unwrap();
    let mut forged = Invite::parse(&invite).unwrap();
    forged.identity = Phone::new("Alice").identity();
    let forged = forged.encode().unwrap();
    bob.app.accept_invite(forged).unwrap();
    sleep(Duration::from_millis(300)).await;
    assert_eq!(bob.conversation("Mallory"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_messages_do_not_stop_the_next_ones() {
    let server = Server::start();
    let (alice, bob, to_bob, to_alice) = friends(&server.network).await;

    let invalid = [
        Content::Group {
            group: [1; 16],
            name: "Twice".into(),
            timer: 0,
            members: vec![bob.member(), alice.member(), alice.member()],
        },
        Content::Moved {
            server: "example.com".into(),
        },
        text_to(None, &"x".repeat(MAX_TEXT_SIZE + 1)),
        text_to(Some([2; 16]), "To nobody"),
    ];
    for content in invalid {
        alice.app.core.tell(to_bob, &content).unwrap();
    }
    alice.app.send_text(to_bob, "Still here".into()).unwrap();
    eventually("the valid text arrives", || {
        bob.texts(to_alice) == ["Still here"] && alice.is_settled()
    })
    .await;
    assert_eq!(bob.conversation("Twice"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn texts_wait_until_their_group_is_announced() {
    let server = Server::start();
    let (alice, bob, to_bob, _) = friends(&server.network).await;

    let group = [1; 16];
    let early = text_to(Some(group), "Early");
    alice.app.core.tell(to_bob, &early).unwrap();
    eventually("the text arrives", || alice.is_settled()).await;
    let announcement = Content::Group {
        group,
        name: "Trip".into(),
        timer: 0,
        members: vec![alice.member(), bob.member()],
    };
    alice.app.core.tell(to_bob, &announcement).unwrap();
    eventually("the text is shown", || {
        bob.conversation("Trip")
            .is_some_and(|trip| bob.texts(trip) == ["Early"])
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn texts_wait_until_their_sender_is_announced() {
    let server = Server::start();
    let (alice, bob, to_bob, _) = friends(&server.network).await;
    let carol = Phone::online("Carol", &server.network);
    let (carol_to_bob, _) = introduce(&carol, &bob).await;

    let group = [1; 16];
    let announce = |members: Vec<Member>| {
        let announcement = Content::Group {
            group,
            name: "Trip".into(),
            timer: 0,
            members,
        };
        alice.app.core.tell(to_bob, &announcement).unwrap();
    };
    let members = vec![alice.member(), bob.member()];
    announce(members.clone());
    eventually("the group is known", || bob.conversation("Trip").is_some()).await;
    let trip = bob.conversation("Trip").unwrap();

    let early = text_to(Some(group), "Early");
    carol.app.core.tell(carol_to_bob, &early).unwrap();
    eventually("the text arrives", || carol.is_settled()).await;
    assert!(bob.texts(trip).is_empty());

    announce([members, vec![carol.member()]].concat());
    eventually("the text is shown", || bob.texts(trip) == ["Early"]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn groups_announced_before_the_connection_are_kept() {
    let server = Server::start();
    let (alice, bob, to_bob, _) = friends(&server.network).await;
    let announce = |group: Identifier, name: &str| {
        let announcement = Content::Group {
            group,
            name: name.into(),
            timer: 0,
            members: vec![alice.member(), bob.member()],
        };
        alice.app.core.tell(to_bob, &announcement).unwrap();
    };

    eventually("nothing waits", || alice.is_settled() && bob.is_settled()).await;
    run_sql(&bob, "UPDATE contacts SET state = 'invited'");
    announce([1; 16], "Early");
    let waiting = "SELECT count(*) FROM early_messages";
    eventually("the group waits", || count(&bob, waiting) == 1).await;

    run_sql(&bob, "UPDATE contacts SET state = 'connected'");
    announce([2; 16], "Late");
    eventually("both groups are known", || {
        bob.conversation("Early").is_some() && bob.conversation("Late").is_some()
    })
    .await;
    assert_eq!(count(&bob, waiting), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn strangers_in_a_group_reach_only_the_group() {
    let server = Server::start();
    let Trip {
        alice,
        bob,
        carol,
        alices,
        carols,
        ..
    } = trip(&server.network).await;

    let direct = bob.contact_with(&carol).conversation.unwrap();
    let offer = CallOffer {
        call: [3; 16],
        onion: DEFAULT_SERVER.into(),
        certificate: Vec::new(),
        token: [0; 32],
        video: false,
    };
    bob.app.core.tell(direct, &text_to(None, "Direct")).unwrap();
    bob.app.core.tell(direct, &Content::Call(offer)).unwrap();

    let shared = alice.group_identifier(alices);
    for (phone, text) in [(&bob, "From Bob"), (&alice, "From Alice")] {
        let to_carol = phone.contact_with(&carol).id;
        let send = |connection: &rusqlite::Connection| {
            let content = text_to(Some(shared), text);
            outbox::send_as(connection, to_carol, [9; 16], content)
        };
        phone.app.read(send).unwrap();
    }

    eventually("texts with the same identifier both arrive", || {
        let texts = carol.texts(carols);
        texts.len() == 2 && texts.contains(&"From Bob".into())
    })
    .await;
    eventually("everything of Bob is received", || bob.is_settled()).await;
    assert_eq!(carol.call_state(), None);
    let conversations = carol.app.conversations().unwrap();
    assert!(conversations.iter().all(|shown| shown.name != "Bob"));
}

#[tokio::test(flavor = "multi_thread")]
async fn mailbox_secrets_are_renewed() {
    let server = Server::start();
    let (alice, bob, to_bob, to_alice) = friends(&server.network).await;
    eventually("nothing waits", || alice.is_settled() && bob.is_settled()).await;

    let before = alice.contact_with(&bob).secret;
    run_sql(&alice, "UPDATE contacts SET renewed_at = 0");
    alice.app.core.clean(true).unwrap();
    eventually("both use the new secret", || {
        let secret = alice.contact_with(&bob).secret;
        secret != before && bob.contact_with(&alice).secret == secret
    })
    .await;

    alice.app.send_text(to_bob, "One".into()).unwrap();
    bob.app.send_text(to_alice, "Two".into()).unwrap();
    eventually("texts still arrive", || {
        alice.texts(to_bob).len() == 2 && bob.texts(to_alice).len() == 2
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn members_with_the_same_name_look_different() {
    let server = Server::start();
    let (alice, bob, to_bob, _) = friends(&server.network).await;
    let imitator = Phone::online("Bob", &server.network);
    let invite = alice.app.create_invite().unwrap();
    imitator.app.accept_invite(invite).unwrap();
    eventually("both are known", || {
        let conversations = alice.app.conversations().unwrap();
        conversations.len() == 2 && conversations.iter().all(|shown| shown.name == "Bob")
    })
    .await;
    let conversations = alice.app.conversations().unwrap();
    let to_imitator = conversations.iter().find(|shown| shown.id != to_bob);
    let trip = vec![to_bob, to_imitator.unwrap().id];
    let group = alice.app.create_group("Trip".into(), trip).unwrap();

    for phone in [&bob, &imitator] {
        eventually("the group is known", || {
            phone.conversation("Trip").is_some()
        })
        .await;
        let id = phone.conversation("Trip").unwrap();
        phone.app.send_text(id, "It is me".into()).unwrap();
    }
    eventually("both texts arrive", || alice.texts(group).len() == 2).await;
    let messages = alice.app.messages(group, 100).unwrap();
    let mut names: Vec<_> = messages
        .iter()
        .map(|message| message.sender.clone().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["Bob", "Bob (2)"]);
    assert_ne!(messages[0].author, messages[1].author);
}

fn run_sql(phone: &Phone, statement: &str) {
    phone
        .app
        .read(|connection| Ok(connection.execute(statement, [])?))
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_device_cannot_add_devices_to_the_account() {
    let server = Server::start();
    let alice = Phone::online("Alice", &server.network);
    let tablet = alice.link(&server.network).await;
    let mallory = Phone::new("Mallory");

    let standing = Standing {
        is_primary: true,
        endorsement: None,
    };
    let planted = Content::InviteContact {
        conversation: None,
        contact: introduction("Alice", mallory.identity(), standing),
    };
    let renamed = Content::Account {
        name: "Mallory".into(),
        standing: Standing::default(),
    };
    for content in [planted, renamed] {
        tablet.send_to(&alice, content);
    }
    eventually("the messages arrive", || tablet.is_settled()).await;
    let devices = alice
        .app
        .read(|connection| database::all_devices(connection, None));
    assert_eq!(devices.unwrap().len(), 1);
    assert_eq!(alice.app.name().unwrap(), "Alice");
}

#[tokio::test(flavor = "multi_thread")]
async fn introductions_of_a_second_device_are_checked() {
    let server = Server::start();
    let (alice, bob, to_bob, _) = friends(&server.network).await;
    let tablet = alice.link(&server.network).await;
    let conversation = alice
        .app
        .read(|connection| database::shared_conversation(connection, to_bob))
        .unwrap();

    let introduce = |identity: Vec<u8>, server: &str| {
        let introduced = Content::InviteContact {
            conversation: Some(conversation.clone()),
            contact: Introduction {
                server: server.into(),
                ..introduction("Bob", identity, Standing::default())
            },
        };
        tablet.send_to(&alice, introduced);
    };
    let entries = format!("SELECT count(*) FROM contacts WHERE conversation = {to_bob}");
    let known = || count(&alice, &entries);
    eventually("the tablet is introduced", || {
        tablet.contact_devices() == 1 && bob.contact_devices() == 2 && tablet.is_settled()
    })
    .await;
    let before = known();

    let group = alice.app.create_group("Trip".into(), vec![to_bob]).unwrap();
    let shared = alice
        .app
        .read(|connection| database::shared_conversation(connection, group))
        .unwrap();
    let into_group = Content::InviteContact {
        conversation: Some(shared),
        contact: introduction("Bob", vec![5; 33], Standing::default()),
    };
    tablet.send_to(&alice, into_group);
    introduce(vec![5; 33], "example.com");
    introduce(vec![5; 1000], DEFAULT_SERVER);
    eventually("the messages arrive", || tablet.is_settled()).await;
    assert_eq!(known(), before);
    let strangers = format!("SELECT count(*) FROM contacts WHERE conversation = {group}");
    assert_eq!(count(&alice, &strangers), 0);

    for number in 0..12 {
        introduce([vec![5; 32], vec![number]].concat(), DEFAULT_SERVER);
    }
    eventually("the messages arrive", || tablet.is_settled()).await;
    assert_eq!(known(), 10);
}

#[tokio::test(flavor = "multi_thread")]
async fn members_who_connect_after_the_group_arrived_can_write_there() {
    let server = Server::start();
    let trip = trip(&server.network).await;
    let carols_channel = trip.bob.contact_with(&trip.carol).id;
    let set_state = |state: &str| {
        let statement =
            format!("UPDATE contacts SET state = '{state}' WHERE id = {carols_channel}");
        run_sql(&trip.bob, &statement);
    };
    set_state("joining");
    run_sql(
        &trip.bob,
        "UPDATE members SET contact = NULL WHERE name = 'Carol'",
    );
    assert!(!trip.bob.is_on_trip());

    set_state("connected");
    trip.bob
        .app
        .change(|connection| crate::devices::connected(connection, carols_channel))
        .unwrap();
    assert!(trip.bob.is_on_trip());
    trip.carol
        .app
        .send_text(trip.carols, "Hello".into())
        .unwrap();
    eventually("Bob reads it", || trip.bob.texts(trip.bobs) == ["Hello"]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn deleted_contacts_cannot_return_with_a_group() {
    let server = Server::start();
    let (alice, bob, to_bob, to_alice) = friends(&server.network).await;
    alice.app.create_group("Old".into(), vec![to_bob]).unwrap();
    eventually("the group is known", || bob.conversation("Old").is_some()).await;
    bob.app.delete_conversation(to_alice).unwrap();

    alice.app.create_group("New".into(), vec![to_bob]).unwrap();
    eventually("the invitation arrives", || alice.is_settled()).await;
    assert_eq!(bob.conversation("New"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_contact_can_only_open_a_few_groups() {
    let server = Server::start();
    let (alice, bob, to_bob, _) = friends(&server.network).await;
    for number in 0..groups::MAX_GROUPS_PER_ADMIN + 3 {
        let name = format!("Spam {number}");
        alice.app.create_group(name, vec![to_bob]).unwrap();
    }
    eventually("everything arrives", || alice.is_settled()).await;
    let shown = bob.app.conversations().unwrap();
    let count = shown.iter().filter(|shown| shown.is_group).count();
    assert_eq!(count as i64, groups::MAX_GROUPS_PER_ADMIN);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_absence_does_not_break_a_contact() {
    let server = Server::start();
    let alice = Phone::online("Alice", &server.network);
    let bob = Phone::new("Bob");
    let bob_online = bob.connect(&server.network);
    let (to_bob, to_alice) = introduce(&alice, &bob).await;
    eventually("nothing waits", || alice.is_settled() && bob.is_settled()).await;

    bob_online.abort();
    run_sql(&alice, "UPDATE contacts SET renewed_at = 0");
    alice.app.core.clean(true).unwrap();
    run_sql(&alice, "UPDATE contacts SET renewed_at = 0");
    run_sql(&alice, "UPDATE outbox SET created_at = 0");
    alice.app.core.clean(true).unwrap();

    bob.connect(&server.network);
    alice.app.send_text(to_bob, "Welcome back".into()).unwrap();
    eventually("the text arrives", || bob.texts(to_alice).len() == 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn contacts_cannot_count_messages_to_others() {
    let server = Server::start();
    let (alice, bob, to_bob, _) = friends(&server.network).await;
    let carol = Phone::online("Carol", &server.network);
    introduce(&alice, &carol).await;

    eventually("nothing waits", || {
        [&alice, &bob, &carol]
            .iter()
            .all(|phone| phone.is_settled())
    })
    .await;
    let before = alice.sequence_to(&carol);
    alice.app.send_text(to_bob, "Secret".into()).unwrap();
    assert_eq!(alice.sequence_to(&carol), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_declined_caller_cannot_ring_again_at_once() {
    let server = Server::start();
    let (alice, bob, to_bob, _) = friends(&server.network).await;

    alice.ring(&bob, to_bob).await;
    bob.app.end_call();
    eventually("Alice stops ringing", || alice.call_state().is_none()).await;

    alice.app.start_call(to_bob, false).await.unwrap();
    eventually("the offer arrives", || alice.is_settled()).await;
    assert_eq!(bob.call_state(), None);
}

#[test]
fn names_are_never_invisible() {
    for hidden in ["\u{3164}", "\u{2800}", "\u{ad}\u{34f}", "\u{e0041}"] {
        assert_eq!(database::clean_name(hidden), "");
    }
}

struct Trip {
    alice: Phone,
    bob: Phone,
    carol: Phone,
    to_carol: i64,
    alices: i64,
    bobs: i64,
    carols: i64,
}

async fn trip(network: &Arc<Network>) -> Trip {
    let (alice, bob, to_bob, _) = friends(network).await;
    let carol = Phone::online("Carol", network);
    let (to_carol, _) = introduce(&alice, &carol).await;
    let members = vec![to_bob, to_carol];
    let alices = alice.app.create_group("Trip".into(), members).unwrap();
    eventually("all members are connected", || {
        [&alice, &bob, &carol]
            .iter()
            .all(|phone| phone.is_on_trip())
    })
    .await;
    Trip {
        bobs: bob.conversation("Trip").unwrap(),
        carols: carol.conversation("Trip").unwrap(),
        alice,
        bob,
        carol,
        to_carol,
        alices,
    }
}

fn count(phone: &Phone, statement: &str) -> i64 {
    let read = |connection: &rusqlite::Connection| {
        Ok(connection.query_row(statement, [], |row| row.get(0))?)
    };
    phone.app.read(read).unwrap()
}

fn warnings(phone: &Phone, group: i64) -> Vec<(String, MemberWarning)> {
    let members = phone.app.group_members(group).unwrap();
    members
        .into_iter()
        .filter_map(|member| Some((member.name, member.warning?)))
        .collect()
}

fn is_group_verified(phone: &Phone, group: i64) -> bool {
    let conversations = phone.app.conversations().unwrap();
    let shown = conversations.iter().find(|shown| shown.id == group);
    shown.unwrap().is_verified
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_has_one_safety_number() {
    let server = Server::start();
    let trip = trip(&server.network).await;
    let number = trip.alice.app.safety_number(trip.alices).unwrap();
    assert_eq!(number.len(), 60);
    for (phone, group) in [(&trip.bob, trip.bobs), (&trip.carol, trip.carols)] {
        assert_eq!(phone.app.safety_number(group).unwrap(), number);
    }

    let bob = &trip.bob;
    assert!(!bob.app.verify_number(trip.bobs, "12345".into()).unwrap());
    assert!(bob.app.verify_number(trip.bobs, number).unwrap());
    assert!(is_group_verified(bob, trip.bobs));
    let members = bob.app.group_members(trip.bobs).unwrap();
    assert!(members.iter().all(|member| member.is_verified));

    let removed = trip.alice.contact_with(&trip.carol).id;
    trip.alice
        .app
        .remove_from_group(trip.alices, removed)
        .unwrap();
    eventually("a changed group has to be compared again", || {
        !is_group_verified(bob, trip.bobs)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn members_notice_when_the_admin_shows_them_different_lists() {
    let server = Server::start();
    let trip = trip(&server.network).await;
    let mut mallory = Phone::new("Mallory").member();
    mallory.name = "carol".into();
    let read = |connection: &rusqlite::Connection| {
        let statement = "SELECT identity, person, name FROM members";
        database::query_all(connection, statement, [], |row| {
            Ok(Member {
                identity: row.get(0)?,
                person: row.get(1)?,
                name: row.get(2)?,
            })
        })
    };
    let mut members = trip.alice.app.read(read).unwrap();
    members.push(trip.alice.member());
    members.push(mallory);
    let forged = Content::Group {
        group: trip.alice.group_identifier(trip.alices),
        name: "Trip".into(),
        timer: 0,
        members,
    };
    trip.alice.app.core.tell(trip.to_carol, &forged).unwrap();
    eventually("Carol gets the forged list", || {
        count(&trip.carol, "SELECT count(*) FROM members") == 3
    })
    .await;
    for phone in [&trip.bob, &trip.carol] {
        run_sql(phone, "UPDATE members SET told_at = NULL");
    }

    let has_seen_difference = |phone: &Phone| {
        let statement = "SELECT count(*) FROM members WHERE differs_since NOT NULL";
        count(phone, statement) > 0
    };
    eventually("Bob and Carol see that their lists differ", || {
        has_seen_difference(&trip.bob) && has_seen_difference(&trip.carol)
    })
    .await;
    assert!(warnings(&trip.bob, trip.bobs).is_empty());

    run_sql(&trip.bob, "UPDATE members SET differs_since = 1");
    let expected = ("Carol".into(), MemberWarning::OtherMembers);
    assert!(warnings(&trip.bob, trip.bobs).contains(&expected));
}

#[tokio::test(flavor = "multi_thread")]
async fn members_with_the_name_of_a_contact_need_the_same_key() {
    let server = Server::start();
    let (alice, bob, to_bob, _) = friends(&server.network).await;
    let mallory = Phone::online("Mallory", &server.network);
    let (_, to_bob_again) = introduce(&bob, &mallory).await;
    let mut imitator = Phone::new("alice").member();
    imitator.name = "ALICE".into();
    let forged = Content::Group {
        group: [1; 16],
        name: "Forged".into(),
        timer: 0,
        members: vec![mallory.member(), bob.member(), imitator],
    };
    mallory.app.core.tell(to_bob_again, &forged).unwrap();
    alice
        .app
        .create_group("Honest".into(), vec![to_bob])
        .unwrap();
    eventually("both groups arrive", || {
        bob.conversation("Forged").is_some() && bob.conversation("Honest").is_some()
    })
    .await;
    let forged = bob.conversation("Forged").unwrap();
    let expected = ("ALICE".into(), MemberWarning::NameOfContact);
    assert_eq!(warnings(&bob, forged), [expected]);
    assert!(warnings(&bob, bob.conversation("Honest").unwrap()).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn strangers_and_hidden_deliveries_get_late_receipts() {
    let server = Server::start();
    let trip = trip(&server.network).await;
    for phone in [&trip.alice, &trip.bob, &trip.carol] {
        eventually("nothing waits", || phone.is_settled()).await;
    }
    let late = Pace {
        late_receipt: Duration::from_secs(60 * 60),
        ..FAST
    };
    trip.carol
        .app
        .network
        .try_lock()
        .unwrap()
        .take()
        .unwrap()
        .relay
        .abort();
    trip.carol.app.start_relay(server.network.clone(), late);

    let waits_for = |phone: &Phone| {
        let id = phone.contact_with(&trip.carol).id;
        // Members also send each other the number of the group at random times.
        let statement = format!(
            "SELECT count(*) FROM outbox WHERE contact = {id}
             AND message IN (SELECT identifier FROM messages)"
        );
        count(phone, &statement)
    };
    let send = |phone: &Phone, group, text: &str| {
        phone.app.send_text(group, text.into()).unwrap();
    };
    send(&trip.alice, trip.alices, "From a contact");
    send(&trip.bob, trip.bobs, "From a stranger");
    eventually("only the contact gets a receipt", || {
        trip.carol.texts(trip.carols).len() == 2 && waits_for(&trip.alice) == 0
    })
    .await;
    sleep(Duration::from_millis(200)).await;
    assert_eq!(waits_for(&trip.bob), 1);

    let hidden = Settings {
        confirms_delivery: false,
        ..Settings::default()
    };
    trip.carol.app.change_settings(hidden).unwrap();
    send(&trip.alice, trip.alices, "Are you there?");
    eventually("the text arrives", || {
        trip.carol.texts(trip.carols).len() == 3
    })
    .await;
    sleep(Duration::from_millis(200)).await;
    assert_eq!(waits_for(&trip.alice), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn members_react_and_vote() {
    let server = Server::start();
    let trip = trip(&server.network).await;
    let options = vec!["Sea".into(), " ".into(), "Mountains".into()];
    let ask = |group, options| {
        let question = "Where to?".into();
        trip.alice.app.send_poll(group, question, options, false)
    };
    assert!(ask(trip.alices, vec!["Alone".into()]).is_err());
    assert!(ask(trip.to_carol, options.clone()).is_err());
    ask(trip.alices, options).unwrap();
    eventually("the poll arrives", || {
        trip.bob.texts(trip.bobs) == ["Where to?"]
            && trip.carol.texts(trip.carols) == ["Where to?"]
    })
    .await;

    let bob = &trip.bob.app;
    let asked = trip.bob.last(trip.bobs).id;
    assert!(bob.react(asked, Some("Pay me".into())).is_err());
    bob.react(asked, Some("👍".into())).unwrap();
    bob.react(asked, Some("🎉".into())).unwrap();
    bob.vote(asked, vec![0]).unwrap();
    bob.vote(asked, vec![1, 0]).unwrap();
    let carols = trip.carol.last(trip.carols).id;
    trip.carol.app.vote(carols, vec![1]).unwrap();

    eventually("everybody counts the same", || {
        [(&trip.alice, trip.alices), (&trip.carol, trip.carols)]
            .iter()
            .all(|(phone, group)| {
                let message = phone.last(*group);
                let poll = message.poll.unwrap();
                let votes = poll
                    .options
                    .iter()
                    .map(|option| option.voters.len() + usize::from(option.is_chosen));
                let emoji = message.reactions.iter().map(|shown| shown.emoji.as_str());
                votes.eq([0, 2]) && emoji.eq(["🎉"])
            })
    })
    .await;
    bob.react(asked, None).unwrap();
    eventually("the reaction is gone", || {
        trip.alice.last(trip.alices).reactions.is_empty()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn replies_quote_what_the_receiver_knows() {
    let server = Server::start();
    let (alice, bob, to_bob, to_alice) = friends(&server.network).await;

    alice.app.send_text(to_bob, "Coffee?".into()).unwrap();
    eventually("the question arrives", || {
        bob.texts(to_alice) == ["Coffee?"]
    })
    .await;
    bob.app
        .reply(bob.last(to_alice).id, "Gladly".into())
        .unwrap();
    eventually("the reply arrives", || alice.texts(to_bob).len() == 2).await;
    let quote = |sender: Option<&str>, text: Option<&str>| {
        Some(Quote {
            sender: sender.map(str::to_owned),
            text: text.map(str::to_owned),
        })
    };
    assert_eq!(alice.last(to_bob).quote, quote(None, Some("Coffee?")));
    let bobs = bob.last(to_alice).quote;
    assert_eq!(bobs, quote(Some("Alice"), Some("Coffee?")));

    run_sql(&alice, "DELETE FROM messages WHERE text = 'Coffee?'");
    assert_eq!(alice.last(to_bob).quote, quote(None, None));
}

#[test]
fn pinned_chats_come_first() {
    let phone = Phone::new("Alice");
    let pinned = phone.app.create_group("Pinned".into(), vec![]).unwrap();
    phone.app.create_group("Newest".into(), vec![]).unwrap();
    run_sql(&phone, "UPDATE conversations SET created_at = id");
    let first = || phone.app.conversations().unwrap()[0].name.clone();

    assert_eq!(first(), "Newest");
    phone.app.set_pinned(pinned, true).unwrap();
    assert_eq!(first(), "Pinned");
    phone.app.set_pinned(pinned, false).unwrap();
    assert_eq!(first(), "Newest");
}

#[tokio::test(flavor = "multi_thread")]
async fn drafts_stay_on_the_phone_that_wrote_them() {
    let server = Server::start();
    let (alice, bob, to_bob, to_alice) = friends(&server.network).await;
    let draft = |phone: &Phone| phone.app.conversations().unwrap()[0].draft.clone();

    alice.app.set_draft(to_bob, "Unsent".into()).unwrap();
    alice.app.send_text(to_bob, "Sent".into()).unwrap();
    eventually("the text arrives", || bob.texts(to_alice) == ["Sent"]).await;
    assert_eq!((draft(&alice), draft(&bob)), ("Unsent".into(), "".into()));

    alice.app.set_draft(to_bob, "".into()).unwrap();
    assert_eq!(draft(&alice), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn forwarded_messages_keep_their_content() {
    let server = Server::start();
    let (alice, bob, to_bob, to_alice) = friends(&server.network).await;
    let group = alice.app.create_group("Trip".into(), vec![to_bob]).unwrap();
    eventually("bob joins", || bob.conversation("Trip").is_some()).await;
    let trip = bob.conversation("Trip").unwrap();

    alice.app.send_text(to_bob, "Hello".into()).unwrap();
    alice.send_large_file(to_bob, 5000);
    eventually("both arrive", || bob.texts(to_alice).len() == 2).await;
    for message in bob.app.messages(to_alice, 2).unwrap() {
        assert!(!message.is_forwarded);
        bob.app.forward(message.id, trip).unwrap();
    }
    eventually("both come back", || {
        let texts = alice.texts(group);
        ["Hello", "large.bin"]
            .iter()
            .all(|text| texts.contains(&(*text).into()))
    })
    .await;

    let mut messages = alice.app.messages(group, 100).unwrap();
    messages.retain(|message| message.notice.is_none());
    assert!(messages.iter().all(|message| message.is_forwarded));
    let file = messages.iter().find(|message| message.mime.is_some());
    assert_eq!(alice.app.file(file.unwrap().id).unwrap(), vec![1; 5000]);
}

#[tokio::test(flavor = "multi_thread")]
async fn polls_and_gone_messages_cannot_be_forwarded() {
    let server = Server::start();
    let (alice, _bob, to_bob, _) = friends(&server.network).await;
    let group = alice.app.create_group("Trip".into(), vec![to_bob]).unwrap();
    let options = vec!["Yes".into(), "No".into()];
    alice
        .app
        .send_poll(group, "Coffee?".into(), options, false)
        .unwrap();
    alice.app.send_text(to_bob, "Gone".into()).unwrap();
    run_sql(
        &alice,
        "UPDATE messages SET expires_at = 1 WHERE text = 'Gone'",
    );

    let statement = "SELECT id FROM messages WHERE text = 'Gone'";
    for message in [alice.last(group).id, count(&alice, statement)] {
        let forwarded = alice.app.forward(message, to_bob);
        assert!(matches!(forwarded, Err(Error::InvalidMessage)));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn muted_chats_receive_messages_without_announcing_them() {
    let server = Server::start();
    let (alice, bob, to_bob, to_alice) = friends(&server.network).await;

    for (text, is_muted) in [("Loud", false), ("Quiet", true), ("Loud again", false)] {
        bob.app.set_muted(to_alice, is_muted).unwrap();
        alice.app.send_text(to_bob, text.into()).unwrap();
        eventually("the text arrives", || {
            bob.texts(to_alice).contains(&text.into())
        })
        .await;
    }
    eventually("the last text is announced", || {
        *bob.recorder.announced.lock().unwrap() == ["Loud", "Loud again"]
    })
    .await;
    assert_eq!(bob.app.conversations().unwrap()[0].unread, 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn search_finds_visible_messages_in_any_case() {
    let server = Server::start();
    let (alice, _bob, to_bob, _) = friends(&server.network).await;
    for text in ["Über den Fluss", "100% sure", "Later"] {
        alice.app.send_text(to_bob, text.into()).unwrap();
    }
    let search = |text: &str| alice.app.search(text.into()).unwrap();

    let found = search(" ÜBER ").remove(0);
    assert_eq!((found.conversation, found.name.as_str()), (to_bob, "Bob"));
    assert_eq!(found.newer_messages, 2);
    assert_eq!(search("0%").len(), 1);
    assert!(search("%").len() == 1 && search(" ").is_empty());

    run_sql(
        &alice,
        "UPDATE messages SET expires_at = 1 WHERE text = 'Later'",
    );
    assert!(search("later").is_empty());
    assert_eq!(search("über")[0].newer_messages, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn edits_reach_all_devices_and_drop_answers_to_the_old_text() {
    let server = Server::start();
    let (alice, bob, to_bob, to_alice) = friends(&server.network).await;
    let tablet = alice.link(&server.network).await;
    eventually("the tablet knows bob", || {
        tablet.conversation("Bob").is_some() && bob.contact_devices() == 2
    })
    .await;
    let tablets = tablet.conversation("Bob").unwrap();

    alice.app.send_text(to_bob, "Helo".into()).unwrap();
    eventually("the text arrives", || {
        bob.texts(to_alice) == ["Helo"] && tablet.texts(tablets) == ["Helo"]
    })
    .await;
    bob.app
        .react(bob.last(to_alice).id, Some("👍".into()))
        .unwrap();
    bob.app
        .reply(bob.last(to_alice).id, "What?".into())
        .unwrap();
    eventually("the answers arrive", || {
        let messages = alice.app.messages(to_bob, 100).unwrap();
        messages.len() == 2 && !messages[0].reactions.is_empty()
    })
    .await;

    let written = alice.app.messages(to_bob, 100).unwrap()[0].id;
    assert!(
        alice
            .app
            .edit(alice.last(to_bob).id, "Mine".into())
            .is_err()
    );
    let synced = tablet.app.messages(tablets, 100).unwrap().remove(0);
    assert!(!synced.is_from_this_device && synced.is_deletable_for_all);
    assert!(tablet.app.edit(synced.id, "Mine".into()).is_err());

    alice.app.edit(written, "Hell".into()).unwrap();
    alice.app.edit(written, "Hello".into()).unwrap();
    for (phone, conversation) in [(&alice, to_bob), (&bob, to_alice), (&tablet, tablets)]
    {
        eventually("the last edit is shown", || {
            phone.texts(conversation) == ["Hello", "What?"]
        })
        .await;
        let mut messages = phone.app.messages(conversation, 100).unwrap();
        messages.retain(|message| message.notice.is_none());
        assert!(messages[0].is_edited && !messages[1].is_edited);
        assert!(messages[0].reactions.is_empty());
        assert_eq!(messages[1].quote.as_ref().unwrap().text, None);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn edits_wait_for_their_message_and_never_go_back() {
    let server = Server::start();
    let (alice, bob, to_bob, to_alice) = friends(&server.network).await;
    let edit = |version, text: &str| {
        let content = Content::Edit {
            conversation: None,
            message: [9; 16],
            version,
            text: text.into(),
        };
        alice.send_to(&bob, content);
    };
    edit(2, "Second");
    eventually("the edit arrives", || alice.is_settled()).await;

    let to_bobs_phone = alice.contact_with(&bob).id;
    let send = |connection: &rusqlite::Connection| {
        outbox::send_as(
            connection,
            to_bobs_phone,
            [9; 16],
            text_to(None, "Original"),
        )
    };
    alice.app.read(send).unwrap();
    eventually("the edit is shown", || bob.texts(to_alice) == ["Second"]).await;

    edit(1, "First");
    alice.app.send_text(to_bob, "Done".into()).unwrap();
    eventually("everything arrives", || {
        bob.texts(to_alice) == ["Second", "Done"] && alice.is_settled()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_writer_deletes_a_message_for_everybody() {
    let server = Server::start();
    let trip = trip(&server.network).await;
    trip.bob.app.send_text(trip.bobs, "Oops".into()).unwrap();
    eventually("everybody has the text", || {
        trip.alice.texts(trip.alices) == ["Oops"]
            && trip.carol.texts(trip.carols) == ["Oops"]
    })
    .await;

    let forged = Content::Delete {
        conversation: Some(trip.alice.group_identifier(trip.alices)),
        author: trip.bob.identity(),
        message: trip.alice.identifier_of("Oops"),
    };
    trip.alice.send_to(&trip.carol, forged);
    let received = trip.alice.last(trip.alices).id;
    trip.alice.app.delete_message(received).unwrap();
    eventually("the forged deletion arrives", || trip.alice.is_settled()).await;
    assert!(trip.alice.texts(trip.alices).is_empty());
    assert_eq!(trip.carol.texts(trip.carols), ["Oops"]);

    let own = trip.bob.last(trip.bobs).id;
    trip.bob.app.delete_message(own).unwrap();
    eventually("the text is gone everywhere", || {
        trip.bob.texts(trip.bobs).is_empty() && trip.carol.texts(trip.carols).is_empty()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn deletions_reach_all_devices_and_overtake_their_message() {
    let server = Server::start();
    let (alice, bob, to_bob, to_alice) = friends(&server.network).await;
    let tablet = alice.link(&server.network).await;
    eventually("Bob knows both devices", || {
        bob.contact_devices() == 2 && tablet.conversation("Bob").is_some()
    })
    .await;
    let on_tablet = tablet.conversation("Bob").unwrap();

    alice
        .app
        .send_text(to_bob, "Written on the phone".into())
        .unwrap();
    eventually("the text arrives", || {
        tablet.texts(on_tablet).len() == 1 && bob.texts(to_alice).len() == 1
    })
    .await;
    let shown = tablet.last(on_tablet).id;
    tablet.app.delete_message(shown).unwrap();
    eventually("the text is gone everywhere", || {
        [(&alice, to_bob), (&bob, to_alice), (&tablet, on_tablet)]
            .iter()
            .all(|(phone, id)| phone.texts(*id).is_empty())
    })
    .await;

    let early = Content::Delete {
        conversation: None,
        author: alice.identity(),
        message: [4; 16],
    };
    let send = |identifier, content: &Content| {
        let work = |connection: &rusqlite::Connection| {
            let devices = Some(to_bob);
            outbox::send_to_devices(connection, devices, identifier, content)
        };
        alice.app.change(work).unwrap();
    };
    send([5; 16], &early);
    eventually("the deletion arrives", || alice.is_settled()).await;
    send([4; 16], &text_to(None, "Deleted before"));
    send([4; 16], &text_to(None, &"Several parts".repeat(1000)));
    send([6; 16], &text_to(None, "Kept"));
    eventually("only the other text appears", || {
        alice.is_settled() && bob.texts(to_alice) == ["Kept"]
    })
    .await;
    assert_eq!(count(&bob, "SELECT count(*) FROM fragments"), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn reactions_reach_all_devices_and_wait_for_their_message() {
    let server = Server::start();
    let (alice, bob, to_bob, to_alice) = friends(&server.network).await;
    let tablet = alice.link(&server.network).await;
    eventually("Bob knows both devices", || {
        bob.contact_devices() == 2 && tablet.conversation("Bob").is_some()
    })
    .await;
    let on_tablet = tablet.conversation("Bob").unwrap();

    let early = Content::Response {
        conversation: None,
        target: Target {
            author: alice.identity(),
            message: [4; 16],
            fingerprint: crate::responses::fingerprint("Hello", None, None, None)
                .unwrap(),
        },
        answer: Answer::Reaction(Some("🔥".into())),
    };
    bob.app.core.tell(to_alice, &early).unwrap();
    eventually("the reaction arrives", || bob.is_settled()).await;
    let content = text_to(None, "Hello");
    alice
        .app
        .read(|connection| {
            let own = crate::signal::own_identity(connection)?;
            let message = crate::NewMessage {
                conversation: to_bob,
                identifier: [4; 16],
                author: &own,
                sender: None,
                text: "Hello",
                mime: None,
                file: None,
                poll: None,
                reply_to: None,
                is_forwarded: false,
                sent_at: crate::now(),
                timer: 0,
                hides_delivery: false,
            };
            crate::store_message(connection, &message)?;
            let devices = Some(to_bob);
            outbox::send_to_devices(connection, devices, [4; 16], &content)
        })
        .unwrap();
    let emoji = |phone: &Phone, conversation| -> Vec<(String, usize, bool)> {
        let messages = phone.app.messages(conversation, 100).unwrap();
        messages
            .into_iter()
            .flat_map(|message| message.reactions)
            .map(|shown| (shown.emoji, shown.names.len(), shown.is_own))
            .collect()
    };
    assert_eq!(emoji(&alice, to_bob), [("🔥".into(), 1, false)]);

    bob.app.send_text(to_alice, "Hi".into()).unwrap();
    eventually("the tablet gets the text", || {
        tablet.texts(on_tablet).contains(&"Hi".into())
    })
    .await;
    let received = tablet.last(on_tablet);
    tablet.app.react(received.id, Some("👋".into())).unwrap();
    eventually("the other device and Bob see it", || {
        emoji(&alice, to_bob).contains(&("👋".into(), 0, true))
            && emoji(&bob, to_alice).contains(&("👋".into(), 1, false))
    })
    .await;

    run_sql(&bob, "DELETE FROM messages");
    assert_eq!(count(&bob, "SELECT count(*) FROM responses"), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn tor_never_writes_its_bridge_to_disk() {
    let phone = Phone::new("Alice");
    let address = "192.0.2.1:443";
    let fingerprint = "A".repeat(40);
    let bridge = format!("webtunnel {address} {fingerprint} url=https://a.example/b");
    let _tor =
        Tor::open(&phone.directory, "/missing", std::slice::from_ref(&bridge)).unwrap();

    let cache = rusqlite::Connection::open(phone.directory.join("cache/dir.sqlite3"));
    let insert = "INSERT OR REPLACE INTO BridgeDescs VALUES (?, 0, 0, x'')";
    cache.unwrap().execute(insert, [&bridge]).unwrap();
    let state = phone.directory.join("state/state");
    eventually("Tor writes its state", || {
        state.join("circuit_timeouts.json").exists()
    })
    .await;
    // Tor writes its bridges right after the timeouts.
    sleep(Duration::from_millis(500)).await;

    assert!(!contains(&phone.directory, address.as_bytes()));
}

fn contains(path: &Path, secret: &[u8]) -> bool {
    if path.is_dir() {
        let mut entries = std::fs::read_dir(path).unwrap();
        return entries.any(|entry| contains(&entry.unwrap().path(), secret));
    }
    let bytes = std::fs::read(path).unwrap_or_default();
    bytes.windows(secret.len()).any(|part| part == secret)
}

#[test]
fn cleaning_a_name_twice_changes_nothing() {
    let name = format!("{} b", "a".repeat(63));
    let cleaned = database::clean_name(&name);
    assert_eq!(database::clean_name(&cleaned), cleaned);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_admin_cannot_hide_a_key_behind_another_member() {
    let server = Server::start();
    let (alice, bob, to_bob, _) = friends(&server.network).await;
    let carol = Phone::new("Carol").member();
    let mut hidden = Phone::new("Mallory").member();
    hidden.name = "Carol".into();
    let mut show = |group, hidden_as| {
        hidden.person = hidden_as;
        let members = vec![alice.member(), bob.member(), carol.clone(), hidden.clone()];
        let forged = Content::Group {
            group: [group; 16],
            name: format!("Group {group}"),
            timer: 0,
            members,
        };
        alice.app.core.tell(to_bob, &forged).unwrap();
    };
    show(1, carol.person);
    show(2, bob.member().person);
    eventually("both groups arrive", || {
        bob.conversation("Group 1").is_some() && bob.conversation("Group 2").is_some()
    })
    .await;

    let devices = |name: &str| -> Vec<(String, u32)> {
        let group = bob.conversation(name).unwrap();
        let members = bob.app.group_members(group).unwrap();
        members
            .into_iter()
            .map(|member| (member.name, member.devices))
            .collect()
    };
    assert_eq!(
        devices("Group 1"),
        [("Alice".into(), 1), ("Carol".into(), 2)]
    );
    let apart = [
        ("Alice".into(), 1),
        ("Carol".into(), 1),
        ("Carol".into(), 1),
    ];
    assert_eq!(devices("Group 2"), apart);

    // The same group with other owners of the keys needs another number.
    let trip = bob.conversation("Group 1").unwrap();
    let number = bob.app.safety_number(trip).unwrap();
    show(1, [9; 16]);
    eventually("the number changes", || {
        bob.app.safety_number(trip).unwrap() != number
    })
    .await;
}

#[test]
fn names_that_look_the_same_count_as_the_same() {
    let look = database::look;
    for imitation in [
        "ALICE",
        "AIice",
        "Al\u{200d}ice",
        "\u{410}lice",
        "Alic\u{435}",
    ] {
        assert_eq!(look(imitation), look("Alice"), "{imitation}");
    }
    assert_ne!(look("Alina"), look("Alice"));
}

#[tokio::test(flavor = "multi_thread")]
async fn servers_of_strangers_are_asked_less_and_less() {
    let server = Server::start();
    let trip = trip(&server.network).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hostile = tor::address_of(&[5; 32]);
    server.network.add(&hostile, listener.local_addr().unwrap());
    let visits = Arc::new(Mutex::new(0));
    let counted = visits.clone();
    tokio::spawn(async move {
        let (acceptor, _) = latchat_wire::tls::create_acceptor().unwrap();
        while let Ok((stream, _)) = listener.accept().await {
            *counted.lock().unwrap() += 1;
            // Closing right after a good start must not look like success.
            let _ = acceptor.accept(stream).await;
        }
    });

    let stranger = trip.carol.contact_with(&trip.bob).id;
    let moved =
        format!("UPDATE contacts SET writes_to = '{hostile}' WHERE id = {stranger}");
    run_sql(&trip.carol, &moved);
    let group = trip.carols;
    trip.carol.app.send_text(group, "Hello".into()).unwrap();
    sleep(Duration::from_secs(3)).await;
    let visits = *visits.lock().unwrap();
    assert!((1..10).contains(&visits), "{visits} visits");
}

#[tokio::test(flavor = "multi_thread")]
async fn full_servers_of_strangers_do_not_hold_up_the_others() {
    let server = Server::start();
    let (alice, _bob, to_bob, _) = friends(&server.network).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hostile = tor::address_of(&[5; 32]);
    server.network.add(&hostile, listener.local_addr().unwrap());
    let full = Mailboxes::new(1, 1).unwrap();
    tokio::spawn(latchat_server::serve(listener.into(), full.into()));

    for _ in 0..5 {
        let stranger = alice.app.core.database.transact(|connection| {
            let conversation = SharedConversation {
                is_hidden: true,
                ..SharedConversation::new("Stranger")
            };
            let stranger = NewContact {
                conversation: Some(database::create_conversation(
                    connection,
                    &conversation,
                )?),
                name: "Stranger",
                side: Side::Inviter,
                secret: Secret::random(),
                server: &hostile,
                identity: None,
                is_synced: false,
                is_primary: false,
            };
            database::create_contact(connection, &stranger)
        });
        let fill = format!(
            "INSERT INTO outbox
             (contact, secret, blob, hash, is_receipt, is_bulk, created_at)
             SELECT {}, secret, zeroblob(100), randomblob(16), FALSE, FALSE, created_at
             FROM contacts WHERE id = {0}",
            stranger.unwrap()
        );
        for _ in 0..32 {
            run_sql(&alice, &fill);
        }
    }
    sleep(Duration::from_secs(3)).await;

    alice.app.send_text(to_bob, "Hello".into()).unwrap();
    let is_delivered = || alice.is_delivered(to_bob);
    let delivery = eventually("the text arrives", is_delivered);
    timeout(Duration::from_secs(10), delivery).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_who_moves_gets_no_quick_answer() {
    let server = Server::start();
    let trip = trip(&server.network).await;
    let bob = trip.carol.contact_with(&trip.bob).id;
    let alice = trip.carol.contact_with(&trip.alice).id;
    let resent_at = |contact: i64| {
        trip.carol
            .app
            .core
            .database
            .transact(|connection| {
                connection.execute("DELETE FROM outbox", [])?;
                let content = text_to(None, "Waiting");
                outbox::send(connection, contact, content)?;
                connection.execute("UPDATE outbox SET stored_at = ?", [crate::now()])?;
                outbox::move_to(connection, contact, DEFAULT_SERVER)?;
                outbox::move_to(connection, contact, DEFAULT_SERVER)?;
                let due = outbox::due(connection, 1)?;
                connection.execute("DELETE FROM outbox", [])?;
                Ok(due.len())
            })
            .unwrap()
    };
    assert_eq!(resent_at(alice), 1);
    assert_eq!(resent_at(bob), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_members_can_leave() {
    let server = Server::start();
    let trip = trip(&server.network).await;
    let removed = trip.alice.contact_with(&trip.carol).id;
    let group = trip.alice.group_identifier(trip.alices);
    trip.alice
        .app
        .remove_from_group(trip.alices, removed)
        .unwrap();
    eventually("everybody knows it", || trip.alice.is_settled()).await;
    let before = trip.alice.sequence_to(&trip.bob);
    let carol = trip.carol.contact_with(&trip.alice).conversation.unwrap();
    let leave = Content::LeaveGroup { group };
    trip.carol.app.core.tell(carol, &leave).unwrap();
    let to_alice = trip.carol.contact_with(&trip.alice).id;
    let waiting = format!("SELECT count(*) FROM outbox WHERE contact = {to_alice}");
    eventually("the message arrives", || count(&trip.carol, &waiting) == 0).await;
    // Receipts and numbers for Bob would count too.
    assert!(trip.alice.sequence_to(&trip.bob) <= before + 1);
    assert_eq!(trip.alice.app.group_members(trip.alices).unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn early_messages_expire_and_cannot_fill_the_phone() {
    let server = Server::start();
    let (alice, bob, to_bob, _) = friends(&server.network).await;
    let early = text_to(Some([7; 16]), &"x".repeat(MAX_TEXT_SIZE));
    for _ in 0..20 {
        alice.app.core.tell(to_bob, &early).unwrap();
    }
    eventually("the texts arrive", || alice.is_settled()).await;
    let kept = "SELECT count(*) FROM early_messages";
    assert_eq!(count(&bob, kept), 16);

    run_sql(&bob, "UPDATE early_messages SET received_at = 1");
    alice
        .app
        .create_group("Other".into(), vec![to_bob])
        .unwrap();
    eventually("the group arrives", || bob.conversation("Other").is_some()).await;
    let old = "SELECT count(*) FROM early_messages WHERE received_at = 1";
    assert_eq!(count(&bob, old), 16);
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_count_only_for_the_same_message() {
    let server = Server::start();
    let trip = trip(&server.network).await;
    let options = vec!["Yes".into(), "No".into()];
    let question = "Shall we go?".into();
    trip.alice
        .app
        .send_poll(trip.alices, question, options, false)
        .unwrap();
    let polls = "SELECT count(*) FROM messages WHERE poll NOT NULL";
    eventually("the poll arrives", || {
        count(&trip.bob, polls) == 1 && count(&trip.carol, polls) == 1
    })
    .await;
    run_sql(
        &trip.carol,
        "UPDATE messages SET fingerprint = zeroblob(32)",
    );

    let asked = trip.bob.last(trip.bobs);
    trip.bob.app.vote(asked.id, vec![0]).unwrap();
    trip.bob.app.reply(asked.id, "Yes".into()).unwrap();
    let voters = |phone: &Phone, group| -> usize {
        let messages = phone.app.messages(group, 100).unwrap();
        let poll = messages.into_iter().find_map(|message| message.poll);
        let options = poll.unwrap().options;
        options.iter().map(|option| option.voters.len()).sum()
    };
    let replies = "SELECT count(*) FROM messages WHERE reply_author NOT NULL";
    eventually("Alice sees the vote", || {
        voters(&trip.alice, trip.alices) == 1
            && count(&trip.alice, replies) == 1
            && count(&trip.carol, replies) == 1
            && count(&trip.carol, "SELECT count(*) FROM responses") == 1
    })
    .await;
    assert_eq!(voters(&trip.carol, trip.carols), 0);
    let quoted = |phone: &Phone, group| phone.last(group).quote.unwrap().text;
    assert_eq!(
        quoted(&trip.alice, trip.alices),
        Some("Shall we go?".into())
    );
    assert_eq!(quoted(&trip.carol, trip.carols), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn strangers_disappear_after_the_group_is_left() {
    let server = Server::start();
    let trip = trip(&server.network).await;
    let bob = trip.carol.contact_with(&trip.bob).id;
    trip.carol.app.delete_conversation(trip.carols).unwrap();
    let to_carol = trip.bob.contact_with(&trip.carol).conversation.unwrap();
    let arrived = format!("SELECT max(id) FROM contacts WHERE id = {bob}");
    assert_eq!(count(&trip.carol, &arrived), bob);
    run_sql(&trip.carol, "DELETE FROM receipts");
    trip.bob
        .app
        .core
        .tell(to_carol, &text_to(None, "Stay"))
        .unwrap();
    sleep(Duration::from_millis(300)).await;
    let waiting = format!("SELECT count(*) FROM receipts WHERE contact = {bob}");
    assert_eq!(count(&trip.carol, &waiting), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_device_also_leaves_chats_with_members_of_a_group() {
    let server = Server::start();
    let trip = trip(&server.network).await;
    introduce(&trip.bob, &trip.carol).await;
    let tablet = trip.bob.link(&server.network).await;
    let identity = hex(&tablet.identity());
    let channels = format!(
        "SELECT count(*) FROM contacts
         JOIN conversations ON conversations.id = conversation
         WHERE hex(identity) = '{identity}' AND state = 'connected' AND NOT is_hidden"
    );
    let memberships =
        format!("SELECT count(*) FROM members WHERE hex(identity) = '{identity}'");
    eventually("the others know the tablet", || {
        count(&trip.carol, &channels) > 0
            && count(&trip.carol, &memberships) == 1
            && count(&trip.alice, &memberships) == 1
            && tablet.conversation("Carol").is_some()
    })
    .await;

    let removed = trip.bob.app.devices().unwrap().remove(0).id;
    trip.bob.app.remove_device(removed).unwrap();
    eventually("nobody knows the tablet any more", || {
        [&trip.alice, &trip.carol]
            .iter()
            .all(|phone| count(phone, &channels) == 0 && count(phone, &memberships) == 0)
    })
    .await;
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn strangers_in_a_group_cannot_introduce_devices() {
    let server = Server::start();
    let trip = trip(&server.network).await;
    let device = Phone::new("Device");
    let endorsement = device
        .app
        .read(|connection| crate::signal::endorse(connection, &trip.bob.identity()))
        .unwrap();
    let standing = Standing {
        is_primary: false,
        endorsement: Some(endorsement),
    };
    let joining = introduction("Bob", device.identity(), standing);
    let known = "SELECT count(*) FROM contacts";
    let before = [count(&trip.alice, known), count(&trip.carol, known)];

    for other in [&trip.alice, &trip.carol] {
        trip.bob
            .send_to(other, Content::JoinDevice(joining.clone()));
    }
    eventually("a contact accepts the device", || {
        count(&trip.alice, known) == before[0] + 1 && trip.bob.is_settled()
    })
    .await;
    assert_eq!(count(&trip.carol, known), before[1]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admin_forwards_an_introduction_only_once() {
    let server = Server::start();
    let trip = trip(&server.network).await;
    let again = Content::Introduction {
        group: trip.bob.group_identifier(trip.bobs),
        to: trip.carol.identity(),
        secret: [1; 32],
        server: DEFAULT_SERVER.into(),
    };
    trip.bob.send_to(&trip.alice, again.clone());
    eventually("everything is received", || {
        trip.bob.is_settled() && trip.alice.is_settled() && trip.carol.is_settled()
    })
    .await;
    let before = trip.alice.sequence_to(&trip.carol);
    trip.bob.send_to(&trip.alice, again);
    eventually("the repetition is received", || trip.bob.is_settled()).await;
    assert!(trip.alice.sequence_to(&trip.carol) <= before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_caller_who_hangs_up_cannot_ring_again_at_once() {
    let server = Server::start();
    let (alice, bob, to_bob, _) = friends(&server.network).await;

    alice.ring(&bob, to_bob).await;
    alice.app.end_call();
    eventually("Bob's phone stops ringing", || bob.call_state().is_none()).await;

    alice.app.start_call(to_bob, false).await.unwrap();
    eventually("the offer arrives", || alice.is_settled()).await;
    assert_eq!(bob.call_state(), None);
}
