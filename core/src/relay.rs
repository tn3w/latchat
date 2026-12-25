use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use latchat_server::Mailboxes;
use latchat_wire::{
    Address, FRAME_SIZE, MAX_ACKNOWLEDGED, MAX_KEYS, Outcome, ReadKey, Request, Response,
    address_of, read_frame, write_frame,
};
use rand::seq::IndexedRandom;
use tokio::io::{duplex, split};
use tokio::sync::{mpsc, watch};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tracing::debug;

use crate::tor::{Connection, Dialer, OnionService};
use crate::{ConnectionStatus, Core, Error, Result, call, database, outbox};

const RECEIVE_CIRCUITS: usize = 2;
const PREPARED_CIRCUITS: usize = 16;
const SPARE_CIRCUITS: usize = 2;
const PREPARE_CHANCE: f64 = 0.01;
const COVER_CHANCE: f64 = 0.05;
const BULK_THRESHOLD: usize = 8;
const MAX_IN_FLIGHT: usize = 128;
const MAX_UNANSWERED: usize = 32;
const MAX_UNANSWERED_POLLS: usize = 4;
const MAX_VISITORS: usize = 64;
const RECEIPT_THRESHOLD: usize = 100;
const CLEANING_TURNS: usize = 40;
const CALL_HOST_TURN: usize = 40;
const RECEIVE_FAILURE: usize = 4;
const SEND_FAILURE: usize = 1;
const MAX_FAILURES: usize = 8;
const MAX_SLOW_ANSWERS: usize = 60;
const SLOW_ANSWER: Duration = Duration::from_secs(8);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_REDIAL_DOUBLINGS: u32 = 4;
const LOCAL_BUFFER: usize = 4 * FRAME_SIZE;

