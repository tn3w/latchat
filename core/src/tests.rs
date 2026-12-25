use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::stream::unfold;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::AbortHandle;
use tokio::time::{sleep, timeout};

use crate::content::{CallOffer, Content, Identifier, MAX_TEXT_SIZE, Member};
use crate::relay::Pace;
use crate::tor::{self, Connection, DEFAULT_SERVER, Dialer, OnionService};
use crate::{
    CallState, CallStatus, ConnectionStatus, ConversationState, Error, Latchat, Listener,
    Media, MediaKind, MessageState, Notice, Result, Settings,
};

const FAST: Pace = Pace {
    receive: Duration::from_millis(4),
    send: Duration::from_millis(3),
    background_receive: Duration::from_millis(4),
    background_send: Duration::from_millis(3),
    visit: Duration::from_millis(5),
    receipt: Duration::from_millis(10),
    resend: Duration::from_millis(50),
    warm_up: Duration::from_millis(50),
    retry: Duration::from_millis(50),
};

#[derive(Default)]
pub struct Recorder {
    pub media: Mutex<Vec<Media>>,
}

impl Listener for Recorder {
    fn connection_changed(&self, _: ConnectionStatus) {}
    fn data_changed(&self) {}
    fn message_received(&self, _: i64, _: String, _: String) {}
    fn call_changed(&self, _: CallStatus) {}
    fn media_received(&self, media: Media) {
        self.media.lock().unwrap().push(media);
    }
}

#[derive(Default)]
struct Network(Mutex<HashMap<String, SocketAddr>>);

impl Network {
    fn with(address: &str, server: SocketAddr) -> Arc<Self> {
        let network = Arc::new(Self::default());
        network.add(address, server);
        network
    }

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
    runtime: Option<tokio::runtime::Runtime>,
}

