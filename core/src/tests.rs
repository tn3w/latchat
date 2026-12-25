use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::AbortHandle;
use tokio::time::{sleep, timeout};

use crate::relay::Pace;
use crate::tor::{Connection, Dialer};
use crate::{
    CallStatus, ConnectionStatus, ConversationState, Error, Latchat, Listener, Media,
    MessageState, Result,
};

const FAST: Pace = Pace {
    foreground: Duration::from_millis(5),
    background: Duration::from_millis(5),
    bulk: Duration::from_millis(1),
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

struct Local(SocketAddr);

#[async_trait]
impl Dialer for Local {
    async fn dial(&self) -> Result<Box<dyn Connection>> {
        Ok(Box::new(TcpStream::connect(self.0).await?))
    }
}

struct ThroughBridge {
    server: SocketAddr,
    bridge: Mutex<String>,
}

#[async_trait]
impl Dialer for ThroughBridge {
    fn use_bridges(&self, bridges: &[String]) -> Result<()> {
        *self.bridge.lock().unwrap() = bridges[0].clone();
        Ok(())
    }

    async fn dial(&self) -> Result<Box<dyn Connection>> {
        if *self.bridge.lock().unwrap() != "working" {
            return Err(Error::Offline);
        }
        Local(self.server).dial().await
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
            latchat_server::serve(TcpListener::from_std(bound).unwrap()).await;
        });
        Self {
            address,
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

struct Phone {
    app: Arc<Latchat>,
    directory: PathBuf,
}

impl Phone {
    fn new(name: &str) -> Self {
        let directory =
            std::env::temp_dir().join(format!("latchat-{:x}", rand::random::<u64>()));
        let app = Latchat::open(
            directory.to_string_lossy().into(),
            String::new(),
            vec![7; 32],
            Arc::new(Recorder::default()),
        )
        .unwrap();
        app.set_name(name.into()).unwrap();
        Self { app, directory }
    }

    fn connect(&self, server: SocketAddr) -> AbortHandle {
        self.app.start_relay(Arc::new(Local(server)), FAST)
    }

    fn online(name: &str, server: &Server) -> Self {
        let phone = Self::new(name);
        phone.connect(server.address);
        phone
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
        messages.into_iter().map(|message| message.text).collect()
    }

    fn is_delivered(&self, conversation: i64) -> bool {
        let messages = self.app.messages(conversation).unwrap();
        messages.iter().all(|message| {
            matches!(
                message.state,
                MessageState::Delivered | MessageState::Received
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
    let result = timeout(Duration::from_secs(20), waiting).await;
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
        server: server.address,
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
    let bob_online = bob.connect(server.address);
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
    bob.connect(server.address);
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
    mallory.app.accept_invite(invite).unwrap();
    sleep(Duration::from_millis(300)).await;
    assert_eq!(mallory.conversation("Alice"), None);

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