#[derive(Clone, Copy)]
pub struct Pace {
    pub foreground: Duration,
    pub background: Duration,
    pub talking: Duration,
    pub bulk: Duration,
    pub retry: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            foreground: Duration::from_millis(250),
            background: Duration::from_secs(5),
            talking: Duration::from_secs(1),
            bulk: Duration::from_millis(25),
            retry: Duration::from_secs(10),
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
enum Route {
    Receive(String, usize),
    Send(String, u64),
}

impl Route {
    fn server(&self) -> &str {
        match self {
            Route::Receive(server, _) | Route::Send(server, _) => server,
        }
    }
}

#[derive(Clone, Copy)]
enum Job {
    Put(i64),
    Take,
    Cover,
}

enum Signal {
    Opened(Route),
    Closed(Route, usize),
    Answered(Route, Job, Response, Duration),
    Retry(i64),
    PeerOffline(String),
}

struct Circuit {
    requests: mpsc::Sender<(Request, Job)>,
    is_open: bool,
    unanswered: usize,
}

pub struct Relay {
    core: Arc<Core>,
    dialer: Arc<dyn Dialer>,
    pace: Pace,
    is_foreground: watch::Receiver<bool>,
    signals: mpsc::UnboundedSender<Signal>,
    circuits: HashMap<Route, Circuit>,
    exchanges: JoinSet<()>,
    hosted: HashMap<String, AbortHandle>,
    call_host: Option<AbortHandle>,
    to_prepare: VecDeque<i64>,
    redials: HashMap<String, u32>,
    senders: HashMap<(String, i64), Route>,
    acknowledged: HashMap<Route, Vec<u64>>,
    in_flight: HashMap<i64, Route>,
    contacts: HashMap<Address, i64>,
    instances: HashMap<String, u64>,
    is_receiving_bulk: bool,
    unsent_receipts: usize,
    turn: usize,
    takes: usize,
    failures: usize,
    slow_answers: usize,
}

pub async fn run(
    core: Arc<Core>,
    dialer: Arc<dyn Dialer>,
    pace: Pace,
    is_foreground: watch::Receiver<bool>,
) -> Result<()> {
    let (signals, mut incoming) = mpsc::unbounded_channel();
    let to_prepare = core.database.transact(|connection| {
        let mut recent = Vec::new();
        for conversation in database::conversations(connection)? {
            recent.extend(database::devices(connection, Some(conversation.id))?);
        }
        let recent = recent.iter().map(|device| device.id);
        Ok(recent.take(PREPARED_CIRCUITS).collect())
    })?;
    let mut relay = Relay {
        core,
        dialer,
        pace,
        is_foreground,
        signals,
        circuits: HashMap::new(),
        exchanges: JoinSet::new(),
        hosted: HashMap::new(),
        call_host: None,
        to_prepare,
        redials: HashMap::new(),
        senders: HashMap::new(),
        acknowledged: HashMap::new(),
        in_flight: HashMap::new(),
        contacts: HashMap::new(),
        instances: HashMap::new(),
        is_receiving_bulk: false,
        unsent_receipts: 0,
        turn: 0,
        takes: 0,
        failures: 0,
        slow_answers: 0,
    };

    let mut last = Instant::now();
    let mut interval = relay.tick()?;
    loop {
        tokio::select! {
            () = sleep_until(last + interval) => {
                last = Instant::now();
                interval = relay.tick()?;
            }
            Some(signal) = incoming.recv() => relay.handle(signal)?,
            Some(_) = relay.exchanges.join_next() => {}
            Ok(()) = relay.is_foreground.changed() => interval = relay.pace.foreground,
        }
    }
}

impl Relay {
    fn tick(&mut self) -> Result<Duration> {
        self.turn += 1;
        self.clean_up()?;
        let (servers, seeds, due) = self.core.database.transact(|connection| {
            Ok((
                database::read_servers(connection)?,
                database::hosted_seeds(connection)?,
                outbox::due(connection, MAX_UNANSWERED)?,
            ))
        })?;

        self.host(&seeds);
        for server in &servers {
            for lane in 0..RECEIVE_CIRCUITS {
                self.open(Route::Receive(server.clone(), lane));
            }
        }
        self.prepare_circuit()?;
        for row in &due {
            self.assign_sender(&row.server, row.contact);
        }
        for server in &servers {
            self.open_spare(server);
        }
        self.prepare_call_host();

        let has_received = self.turn.is_multiple_of(4) && self.take()?;
        if !has_received && !self.put(&due)? {
            self.take()?;
        }

        if self.core.is_talking() {
            return Ok(self.pace.talking);
        }
        if self.is_sending_bulk(&due) || self.is_receiving_bulk {
            return Ok(self.pace.bulk);
        }
        let is_foreground = *self.is_foreground.borrow();
        Ok(if is_foreground {
            self.pace.foreground
        } else {
            self.pace.background
        })
    }

    fn clean_up(&self) -> Result<()> {
        let is_thorough = self.turn.is_multiple_of(CLEANING_TURNS);
        let has_changed = self.core.database.transact(|connection| {
            let has_forgotten = database::forget_messages(connection)?;
            Ok(is_thorough && database::forget_expired(connection)? || has_forgotten)
        })?;
        if is_thorough {
            self.core.mailboxes.remove_expired();
        }
        if has_changed {
            self.core.listener.data_changed();
        }
        Ok(())
    }

    fn host(&mut self, seeds: &[(String, [u8; 32])]) {
        self.hosted.retain(|address, task| {
            let is_kept = seeds.iter().any(|(kept, _)| kept == address);
            if !is_kept {
                task.abort();
            }
            is_kept
        });
        for (address, seed) in seeds {
            if self.hosted.contains_key(address) {
                continue;
            }
            let hosting = host(
                self.core.mailboxes.clone(),
                self.dialer.clone(),
                *seed,
                self.pace.retry,
            );
            self.hosted
                .insert(address.clone(), self.exchanges.spawn(hosting));
        }
    }