impl Server {
    async fn start(address: &str) -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let bound = std::net::TcpListener::bind(address).unwrap();
        bound.set_nonblocking(true).unwrap();
        let address = bound.local_addr().unwrap();
        runtime.spawn(async move {
            let listener = TcpListener::from_std(bound).unwrap();
            latchat_server::serve(listener, 1).await.unwrap();
        });
        Self {
            address,
            runtime: Some(runtime),
        }
    }

    fn network(&self) -> Arc<Network> {
        Network::with(DEFAULT_SERVER, self.address)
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

struct Phone {
    app: Arc<Latchat>,
    recorder: Arc<Recorder>,
    directory: PathBuf,
}

impl Phone {
    fn new(name: &str) -> Self {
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

    fn online(name: &str, server: &Server) -> Self {
        let phone = Self::new(name);
        phone.connect(&server.network());
        phone
    }

    fn joining(name: &str, network: &Arc<Network>) -> Self {
        let phone = Self::new(name);
        phone.connect(network);
        phone
    }

    async fn link(&self, network: &Arc<Network>) -> Self {
        let device = Self::joining("", network);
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
        self.app.read(crate::own_identity).unwrap()
    }

    fn member(&self) -> Member {
        Member {
            identity: self.identity(),
            person: rand::random(),
            name: self.app.name().unwrap(),
        }
    }

    fn contact_with(&self, other: &Phone) -> crate::database::Contact {
        let identity = other.identity();
        self.app
            .read(|connection| crate::database::connected_contact(connection, &identity))
            .unwrap()
            .unwrap()
    }

    fn is_settled(&self) -> bool {
        let statement = "SELECT (SELECT count(*) FROM outbox)
             + (SELECT count(*) FROM receipts)";
        let waiting: i64 = self
            .app
            .read(|connection| Ok(connection.query_row(statement, [], |row| row.get(0))?))
            .unwrap();
        waiting == 0
    }

    fn contact_devices(&self) -> usize {
        let conversation = self
            .app
            .conversations()
            .unwrap()
            .first()
            .map(|first| first.id);
        let Some(conversation) = conversation else {
            return 0;
        };
        self.app
            .read(|connection| crate::database::devices(connection, Some(conversation)))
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

    fn states(&self, conversation: i64) -> Vec<MessageState> {
        let messages = self.app.messages(conversation).unwrap();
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

    fn texts(&self, conversation: i64) -> Vec<String> {
        let messages = self.app.messages(conversation).unwrap();
        messages
            .into_iter()
            .filter(|message| message.notice.is_none())
            .map(|message| message.text)
            .collect()
    }

    fn is_delivered(&self, conversation: i64) -> bool {
        let messages = self.app.messages(conversation).unwrap();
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
    let result = timeout(Duration::from_secs(60), waiting).await;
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

#[tokio::test(flavor = "multi_thread")]
async fn a_blocked_bridge_is_replaced_by_the_next_one() {
    let server = Server::start("127.0.0.1:0").await;
    let alice = Phone::new("Alice");
    let bob = Phone::online("Bob", &server);

    let bridges = ["blocked".to_owned(), "working".to_owned()];
    alice.app.core.store_bridges(&bridges).unwrap();
    let dialer = ThroughBridge {
        network: server.network(),
        bridge: Mutex::new("blocked".into()),
    };
    alice.app.start_relay(Arc::new(dialer), FAST);

    introduce(&alice, &bob).await;
    assert_eq!(alice.app.core.bridges().unwrap()[0], "working");
}

#[tokio::test(flavor = "multi_thread")]
async fn contacts_exchange_texts_and_files() {
    let server = Server::start("127.0.0.1:0").await;
    let alice = Phone::online("Alice", &server);
    let bob = Phone::online("Bob", &server);
    let (to_bob, to_alice) = introduce(&alice, &bob).await;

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

    let received = alice.app.messages(to_bob).unwrap();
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
async fn messages_survive_a_server_that_forgets_everything() {
    let server = Server::start("127.0.0.1:0").await;
    let alice = Phone::online("Alice", &server);
    let bob = Phone::new("Bob");
    let bob_online = bob.connect(&server.network());
    let (to_bob, to_alice) = introduce(&alice, &bob).await;

    bob_online.abort();
    alice
        .app
        .send_text(to_bob, "Are you there?".into())
        .unwrap();
    eventually("the server has the message", || {
        let messages = alice.app.messages(to_bob).unwrap();
        messages[0].state == MessageState::Sent
    })
    .await;

    let address = server.stop();
    sleep(Duration::from_millis(200)).await;
    let server = Server::start(&address).await;
    bob.connect(&server.network());
    eventually("the message arrives", || {
        bob.texts(to_alice) == ["Are you there?"] && alice.is_delivered(to_bob)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn groups_connect_members_who_never_met() {
    let server = Server::start("127.0.0.1:0").await;
    let alice = Phone::online("Alice", &server);
    let bob = Phone::online("Bob", &server);
    let carol = Phone::online("Carol", &server);
    let (to_bob, _) = introduce(&alice, &bob).await;
    let (to_carol, _) = introduce(&alice, &carol).await;

    let group = alice
        .app
        .create_group("Trip".into(), vec![to_bob, to_carol])
        .unwrap();
    let are_connected = |phone: &Phone| {
        phone.conversation("Trip").is_some_and(|group| {
            let members = phone.app.group_members(group).unwrap();
            members.len() == 2 && members.iter().all(|member| member.is_connected)
        })
    };
    eventually("all members are connected", || {
        [&alice, &bob, &carol].into_iter().all(are_connected)
    })
    .await;
    assert_eq!(bob.conversation("Carol"), None);

    let bobs_group = bob.conversation("Trip").unwrap();
    let carols_group = carol.conversation("Trip").unwrap();
    bob.app.send_text(bobs_group, "Hi all".into()).unwrap();
    eventually("the message reaches everybody", || {
        alice.texts(group) == ["Hi all"] && carol.texts(carols_group) == ["Hi all"]
    })
    .await;

    alice.app.remove_from_group(group, to_bob).unwrap();
    eventually("bob is removed", || {
        bob.app.group_members(bobs_group).unwrap().is_empty()
            && carol.app.group_members(carols_group).unwrap().len() == 1
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn invites_work_once() {
    let server = Server::start("127.0.0.1:0").await;
    let alice = Phone::online("Alice", &server);
    let bob = Phone::online("Bob", &server);
    let mallory = Phone::online("Mallory", &server);

    let invite = alice.app.create_invite().unwrap();
    bob.app.accept_invite(invite.clone()).unwrap();
    eventually("bob joined", || alice.conversation("Bob").is_some()).await;
    sleep(Duration::from_millis(200)).await;
    mallory.app.accept_invite(invite).unwrap();
    sleep(Duration::from_millis(300)).await;
    assert_eq!(mallory.conversation("Alice"), None);
    assert_eq!(alice.conversation("Mallory"), None);

    assert!(alice.app.accept_invite("latchat:broken".into()).is_err());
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
    let alice = Phone::joining("Alice", &network);
    let bob = Phone::joining("Bob", &network);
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
    let server = Server::start("127.0.0.1:0").await;
    let network = server.network();
    let alice = Phone::joining("Alice", &network);
    let bob = Phone::joining("Bob", &network);
    let carol = Phone::new("Carol");
    let carol_online = carol.connect(&network);
    carol.use_only_hidden_service();
    let (to_bob, _) = introduce(&alice, &bob).await;
    let (to_carol, _) = introduce(&alice, &carol).await;

    carol_online.abort();
    let file = vec![1; 1024 * 1024];
    let mime = "application/octet-stream".into();
    alice
        .app
        .send_file(to_carol, "large.bin".into(), mime, file)
        .unwrap();
    alice.app.send_text(to_bob, "Still here".into()).unwrap();
    eventually("Bob gets his message", || alice.is_delivered(to_bob)).await;
    assert!(!alice.is_delivered(to_carol));
}

#[tokio::test(flavor = "multi_thread")]
async fn contacts_follow_to_another_server() {
    let old = Server::start("127.0.0.1:0").await;
    let new = Server::start("127.0.0.1:0").await;
    let custom = tor::address_of(&[1; 32]);
    let network = old.network();
    network.add(&custom, new.address);
    let alice = Phone::joining("Alice", &network);
    let bob = Phone::joining("Bob", &network);
    let (to_bob, to_alice) = introduce(&alice, &bob).await;

    for phone in [&alice, &bob] {
        phone.app.add_server(custom.to_uppercase()).unwrap();
        phone.app.remove_mailbox(DEFAULT_SERVER.into()).unwrap();
        assert_eq!(phone.servers(), std::slice::from_ref(&custom));
    }
    eventually("both moved", || {
        [&alice, &bob].iter().all(|phone| {
            let contacts = phone.app.read(crate::database::contacts);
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
    let server = Server::start("127.0.0.1:0").await;
    let network = server.network();
    let alice = Phone::joining("Alice", &network);
    let bob = Phone::joining("Bob", &network);
    let (to_bob, to_alice) = introduce(&alice, &bob).await;
    let alices_tablet = alice.link(&network).await;
    let bobs_tablet = bob.link(&network).await;

    eventually("every device knows every other", || {
        let phones = [&alice, &alices_tablet, &bob, &bobs_tablet];
        phones.iter().all(|phone| phone.contact_devices() == 2)
    })
    .await;
    sleep(Duration::from_millis(500)).await;
    let channels = alice.app.read(crate::database::contacts);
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

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_device_loses_everything() {
    let server = Server::start("127.0.0.1:0").await;
    let network = server.network();
    let alice = Phone::joining("Alice", &network);
    let bob = Phone::joining("Bob", &network);
    let (_, to_alice) = introduce(&alice, &bob).await;
    let tablet = alice.link(&network).await;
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
        .messages(to_alice)
        .unwrap()
        .into_iter()
        .filter_map(|message| message.notice)
        .collect();
    assert_eq!(notices, [Notice::DeviceAdded, Notice::DeviceRemoved]);
}

#[tokio::test(flavor = "multi_thread")]
async fn groups_include_every_device_of_a_member() {
    let server = Server::start("127.0.0.1:0").await;
    let network = server.network();
    let alice = Phone::joining("Alice", &network);
    let bob = Phone::joining("Bob", &network);
    let carol = Phone::joining("Carol", &network);
    let (to_bob, _) = introduce(&alice, &bob).await;
    let (to_carol, _) = introduce(&alice, &carol).await;
    let group = alice
        .app
        .create_group("Trip".into(), vec![to_bob, to_carol])
        .unwrap();
    eventually("the group is known", || {
        bob.conversation("Trip").is_some() && carol.conversation("Trip").is_some()
    })
    .await;

    let tablet = bob.link(&network).await;
    let carols_group = carol.conversation("Trip").unwrap();
    eventually("the tablet joins the group", || {
        let is_complete = |phone: &Phone| {
            phone.conversation("Trip").is_some_and(|id| {
                let members = phone
                    .app
                    .read(|connection| crate::groups::connected_members(connection, id));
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
    let server = Server::start("127.0.0.1:0").await;
    let alice = Phone::online("Alice", &server);
    let bob = Phone::online("Bob", &server);
    let (to_bob, to_alice) = introduce(&alice, &bob).await;

    alice.app.set_timer(to_bob, 1).unwrap();
    alice.app.send_text(to_bob, "Burn this".into()).unwrap();
    eventually("the message arrives", || !bob.texts(to_alice).is_empty()).await;
    assert_eq!(bob.app.conversations().unwrap()[0].timer, 1);

    sleep(Duration::from_millis(1200)).await;
    assert!(alice.texts(to_bob).is_empty());
    assert_eq!(bob.texts(to_alice), ["Burn this"]);

    bob.app.mark_read(to_alice).unwrap();
    sleep(Duration::from_millis(1200)).await;
    assert!(bob.texts(to_alice).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn receipts_follow_the_settings() {
    let server = Server::start("127.0.0.1:0").await;
    let alice = Phone::online("Alice", &server);
    let bob = Phone::online("Bob", &server);
    let (to_bob, to_alice) = introduce(&alice, &bob).await;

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
    let server = Server::start("127.0.0.1:0").await;
    let alice = Phone::online("Alice", &server);
    let bob = Phone::online("Bob", &server);
    let (to_bob, to_alice) = introduce(&alice, &bob).await;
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
    let both = format!("{key}{}", stranger.trim_start_matches(crate::KEY_PREFIX));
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
    let server = Server::start("127.0.0.1:0").await;
    let network = server.network();
    let alice = Phone::joining("Alice", &network);
    let bob = Phone::joining("Bob", &network);
    let (to_bob, _) = introduce(&alice, &bob).await;

    alice.app.start_call(to_bob, false).await.unwrap();
    eventually("Bob's phone rings", || bob.call_state().is_some()).await;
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
    let server = Server::start("127.0.0.1:0").await;
    let network = server.network();
    let alice = Phone::joining("Alice", &network);
    let bob = Phone::joining("Bob", &network);
    let (to_bob, _) = introduce(&alice, &bob).await;

    alice.app.start_call(to_bob, false).await.unwrap();
    eventually("Bob's phone rings", || bob.call_state().is_some()).await;
    bob.app.end_call();
    eventually("Alice stops ringing", || alice.call_state().is_none()).await;
}

fn text_to(conversation: Option<Identifier>, text: &str) -> Content {
    Content::Text {
        conversation,
        text: text.into(),
        file: None,
        timer: 0,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn who_reads_an_invite_cannot_pose_as_its_sender() {
    let server = Server::start("127.0.0.1:0").await;
    let mallory = Phone::online("Mallory", &server);
    let bob = Phone::online("Bob", &server);

    let invite = mallory.app.create_invite().unwrap();
    let mut forged = crate::parse_invite(&invite).unwrap();
    forged.identity = Phone::new("Alice").identity();
    let forged = crate::encode_invite(&forged).unwrap();
    bob.app.accept_invite(forged).unwrap();
    sleep(Duration::from_millis(300)).await;
    assert_eq!(bob.conversation("Mallory"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_messages_do_not_stop_the_next_ones() {
    let server = Server::start("127.0.0.1:0").await;
    let alice = Phone::online("Alice", &server);
    let bob = Phone::online("Bob", &server);
    let (to_bob, to_alice) = introduce(&alice, &bob).await;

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
    let server = Server::start("127.0.0.1:0").await;
    let alice = Phone::online("Alice", &server);
    let bob = Phone::online("Bob", &server);
    let (to_bob, _) = introduce(&alice, &bob).await;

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
async fn strangers_in_a_group_reach_only_the_group() {
    let server = Server::start("127.0.0.1:0").await;
    let alice = Phone::online("Alice", &server);
    let bob = Phone::online("Bob", &server);
    let carol = Phone::online("Carol", &server);
    let (to_bob, _) = introduce(&alice, &bob).await;
    let (to_carol, _) = introduce(&alice, &carol).await;
    let trip = vec![to_bob, to_carol];
    let group = alice.app.create_group("Trip".into(), trip).unwrap();
    eventually("all members are connected", || {
        [&alice, &bob, &carol].into_iter().all(|phone| {
            phone.conversation("Trip").is_some_and(|group| {
                let members = phone.app.group_members(group).unwrap();
                members.len() == 2 && members.iter().all(|member| member.is_connected)
            })
        })
    })
    .await;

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

    let shared = alice
        .app
        .read(|connection| Ok(crate::shared_conversation(connection, group)?.identifier));
    let shared = shared.unwrap();
    for (phone, text) in [(&bob, "From Bob"), (&alice, "From Alice")] {
        let to_carol = phone.contact_with(&carol).id;
        let send = |connection: &rusqlite::Connection| {
            let content = text_to(Some(shared), text);
            crate::outbox::send_as(connection, to_carol, [9; 16], content)
        };
        phone.app.read(send).unwrap();
    }

    let carols_group = carol.conversation("Trip").unwrap();
    eventually("texts with the same identifier both arrive", || {
        let texts = carol.texts(carols_group);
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
    let server = Server::start("127.0.0.1:0").await;
    let alice = Phone::online("Alice", &server);
    let bob = Phone::online("Bob", &server);
    let (to_bob, to_alice) = introduce(&alice, &bob).await;
    eventually("nothing waits", || alice.is_settled() && bob.is_settled()).await;

    let before = alice.contact_with(&bob).secret;
    let age = "UPDATE contacts SET renewed_at = 0";
    alice
        .app
        .read(|connection| Ok(connection.execute(age, [])?))
        .unwrap();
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
