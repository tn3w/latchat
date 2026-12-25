use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use latchat_wire::{
    Address, MAX_ACKNOWLEDGED, MAX_KEYS, Outcome, ReadKey, Request, Response, address_of,
    read_frame, write_frame,
};
use tokio::io::split;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tracing::debug;

use crate::tor::{Connection, Dialer};
use crate::{ConnectionStatus, Core, Error, Result, database, outbox};

const RECEIVE_CIRCUITS: usize = 2;
const PREPARED_CIRCUITS: usize = 16;
const PREPARE_CHANCE: f64 = 0.02;
const BULK_THRESHOLD: usize = 8;
const MAX_IN_FLIGHT: usize = 64;
const RECEIPT_THRESHOLD: usize = 100;
const MAX_UNANSWERED: usize = 16;
const MAX_FAILURES: usize = 3;
const MAX_SLOW_ANSWERS: usize = 30;
const SLOW_ANSWER: Duration = Duration::from_secs(8);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy)]
pub struct Pace {
    pub foreground: Duration,
    pub background: Duration,
    pub bulk: Duration,
    pub retry: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            foreground: Duration::from_millis(500),
            background: Duration::from_secs(10),
            bulk: Duration::from_millis(50),
            retry: Duration::from_secs(10),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Route {
    Receive(usize),
    Send(i64),
}

#[derive(Clone, Copy)]
enum Job {
    Put(i64),
    Take,
}

enum Signal {
    Opened(Route),
    Closed(Route),
    Answered(Route, Job, Response, Duration),
    Retry(i64),
}

struct Circuit {
    requests: mpsc::Sender<(Request, Job)>,
    is_open: bool,
}

pub struct Relay {
    core: Arc<Core>,
    dialer: Arc<dyn Dialer>,
    pace: Pace,
    is_foreground: watch::Receiver<bool>,
    signals: mpsc::UnboundedSender<Signal>,
    circuits: HashMap<Route, Circuit>,
    exchanges: JoinSet<()>,
    to_prepare: VecDeque<i64>,
    acknowledged: HashMap<Route, Vec<u64>>,
    in_flight: HashMap<i64, Route>,
    contacts: HashMap<Address, i64>,
    instance: Option<u64>,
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
        let conversations = database::conversations(connection)?;
        let recent = conversations
            .iter()
            .filter(|conversation| !conversation.is_group);
        Ok(recent
            .take(PREPARED_CIRCUITS)
            .map(|recent| recent.id)
            .collect())
    })?;
    let mut relay = Relay {
        core,
        dialer,
        pace,
        is_foreground,
        signals,
        circuits: HashMap::new(),
        exchanges: JoinSet::new(),
        to_prepare,
        acknowledged: HashMap::new(),
        in_flight: HashMap::new(),
        contacts: HashMap::new(),
        instance: None,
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
        for lane in 0..RECEIVE_CIRCUITS {
            self.open(Route::Receive(lane));
        }
        self.prepare_circuit();

        let due = self.core.database.transact(|connection| {
            outbox::due(connection, self.instance, 2 * MAX_IN_FLIGHT)
        })?;
        for row in &due {
            self.open(Route::Send(row.contact));
        }

        let has_received = self.turn.is_multiple_of(4) && self.take()?;
        if !has_received && !self.put(&due)? {
            self.take()?;
        }

        if due.len() > BULK_THRESHOLD || self.is_receiving_bulk {
            return Ok(self.pace.bulk);
        }
        let is_foreground = *self.is_foreground.borrow();
        Ok(if is_foreground {
            self.pace.foreground
        } else {
            self.pace.background
        })
    }

    fn put(&mut self, due: &[outbox::Due]) -> Result<bool> {
        if self.in_flight.len() >= MAX_IN_FLIGHT {
            return Ok(false);
        }
        let ready = due.iter().find(|row| {
            !self.in_flight.contains_key(&row.id)
                && self.is_open(Route::Send(row.contact))
        });
        let Some(row) = ready else {
            return Ok(false);
        };

        let route = Route::Send(row.contact);
        let (address, blob) = self
            .core
            .database
            .transact(|connection| outbox::load(connection, row.id))?;
        let is_sent =
            self.request(route, Request::Put { address, blob }, Job::Put(row.id));
        if is_sent {
            self.in_flight.insert(row.id, route);
        }
        Ok(is_sent)
    }

    fn take(&mut self) -> Result<bool> {
        self.takes += 1;
        let lane = self.takes % RECEIVE_CIRCUITS;
        let lanes =
            (0..RECEIVE_CIRCUITS).map(|offset| (lane + offset) % RECEIVE_CIRCUITS);
        let open = lanes
            .into_iter()
            .find(|lane| self.is_open(Route::Receive(*lane)));
        let Some(lane) = open else {
            return Ok(false);
        };

        let route = Route::Receive(lane);
        let keys = self.keys(lane)?;
        let waiting = self.acknowledged.entry(route).or_default();
        let acknowledged =
            waiting.split_off(waiting.len().saturating_sub(MAX_ACKNOWLEDGED));
        Ok(self.request(route, Request::Take { keys, acknowledged }, Job::Take))
    }

    fn keys(&mut self, lane: usize) -> Result<Vec<ReadKey>> {
        let contacts = self
            .core
            .database
            .transact(|connection| database::contacts(connection))?;
        let mut keys = Vec::new();
        for contact in contacts {
            if usize::from(contact.secret.0[0]) % RECEIVE_CIRCUITS != lane {
                continue;
            }
            for key in contact.secret.read_keys(contact.side) {
                self.contacts.insert(address_of(&key), contact.id);
                keys.push(key);
            }
        }

        let parts = keys.len().div_ceil(MAX_KEYS).max(1);
        let part = self.takes / RECEIVE_CIRCUITS % parts;
        Ok(keys
            .into_iter()
            .skip(part * MAX_KEYS)
            .take(MAX_KEYS)
            .collect())
    }

    fn handle(&mut self, signal: Signal) -> Result<()> {
        match signal {
            Signal::Opened(route) => {
                self.failures = self.failures.saturating_sub(1);
                if let Some(circuit) = self.circuits.get_mut(&route) {
                    circuit.is_open = true;
                }
                self.core
                    .listener
                    .connection_changed(ConnectionStatus::Online);
            }
            Signal::Closed(route) => self.close(route)?,
            Signal::Retry(row) => {
                self.in_flight.remove(&row);
            }
            Signal::Answered(route, job, response, duration) => {
                self.watch_speed(duration)?;
                self.answer(route, job, response)?;
            }
        }
        Ok(())
    }

    fn close(&mut self, route: Route) -> Result<()> {
        self.failures += 1;
        if self.failures >= MAX_FAILURES {
            self.use_next_bridge()?;
        }

        self.circuits.remove(&route);
        self.acknowledged.remove(&route);
        self.in_flight.retain(|_, used| *used != route);
        if let Route::Send(contact) = route {
            self.to_prepare.push_back(contact);
        }

        let is_online = self.circuits.values().any(|circuit| circuit.is_open);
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
        self.instance = Some(response.instance);
        match (job, response.outcome) {
            (Job::Put(row), Outcome::Stored) => {
                self.core.database.transact(|connection| {
                    outbox::mark_stored(connection, row, response.instance)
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

    fn prepare_circuit(&mut self) {
        if !rand::random_bool(PREPARE_CHANCE) {
            return;
        }
        if let Some(contact) = self.to_prepare.pop_front() {
            self.open(Route::Send(contact));
        }
    }

    fn is_open(&self, route: Route) -> bool {
        self.circuits
            .get(&route)
            .is_some_and(|circuit| circuit.is_open)
    }

    fn request(&self, route: Route, request: Request, job: Job) -> bool {
        let circuit = self.circuits.get(&route);
        circuit.is_some_and(|circuit| circuit.requests.try_send((request, job)).is_ok())
    }

    fn open(&mut self, route: Route) {
        if self.circuits.contains_key(&route) {
            return;
        }
        let (requests, waiting) = mpsc::channel(1);
        self.circuits.insert(
            route,
            Circuit {
                requests,
                is_open: false,
            },
        );

        let dialer = self.dialer.clone();
        let signals = self.signals.clone();
        let delay = self.pace.retry;
        self.exchanges.spawn(async move {
            match dialer.dial().await {
                Ok(stream) => {
                    let _ = signals.send(Signal::Opened(route));
                    let result = exchange(stream, route, waiting, &signals).await;
                    debug!("{route:?} closed: {result:?}");
                }
                Err(error) => {
                    debug!("{route:?} failed: {error}");
                    sleep(delay).await;
                }
            }
            let _ = signals.send(Signal::Closed(route));
        });
    }
}

async fn exchange(
    stream: Box<dyn Connection>,
    route: Route,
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
                .send(Signal::Answered(route, job, response, duration))
                .map_err(|_| Error::Offline)?;
        }
        Err::<(), Error>(Error::Offline)
    };
    tokio::try_join!(write, read)?;
    Ok(())
}