    fn prepare_call_host(&mut self) {
        let is_foreground = *self.is_foreground.borrow();
        if !is_foreground || self.turn < CALL_HOST_TURN || self.core.has_call_host() {
            return;
        }
        let is_preparing = self
            .call_host
            .as_ref()
            .is_some_and(|task| !task.is_finished());
        if is_preparing {
            return;
        }
        let core = self.core.clone();
        let dialer = self.dialer.clone();
        let retry = self.pace.retry;
        self.call_host = Some(self.exchanges.spawn(async move {
            match call::Host::open(&*dialer).await {
                Ok(host) => core.keep_call_host(host),
                Err(_) => sleep(retry).await,
            }
        }));
    }

    fn is_sending_bulk(&self, due: &[outbox::Due]) -> bool {
        let is_sendable = |row: &&outbox::Due| {
            let route = self.senders.get(&(row.server.clone(), row.contact));
            route.is_some_and(|route| self.is_open(route))
        };
        due.iter().filter(is_sendable).count() > BULK_THRESHOLD
    }

    fn put(&mut self, due: &[outbox::Due]) -> Result<bool> {
        if self.in_flight.len() >= MAX_IN_FLIGHT {
            return Ok(false);
        }
        let ready = due.iter().find_map(|row| {
            let route = self.senders.get(&(row.server.clone(), row.contact))?;
            let is_ready = !self.in_flight.contains_key(&row.id) && self.is_open(route);
            is_ready.then(|| (row.id, route.clone()))
        });
        let Some((row, route)) = ready else {
            return Ok(false);
        };

        let (address, blob) = self
            .core
            .database
            .transact(|connection| outbox::load(connection, row))?;
        let is_sent = self.request(&route, Request::Put { address, blob }, Job::Put(row));
        if is_sent {
            self.in_flight.insert(row, route);
        }
        Ok(is_sent)
    }

    fn take(&mut self) -> Result<bool> {
        let mut open = self.idle_routes(|route| matches!(route, Route::Receive(..)));
        if open.is_empty() {
            return Ok(false);
        }
        open.sort();
        self.takes += 1;
        let route = open.swap_remove(self.takes % open.len());

        let keys = self.keys(&route)?;
        let waiting = self.acknowledged.entry(route.clone()).or_default();
        let acknowledged =
            waiting.split_off(waiting.len().saturating_sub(MAX_ACKNOWLEDGED));
        let request = Request::Take { keys, acknowledged };
        let is_sent = self.request(&route, request, Job::Take);

        if self.is_local(&route) || rand::random_bool(COVER_CHANCE) {
            self.send_cover();
        }
        Ok(is_sent)
    }

    fn send_cover(&mut self) {
        let open = self.idle_routes(|route| {
            matches!(route, Route::Send(..)) && !self.is_local(route)
        });
        if let Some(route) = open.choose(&mut rand::rng()) {
            let request = Request::Take {
                keys: Vec::new(),
                acknowledged: Vec::new(),
            };
            self.request(route, request, Job::Cover);
        }
    }

    fn idle_routes(&self, is_wanted: impl Fn(&Route) -> bool) -> Vec<Route> {
        self.circuits
            .iter()
            .filter(|(_, circuit)| circuit.is_open)
            .filter(|(_, circuit)| circuit.unanswered < MAX_UNANSWERED_POLLS)
            .filter(|(route, _)| is_wanted(route))
            .map(|(route, _)| route.clone())
            .collect()
    }

    fn keys(&mut self, route: &Route) -> Result<Vec<ReadKey>> {
        let Route::Receive(server, lane) = route else {
            return Ok(Vec::new());
        };
        let contacts = self
            .core
            .database
            .transact(|connection| database::contacts(connection))?;
        let mut keys = Vec::new();
        for contact in contacts {
            let own_lane = usize::from(contact.secret.0[0]) % RECEIVE_CIRCUITS;
            let is_read_here = contact.reads_at == *server
                || contact.moved_from.as_ref() == Some(server);
            if !is_read_here || own_lane != *lane {
                continue;
            }
            for key in contact.secret.read_keys(contact.side) {
                self.contacts.insert(address_of(&key), contact.id);
                keys.push(key);
            }
        }

        let parts = keys.len().div_ceil(MAX_KEYS).max(1);
        let part = rand::random_range(0..parts);
        Ok(keys
            .into_iter()
            .skip(part * MAX_KEYS)
            .take(MAX_KEYS)
            .collect())
    }

    fn handle(&mut self, signal: Signal) -> Result<()> {
        match signal {
            Signal::Opened(route) => {
                self.redials.remove(route.server());
                if let Some(circuit) = self.circuits.get_mut(&route) {
                    circuit.is_open = true;
                }
                if !self.shows_connection(&route) {
                    return Ok(());
                }
                self.failures = self.failures.saturating_sub(RECEIVE_FAILURE);
                self.core
                    .listener
                    .connection_changed(ConnectionStatus::Online);
            }
            Signal::Closed(route, failure) => self.close(route, failure)?,
            Signal::Retry(row) => {
                self.in_flight.remove(&row);
            }
            Signal::PeerOffline(server) => {
                let doublings = self.redials.entry(server).or_default();
                *doublings = (*doublings + 1).min(MAX_REDIAL_DOUBLINGS);
            }
            Signal::Answered(route, job, response, duration) => {
                if let Some(circuit) = self.circuits.get_mut(&route) {
                    circuit.unanswered = circuit.unanswered.saturating_sub(1);
                }
                if !self.is_local(&route) {
                    self.watch_speed(duration)?;
                }
                self.answer(route, job, response)?;
            }
        }
        Ok(())
    }

    fn close(&mut self, route: Route, failure: usize) -> Result<()> {
        self.failures += failure;
        if self.failures >= MAX_FAILURES {
            self.use_next_bridge()?;
        }

        self.circuits.remove(&route);
        self.acknowledged.remove(&route);
        self.in_flight.retain(|_, used| *used != route);
        self.senders.retain(|(_, contact), used| {
            if *used == route {
                self.to_prepare.push_back(*contact);
            }
            *used != route
        });

        let is_online = self
            .circuits
            .iter()
            .any(|(route, circuit)| circuit.is_open && self.shows_connection(route));
        if !is_online {
            let status = ConnectionStatus::Connecting { percent: 100 };
            self.core.listener.connection_changed(status);
        }
        Ok(())
    }

    fn watch_speed(&mut self, duration: Duration) -> Result<()> {
        if duration < SLOW_ANSWER {
            self.slow_answers = self.slow_answers.saturating_sub(1);
            return Ok(());
        }
        self.slow_answers += 1;
        if self.slow_answers >= MAX_SLOW_ANSWERS {
            self.use_next_bridge()?;
        }
        Ok(())
    }

    fn use_next_bridge(&mut self) -> Result<()> {
        self.failures = 0;
        self.slow_answers = 0;
        self.core.use_next_bridge(&*self.dialer)
    }

    fn answer(&mut self, route: Route, job: Job, response: Response) -> Result<()> {
        let server = route.server().to_owned();
        let known = self.instances.insert(server.clone(), response.instance);
        if known != Some(response.instance) {
            self.core.database.transact(|connection| {
                outbox::resend_after_restart(connection, &server, response.instance)
            })?;
        }

        match (job, response.outcome) {
            (Job::Put(row), Outcome::Stored) => {
                self.core.database.transact(|connection| {
                    outbox::mark_stored(connection, row, &server, response.instance)
                })?;
                self.in_flight.remove(&row);
                self.core.listener.data_changed();
            }
            (Job::Put(row), _) => {
                let signals = self.signals.clone();
                let delay = self.pace.retry;
                tokio::spawn(async move {
                    sleep(delay).await;
                    let _ = signals.send(Signal::Retry(row));
                });
            }
            (
                Job::Take,
                Outcome::Blob {
                    id,
                    address,
                    remaining,
                    blob,
                },
            ) => {
                self.is_receiving_bulk = remaining as usize > BULK_THRESHOLD;
                self.receive(route, id, address, &blob)?;
                if remaining == 0 || self.unsent_receipts >= RECEIPT_THRESHOLD {
                    self.send_receipts()?;
                }
            }
            (Job::Take, _) => self.is_receiving_bulk = false,
            (Job::Cover, _) => {}
        }
        Ok(())
    }

    fn receive(
        &mut self,
        route: Route,
        id: u64,
        address: Address,
        blob: &[u8],
    ) -> Result<()> {
        if let Some(contact) = self.contacts.get(&address) {
            match self.core.receive(*contact, blob) {
                Err(error @ (Error::Database(_) | Error::Storage)) => return Err(error),
                Err(_) | Ok(()) => self.unsent_receipts += 1,
            }
            self.core.reach_caller(&self.dialer);
            self.core.database.transact(|connection| {
                database::finish_move(connection, *contact, route.server())
            })?;
        }
        self.acknowledged.entry(route).or_default().push(id);
        Ok(())
    }

    fn send_receipts(&mut self) -> Result<()> {
        self.unsent_receipts = 0;
        self.core
            .database
            .transact(|connection| outbox::send_receipts(connection))
    }

    fn prepare_circuit(&mut self) -> Result<()> {
        if !rand::random_bool(PREPARE_CHANCE) {
            return Ok(());
        }
        let Some(id) = self.to_prepare.pop_front() else {
            return Ok(());
        };
        let contact = self
            .core
            .database
            .transact(|connection| database::contact(connection, id));
        if let Ok(contact) = contact {
            self.assign_sender(&contact.writes_to, id);
        }
        Ok(())
    }

    fn assign_sender(&mut self, server: &str, contact: i64) {
        let key = (server.to_owned(), contact);
        if self.senders.contains_key(&key) {
            return;
        }
        let spares = self.spares(server);
        let spare = spares.iter().find(|route| self.is_open(route));
        let route = spare.or(spares.first()).cloned().unwrap_or_else(|| {
            let route = Route::Send(server.to_owned(), rand::random());
            self.open(route.clone());
            route
        });
        self.senders.insert(key, route);
    }

    fn open_spare(&mut self, server: &str) {
        let is_online = (0..RECEIVE_CIRCUITS)
            .any(|lane| self.is_open(&Route::Receive(server.to_owned(), lane)));
        let is_shared = !self.hosted.contains_key(server);
        if is_shared && is_online && self.spares(server).len() < SPARE_CIRCUITS {
            self.open(Route::Send(server.to_owned(), rand::random()));
        }
    }

    fn spares(&self, server: &str) -> Vec<Route> {
        self.circuits
            .keys()
            .filter(|route| matches!(route, Route::Send(of, _) if of == server))
            .filter(|route| !self.senders.values().any(|used| used == *route))
            .cloned()
            .collect()
    }

    fn is_local(&self, route: &Route) -> bool {
        self.hosted.contains_key(route.server())
    }

    fn shows_connection(&self, route: &Route) -> bool {
        let reads_elsewhere = self
            .circuits
            .keys()
            .any(|open| matches!(open, Route::Receive(..)) && !self.is_local(open));
        !self.is_local(route) || !reads_elsewhere
    }

    fn is_open(&self, route: &Route) -> bool {
        self.circuits
            .get(route)
            .is_some_and(|circuit| circuit.is_open)
    }

    fn request(&mut self, route: &Route, request: Request, job: Job) -> bool {
        let Some(circuit) = self.circuits.get_mut(route) else {
            return false;
        };
        let is_sent = circuit.requests.try_send((request, job)).is_ok();
        circuit.unanswered += usize::from(is_sent);
        is_sent
    }

    fn open(&mut self, route: Route) {
        if self.circuits.contains_key(&route) {
            return;
        }
        let (requests, waiting) = mpsc::channel(1);
        self.circuits.insert(
            route.clone(),
            Circuit {
                requests,
                is_open: false,
                unanswered: 0,
            },
        );

        let dialer = self.dialer.clone();
        let signals = self.signals.clone();
        let retry = self.pace.retry;
        let offline_delay = self.redial_delay(&route);
        let mailboxes = self.is_local(&route).then(|| self.core.mailboxes.clone());
        self.exchanges.spawn(async move {
            let dialed = match mailboxes {
                Some(mailboxes) => Ok(connect_locally(mailboxes)),
                None => dialer.dial(route.server()).await,
            };
            let is_receiving = matches!(route, Route::Receive(..));
            let mut failure = if is_receiving { RECEIVE_FAILURE } else { 0 };
            match dialed {
                Ok(stream) => {
                    let _ = signals.send(Signal::Opened(route.clone()));
                    let result = exchange(stream, &route, waiting, &signals).await;
                    debug!("{route:?} closed: {result:?}");
                }
                Err(error) => {
                    debug!("{route:?} failed: {error}");
                    let is_peer_offline = matches!(error, Error::PeerOffline);
                    if is_peer_offline {
                        let server = route.server().to_owned();
                        let _ = signals.send(Signal::PeerOffline(server));
                    }
                    if !is_receiving && !is_peer_offline {
                        failure = SEND_FAILURE;
                    }
                    sleep(if is_peer_offline {
                        offline_delay
                    } else {
                        retry
                    })
                    .await;
                }
            }
            let _ = signals.send(Signal::Closed(route, failure));
        });
    }

    fn redial_delay(&self, route: &Route) -> Duration {
        if matches!(route, Route::Receive(..)) {
            return self.pace.retry;
        }
        let doublings = self
            .redials
            .get(route.server())
            .copied()
            .unwrap_or_default();
        self.pace.retry * 2u32.pow(doublings)
    }
}

fn connect_locally(mailboxes: Arc<Mailboxes>) -> Box<dyn Connection> {
    let (near, far) = duplex(LOCAL_BUFFER);
    tokio::spawn(async move { mailboxes.handle(far).await });
    Box::new(near)
}

async fn host(
    mailboxes: Arc<Mailboxes>,
    dialer: Arc<dyn Dialer>,
    seed: [u8; 32],
    retry: Duration,
) {
    loop {
        match dialer.host(&seed).await {
            Ok(service) => receive_visitors(&mailboxes, service).await,
            Err(error) => debug!("hosting failed: {error}"),
        }
        sleep(retry).await;
    }
}

async fn receive_visitors(mailboxes: &Arc<Mailboxes>, mut service: OnionService) {
    let mut visitors = JoinSet::new();
    loop {
        tokio::select! {
            stream = service.streams.next(), if visitors.len() < MAX_VISITORS => {
                let Some(stream) = stream else {
                    return;
                };
                let mailboxes = mailboxes.clone();
                visitors.spawn(async move { mailboxes.handle(stream).await });
            }
            Some(_) = visitors.join_next() => {}
        }
    }
}

async fn exchange(
    stream: Box<dyn Connection>,
    route: &Route,
    mut waiting: mpsc::Receiver<(Request, Job)>,
    signals: &mpsc::UnboundedSender<Signal>,
) -> Result<()> {
    let (mut reader, mut writer) = split(stream);
    let (sent, mut unanswered) = mpsc::channel(MAX_UNANSWERED);

    let write = async {
        while let Some((request, job)) = waiting.recv().await {
            write_frame(&mut writer, &request).await?;
            sent.send((job, Instant::now()))
                .await
                .map_err(|_| Error::Offline)?;
        }
        Err::<(), Error>(Error::Offline)
    };
    let read = async {
        while let Some((job, sent_at)) = unanswered.recv().await {
            let answer = timeout(ANSWER_TIMEOUT, read_frame(&mut reader)).await;
            let response = answer.map_err(|_| Error::Offline)??;
            let duration = sent_at.elapsed();
            debug!("{route:?} answered after {duration:?}");
            signals
                .send(Signal::Answered(route.clone(), job, response, duration))
                .map_err(|_| Error::Offline)?;
        }
        Err::<(), Error>(Error::Offline)
    };
    tokio::try_join!(write, read)?;
    Ok(())
}
