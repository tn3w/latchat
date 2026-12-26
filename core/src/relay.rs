// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use latchat_server::Mailboxes;
use latchat_wire::proof::{Proof, Puzzle};
use latchat_wire::{
    Address, MAX_ACKNOWLEDGED, MAX_KEYS, Outcome, ReadKey, Request, Response, address_of,
    read_frame, tls, write_frame,
};
use rand::seq::IndexedRandom;
use tokio::io::{duplex, split};
use tokio::sync::{mpsc, watch};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tracing::debug;

use crate::database::Servers;
use crate::tor::{Connection, Dialer, OnionService};
use crate::{ConnectionStatus, Core, Error, Result, call, database, groups, outbox};

// Messages still arrive while one of the circuits is slow or being replaced.
const RECEIVE_CIRCUITS: usize = 2;
const PREPARED_CIRCUITS: usize = 16;
const SPARE_CIRCUITS: usize = 2;
const PREPARE_CHANCE: f64 = 0.02;
const SAME_CIRCUIT_CHANCE: f64 = 0.9;
const MAX_IN_FLIGHT: usize = 128;
const MAX_UNANSWERED: usize = 32;
// Less than the whole line, so one silent server cannot stop the traffic to others.
const MAX_UNANSWERED_PER_CIRCUIT: usize = 3;
// Some bridges carry only 15 KB/s. More frames would queue for seconds and delay calls.
const MAX_FRAMES_UNDERWAY: usize = 5;
const MAX_VISITORS: usize = 256;
const MAX_FAILURES: usize = 2;
// The price of an empty server, which names its real price only in its first answer.
const USUAL_EFFORT: u32 = 16;
// A hostile server must not be able to drain the battery.
const MAX_EFFORT: u32 = 4096;
const MAX_EFFORT_ELSEWHERE: u32 = 256;
const MAX_REDIAL_DOUBLINGS: u32 = 4;
// Up to 85 minutes. Strangers in a group choose these servers and would otherwise see all
// the time whether the phone is online.
const MAX_DISTRUSTED_DOUBLINGS: u32 = 9;
// How often a late receipt gets the chance to be sent within its mean delay. The delay
// has no memory, so a phone that comes online does not send everything at once.
const LATE_CHANCES: u32 = 120;
const NUMBER_CHANCE: f64 = 0.1;
const LOCAL_BUFFER: usize = 64 * 1024;
const CALL_SLOWDOWN: u32 = 4;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(15);
const BRIDGE_CHANGE_PAUSE: Duration = Duration::from_secs(3 * 60);
const UNUSED_CIRCUIT_LIFETIME: Duration = Duration::from_secs(3 * 60);
const LEAVING_DELAY: Duration = Duration::from_secs(3 * 60);
const CALL_START_DELAY: Duration = Duration::from_secs(15);
const CALL_END_DELAY: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
pub struct Pace {
    pub receive: Duration,
    pub send: Duration,
    pub bulk: Duration,
    pub background_receive: Duration,
    pub background_send: Duration,
    pub visit: Duration,
    pub receipt: Duration,
    pub late_receipt: Duration,
    pub resend: Duration,
    pub warm_up: Duration,
    pub retry: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            receive: Duration::from_secs(1),
            send: Duration::from_millis(500),
            // Slower than contacts read, or texts would wait behind a file on the server.
            bulk: Duration::from_millis(1250),
            background_receive: Duration::from_secs(10),
            background_send: Duration::from_secs(20),
            visit: Duration::from_secs(10),
            receipt: Duration::from_secs(30),
            late_receipt: Duration::from_secs(2 * 60 * 60),
            resend: Duration::from_secs(30),
            warm_up: Duration::from_secs(8),
            retry: Duration::from_secs(10),
        }
    }
}

fn jitter(mean: Duration) -> Duration {
    mean.mul_f64(rand::random_range(0.5..1.5))
}

#[derive(Clone, Copy)]
enum Beat {
    Receive(usize),
    Send,
    Visit,
}

// Hides the moment when the app is left or a call starts and ends.
struct Delayed {
    is_on: bool,
    changes_at: Option<Instant>,
}

impl Delayed {
    fn new(is_on: bool) -> Self {
        Self {
            is_on,
            changes_at: None,
        }
    }

    fn follow(&mut self, wanted: bool, delay: Duration) -> bool {
        if wanted == self.is_on {
            self.changes_at = None;
            return self.is_on;
        }
        let planned = Instant::now() + jitter(delay);
        if Instant::now() >= *self.changes_at.get_or_insert(planned) {
            self.is_on = wanted;
            self.changes_at = None;
        }
        self.is_on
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

    fn is_receiving(&self) -> bool {
        matches!(self, Route::Receive(..))
    }
}

#[derive(Debug)]
enum Job {
    Put(i64),
    Take,
    Cover,
}

enum Signal {
    Opened(Route, Option<[u8; 32]>),
    Solved(Route, Puzzle, Proof),
    Closed(Route, bool),
    Answered(Route, Job, Response),
    Retry(i64),
    PeerFailed(String),
}

struct Circuit {
    requests: mpsc::Sender<(Request, Job)>,
    is_open: bool,
    unanswered: usize,
    instance: Option<u64>,
    price: u32,
    puzzle: Option<Puzzle>,
    proof: Option<Proof>,
    used_at: Instant,
}

impl Circuit {
    fn end(&mut self) {
        self.requests = mpsc::channel(1).0;
        self.is_open = false;
    }
}

pub struct Relay {
    core: Arc<Core>,
    dialer: Arc<dyn Dialer>,
    pace: Pace,
    is_foreground: watch::Receiver<bool>,
    is_active: Delayed,
    is_talking: Delayed,
    signals: mpsc::UnboundedSender<Signal>,
    servers: Servers,
    circuits: HashMap<Route, Circuit>,
    exchanges: JoinSet<()>,
    is_solving: bool,
    hosts: HashMap<String, AbortHandle>,
    call_host: Option<AbortHandle>,
    to_prepare: VecDeque<i64>,
    redials: HashMap<String, u32>,
    senders: HashMap<(String, i64), Route>,
    acknowledged: HashMap<Route, Vec<u64>>,
    in_flight: HashMap<i64, Route>,
    paused_until: HashMap<i64, Instant>,
    contacts: HashMap<Address, i64>,
    second_lane_at: Instant,
    warmed_up_at: Instant,
    receipts_at: Option<Instant>,
    late_receipts_at: Instant,
    takes: usize,
    failures: usize,
    bridge_worked: bool,
    bridge_changed_at: Instant,
}

pub async fn run(
    core: Arc<Core>,
    dialer: Arc<dyn Dialer>,
    pace: Pace,
    is_foreground: watch::Receiver<bool>,
) -> Result<()> {
    let (signals, mut incoming) = mpsc::unbounded_channel();
    let mut relay = Relay::new(core, dialer, pace, is_foreground, signals)?;
    let now = Instant::now();
    // Independent random clocks and cover frames hide from observers when somebody chats.
    let mut beats = [Beat::Receive(0), Beat::Receive(1), Beat::Send, Beat::Visit]
        .map(|beat| (now, beat));
    loop {
        let (due_at, beat) = beats
            .iter_mut()
            .min_by_key(|(due_at, _)| *due_at)
            .expect("there is always a next beat");
        tokio::select! {
            () = sleep_until(*due_at) => {
                relay.play(*beat)?;
                *due_at = Instant::now() + jitter(relay.interval(*beat));
            }
            Some(signal) = incoming.recv() => relay.handle(signal)?,
            Some(_) = relay.exchanges.join_next() => {}
            Ok(()) = relay.is_foreground.changed() => {
                for (due_at, beat) in &mut beats {
                    let next = Instant::now() + jitter(relay.interval(*beat));
                    *due_at = next.min(*due_at);
                }
            }
        }
    }
}

impl Relay {
    fn new(
        core: Arc<Core>,
        dialer: Arc<dyn Dialer>,
        pace: Pace,
        is_foreground: watch::Receiver<bool>,
        signals: mpsc::UnboundedSender<Signal>,
    ) -> Result<Self> {
        let to_prepare = core.database.transact(|connection| {
            let mut recent = Vec::new();
            for conversation in database::conversations(connection)? {
                recent.extend(database::devices(connection, Some(conversation.id))?);
            }
            let recent = recent.iter().map(|device| device.id);
            Ok(recent.take(PREPARED_CIRCUITS).collect())
        })?;
        let now = Instant::now();
        let is_active = Delayed::new(*is_foreground.borrow());
        Ok(Self {
            core,
            dialer,
            pace,
            is_foreground,
            is_active,
            is_talking: Delayed::new(false),
            signals,
            servers: Servers::default(),
            circuits: HashMap::new(),
            exchanges: JoinSet::new(),
            is_solving: false,
            hosts: HashMap::new(),
            call_host: None,
            to_prepare,
            redials: HashMap::new(),
            senders: HashMap::new(),
            acknowledged: HashMap::new(),
            in_flight: HashMap::new(),
            paused_until: HashMap::new(),
            contacts: HashMap::new(),
            second_lane_at: now + jitter(pace.warm_up),
            warmed_up_at: now + jitter(pace.warm_up * 2),
            receipts_at: Some(now),
            late_receipts_at: now + jitter(pace.late_receipt / LATE_CHANCES),
            takes: 0,
            failures: 0,
            bridge_worked: false,
            bridge_changed_at: now,
        })
    }

    fn interval(&mut self, beat: Beat) -> Duration {
        let is_foreground = *self.is_foreground.borrow();
        let opening_delay = if is_foreground {
            Duration::ZERO
        } else {
            LEAVING_DELAY
        };
        let is_active = self.is_active.follow(is_foreground, opening_delay);

        let is_talking = self.core.is_talking();
        let call_delay = if is_talking {
            CALL_START_DELAY
        } else {
            CALL_END_DELAY
        };
        let slowdown = if self.is_talking.follow(is_talking, call_delay) {
            CALL_SLOWDOWN
        } else {
            1
        };
        match (beat, is_active) {
            (Beat::Visit, _) => self.pace.visit,
            (Beat::Receive(_), true) => self.pace.receive * slowdown,
            (Beat::Send, true) => self.pace.send * slowdown,
            (Beat::Receive(_), false) => self.pace.background_receive,
            (Beat::Send, false) => self.pace.background_send,
        }
    }

    fn play(&mut self, beat: Beat) -> Result<()> {
        self.servers = self.core.database.transact(database::servers)?;
        self.host()?;
        for server in self.servers.hosted.clone() {
            for lane in 0..RECEIVE_CIRCUITS {
                let route = Route::Receive(server.clone(), lane);
                self.open(route.clone());
                self.take(&route)?;
            }
        }
        match beat {
            Beat::Receive(lane) => self.receive_or_cover(lane),
            Beat::Send => self.send_or_cover(),
            Beat::Visit => self.visit(),
        }
    }

    fn receive_or_cover(&mut self, lane: usize) -> Result<()> {
        if lane == 0 || Instant::now() >= self.second_lane_at {
            for server in self.servers.shared.clone() {
                self.open(Route::Receive(server, lane));
            }
        }
        if self.is_line_full() {
            return Ok(());
        }

        let mut idle = self
            .idle_routes(|route| matches!(route, Route::Receive(_, of) if *of == lane));
        idle.sort();
        self.takes += 1;
        let route = idle.get(self.takes / RECEIVE_CIRCUITS % idle.len().max(1));
        let has_taken = match route {
            Some(route) => self.take(route)?,
            None => false,
        };
        if !has_taken {
            self.send_cover();
        }
        Ok(())
    }

    fn send_or_cover(&mut self) -> Result<()> {
        self.close_unused_circuits();
        if self
            .receipts_at
            .is_some_and(|due_at| Instant::now() >= due_at)
        {
            self.receipts_at = None;
            self.core.database.transact(outbox::send_prompt_receipts)?;
        }
        self.send_late()?;

        let due = self
            .core
            .database
            .transact(|connection| outbox::due(connection, MAX_UNANSWERED))?;
        let mut has_opened = false;
        for row in &due {
            has_opened = self.assign_sender(&row.server, row.contact)?;
            // Many new circuits at once would show that somebody writes to a group.
            if has_opened {
                break;
            }
        }
        if Instant::now() >= self.warmed_up_at {
            if !has_opened {
                self.prepare_circuits()?;
            }
            self.prepare_call_host();
        }

        let (local, remote): (Vec<_>, Vec<_>) = due
            .into_iter()
            .filter(|row| !self.is_paused(row.contact))
            .partition(|row| self.servers.is_hosted(&row.server));
        // These frames never leave the phone, so they need no clock.
        while self.put(&local)? {}
        if !self.is_line_full() && !self.put(&remote)? {
            self.send_cover();
        }
        Ok(())
    }

    fn send_late(&mut self) -> Result<()> {
        if Instant::now() < self.late_receipts_at {
            return Ok(());
        }
        let delay = self.pace.late_receipt;
        self.late_receipts_at = Instant::now() + jitter(delay / LATE_CHANCES);
        let chance = 1.0 / f64::from(LATE_CHANCES);
        self.core.database.transact(|connection| {
            outbox::send_late_receipts(connection, chance, delay / 2)?;
            groups::tell_a_number(connection, NUMBER_CHANCE)
        })
    }

    fn visit(&mut self) -> Result<()> {
        for server in self.servers.visited.clone() {
            let route = Route::Receive(server, 0);
            self.open(route.clone());
            self.take(&route)?;
        }
        Ok(())
    }

    fn close_unused_circuits(&mut self) {
        for (route, circuit) in &mut self.circuits {
            let is_known = self.servers.is_known(route.server());
            let is_idle = circuit.is_open && circuit.unanswered == 0;
            let is_old = circuit.used_at.elapsed() > UNUSED_CIRCUIT_LIFETIME;
            if !is_known && is_idle && is_old {
                circuit.end();
            }
        }
    }

    fn host(&mut self) -> Result<()> {
        let seeds = self.core.database.transact(database::hosted_seeds)?;
        self.hosts.retain(|address, task| {
            let is_kept = seeds.iter().any(|(kept, _)| kept == address);
            if !is_kept {
                task.abort();
            }
            is_kept
        });
        if seeds.is_empty() {
            return Ok(());
        }

        let contacts = self.core.database.transact(database::contacts)?;
        let expected: HashSet<Address> = contacts
            .iter()
            .flat_map(database::Contact::shared_addresses)
            .collect();
        for (address, seed) in seeds {
            let mailboxes = self.core.hosted_mailboxes(&address)?;
            // Without puzzles, strangers could otherwise fill the memory of the phone.
            mailboxes.accept_only(expected.clone());
            if !self.hosts.contains_key(&address) {
                let hosting = host(mailboxes, self.dialer.clone(), seed, self.pace.retry);
                self.hosts.insert(address, self.exchanges.spawn(hosting));
            }
        }
        Ok(())
    }

    fn prepare_call_host(&mut self) {
        let is_preparing = self
            .call_host
            .as_ref()
            .is_some_and(|task| !task.is_finished());
        // The circuits of another host would compete with a running call. One right
        // after it would show who has called.
        let is_needed = *self.is_foreground.borrow()
            && !self.is_talking.is_on
            && self.core.call().is_none()
            && self.core.call_host().is_none();
        if is_preparing || !is_needed {
            return;
        }
        let core = self.core.clone();
        let dialer = self.dialer.clone();
        let retry = self.pace.retry;
        self.call_host = Some(self.exchanges.spawn(async move {
            match call::Host::open(&*dialer).await {
                Ok(host) => *core.call_host() = Some(host),
                Err(_) => sleep(retry).await,
            }
        }));
    }

    fn put(&mut self, due: &[outbox::Due]) -> Result<bool> {
        if self.in_flight.len() >= MAX_IN_FLIGHT {
            return Ok(false);
        }
        let ready = due.iter().find_map(|row| {
            let route = self.senders.get(&(row.server.clone(), row.contact))?;
            let circuit = self.circuits.get(route)?;
            let is_ready = circuit.is_open
                && circuit.proof.is_some()
                && has_room(circuit)
                && !self.in_flight.contains_key(&row.id);
            is_ready.then(|| (row.id, row.contact, route.clone()))
        });
        let Some((row, contact, route)) = ready else {
            return Ok(false);
        };

        let (address, blob) = self
            .core
            .database
            .transact(|connection| outbox::load(connection, row))?;
        let Some(proof) = self.take_proof(&route) else {
            return Ok(false);
        };
        let request = Request::Put {
            address,
            proof,
            blob,
        };
        let is_sent = self.request(&route, request, Job::Put(row));
        if is_sent {
            self.in_flight.insert(row, route);
            // Texts keep the pace of the file, or the server could tell them apart.
            if due.iter().any(|row| row.contact == contact && row.is_bulk) {
                self.pause(contact);
            }
        }
        Ok(is_sent)
    }

    fn pause(&mut self, contact: i64) {
        let slowdown = if self.is_talking.is_on {
            CALL_SLOWDOWN
        } else {
            1
        };
        let until = Instant::now() + jitter(self.pace.bulk * slowdown);
        self.paused_until.insert(contact, until);
    }

    fn is_paused(&self, contact: i64) -> bool {
        self.paused_until
            .get(&contact)
            .is_some_and(|until| Instant::now() < *until)
    }

    fn take_proof(&mut self, route: &Route) -> Option<Proof> {
        let circuit = self.circuits.get_mut(route)?;
        let Some(puzzle) = &mut circuit.puzzle else {
            return circuit.proof;
        };
        puzzle.number += 1;
        puzzle.effort = circuit.price;
        let proof = circuit.proof.take();
        self.solve_next();
        proof
    }

    // One at a time, so a server that asks for much cannot use the whole processor.
    fn solve_next(&mut self) {
        if self.is_solving {
            return;
        }
        let unsolved = self.circuits.iter().filter(|(route, circuit)| {
            !route.is_receiving() && circuit.is_open && circuit.proof.is_none()
        });
        let cheapest = unsolved
            .filter_map(|(route, circuit)| {
                Some((route, circuit.puzzle?, circuit.used_at))
            })
            .min_by_key(|(_, puzzle, used_at)| (puzzle.effort, Reverse(*used_at)));
        let Some((route, puzzle, _)) = cheapest else {
            return;
        };

        self.is_solving = true;
        let route = route.clone();
        let signals = self.signals.clone();
        self.exchanges.spawn_blocking(move || {
            let _ = signals.send(Signal::Solved(route, puzzle, puzzle.solve()));
        });
    }

    fn adapt_puzzle(&mut self, route: &Route, effort: u32) {
        // Contacts choose the other servers, so those get less work out of the phone.
        let limit = if self.servers.is_shared(route.server()) {
            MAX_EFFORT
        } else {
            MAX_EFFORT_ELSEWHERE
        };
        let Some(circuit) = self.circuits.get_mut(route) else {
            return;
        };
        // Rounding keeps a server from raising the price in thousands of small steps.
        circuit.price = match effort.min(limit) {
            0 => 0,
            effort => effort.next_power_of_two(),
        };
        // Proofs are also valid for lower prices.
        if let Some(puzzle) = &mut circuit.puzzle
            && puzzle.effort < circuit.price
        {
            puzzle.effort = circuit.price;
            circuit.proof = None;
            self.solve_next();
        }
    }

    fn keep_proof(&mut self, route: &Route, puzzle: Puzzle, proof: Proof) {
        self.is_solving = false;
        if let Some(circuit) = self.circuits.get_mut(route)
            && circuit.puzzle == Some(puzzle)
        {
            circuit.proof = Some(proof);
        }
        self.solve_next();
    }

    fn take(&mut self, route: &Route) -> Result<bool> {
        let is_idle = self
            .circuits
            .get(route)
            .is_some_and(|circuit| circuit.is_open && has_room(circuit));
        if !is_idle {
            return Ok(false);
        }
        let keys = self.keys(route)?;
        let waiting = self.acknowledged.entry(route.clone()).or_default();
        let acknowledged =
            waiting.split_off(waiting.len().saturating_sub(MAX_ACKNOWLEDGED));
        let request = Request::Take { keys, acknowledged };
        Ok(self.request(route, request, Job::Take))
    }

    fn send_cover(&mut self) {
        let idle = self.idle_routes(|route| !route.is_receiving());
        // Real frames follow each other on one circuit, so cover has to do the same.
        let route = if rand::random_bool(SAME_CIRCUIT_CHANCE) {
            idle.iter().max_by_key(|route| {
                self.circuits.get(route).map(|circuit| circuit.used_at)
            })
        } else {
            idle.choose(&mut rand::rng())
        };
        if let Some(route) = route {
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
            .filter(|(route, _)| {
                self.servers.is_shared(route.server()) && is_wanted(route)
            })
            .filter(|(_, circuit)| circuit.is_open && has_room(circuit))
            .map(|(route, _)| route.clone())
            .collect()
    }

    fn keys(&mut self, route: &Route) -> Result<Vec<ReadKey>> {
        let Route::Receive(server, lane) = route else {
            return Ok(Vec::new());
        };
        let (contacts, decoys) = self.core.database.transact(|connection| {
            Ok((
                database::contacts(connection)?,
                database::decoy_secret(connection)?,
            ))
        })?;
        let lanes = if self.servers.is_known(server) {
            RECEIVE_CIRCUITS
        } else {
            1
        };
        let mut keys = Vec::new();
        for contact in contacts {
            let is_read_here = contact.reads_at == *server
                || contact.moved_from.as_ref() == Some(server);
            if !is_read_here || contact.id as usize % lanes != *lane {
                continue;
            }
            for key in contact.read_keys() {
                self.contacts.insert(address_of(&key), contact.id);
                keys.push(key);
            }
        }

        // Decoys hide the number of contacts from the server.
        let size = keys.len().max(1).next_multiple_of(MAX_KEYS);
        let reader = format!("{server} {lane}");
        keys.extend(decoys.decoy_keys(&reader).take(size - keys.len()));
        let part = rand::random_range(0..size / MAX_KEYS);
        let mut chosen: Vec<ReadKey> = keys
            .into_iter()
            .skip(part * MAX_KEYS)
            .take(MAX_KEYS)
            .collect();
        // The order must not reveal which keys are real.
        chosen.sort_unstable();
        Ok(chosen)
    }

    fn handle(&mut self, signal: Signal) -> Result<()> {
        match signal {
            Signal::Opened(route, challenge) => self.mark_open(&route, challenge),
            Signal::Solved(route, puzzle, proof) => {
                self.keep_proof(&route, puzzle, proof);
            }
            Signal::Closed(route, is_failure) => self.close(route, is_failure)?,
            Signal::Retry(row) => {
                self.in_flight.remove(&row);
            }
            Signal::PeerFailed(server) => self.count_failure(&server),
            Signal::Answered(route, job, response) => {
                self.answer(route, job, response)?;
            }
        }
        Ok(())
    }

    fn count_failure(&mut self, server: &str) {
        let limit = if self.servers.is_distrusted(server) {
            MAX_DISTRUSTED_DOUBLINGS
        } else {
            MAX_REDIAL_DOUBLINGS
        };
        let doublings = self.redials.entry(server.to_owned()).or_default();
        *doublings = (*doublings + 1).min(limit);
    }

    fn mark_open(&mut self, route: &Route, challenge: Option<[u8; 32]>) {
        if !self.servers.is_distrusted(route.server()) {
            self.redials.remove(route.server());
        }
        let is_shared = self.servers.is_shared(route.server());
        // Only contacts know the other servers, so those ask for no puzzles.
        let effort = if is_shared { USUAL_EFFORT } else { 0 };
        if let Some(circuit) = self.circuits.get_mut(route) {
            circuit.is_open = true;
            circuit.price = effort;
            circuit.puzzle = challenge.map(|challenge| Puzzle {
                challenge,
                number: 0,
                effort,
            });
            circuit.proof = challenge.is_none().then(Proof::default);
        }
        self.solve_next();
        if !self.shows_connection(route) {
            return;
        }
        self.failures = 0;
        self.bridge_worked = true;
        self.core
            .listener
            .connection_changed(ConnectionStatus::Online);
    }

    fn close(&mut self, route: Route, is_failure: bool) -> Result<()> {
        let closed = self.circuits.remove(&route);
        let reads_shared = self.circuits.iter().any(|(route, circuit)| {
            circuit.is_open
                && route.is_receiving()
                && self.servers.is_shared(route.server())
        });
        // The server of a contact must not push the user from bridge to bridge.
        let is_telling = self.servers.is_shared(route.server())
            || self.servers.shared.is_empty() && !self.has_open_circuits();
        if is_failure && is_telling {
            self.failures += 1;
            self.change_bridge()?;
        }
        if closed.is_some_and(|circuit| circuit.is_open)
            && route.is_receiving()
            && !reads_shared
        {
            // Circuits that return together would show that they belong to one user.
            let now = Instant::now();
            self.second_lane_at = now + jitter(self.pace.warm_up);
            self.warmed_up_at = now + jitter(self.pace.warm_up * 2);
        }

        self.acknowledged.remove(&route);
        self.in_flight.retain(|_, used| *used != route);
        let is_shared = self.servers.is_shared(route.server());
        self.senders.retain(|(_, contact), used| {
            if *used == route && is_shared {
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

    fn change_bridge(&mut self) -> Result<()> {
        let is_too_early =
            self.bridge_worked && self.bridge_changed_at.elapsed() < BRIDGE_CHANGE_PAUSE;
        if self.failures < MAX_FAILURES || is_too_early {
            return Ok(());
        }
        self.failures = 0;
        self.bridge_worked = false;
        self.bridge_changed_at = Instant::now();
        self.core.use_next_bridge(&*self.dialer)
    }

    fn answer(&mut self, route: Route, job: Job, response: Response) -> Result<()> {
        if let Some(circuit) = self.circuits.get_mut(&route) {
            circuit.unanswered = circuit.unanswered.saturating_sub(1);
            let known = circuit.instance.replace(response.instance);
            self.adapt_puzzle(&route, response.effort);
            if known != Some(response.instance) {
                self.resend_after_restart(&route, response.instance)?;
            }
        }

        let is_distrusted = self.servers.is_distrusted(route.server());
        match (job, response.outcome) {
            (Job::Put(row), Outcome::Stored) => {
                self.redials.remove(route.server());
                self.core.database.transact(|connection| {
                    let server = route.server();
                    outbox::mark_stored(connection, row, server, response.instance)
                })?;
                self.in_flight.remove(&row);
                self.core.listener.data_changed();
            }
            (Job::Put(row), Outcome::Unpaid) if !is_distrusted => {
                self.in_flight.remove(&row);
            }
            (Job::Put(row), _) => {
                if is_distrusted {
                    self.count_failure(route.server());
                }
                let signals = self.signals.clone();
                let delay = self.redial_delay(route.server());
                tokio::spawn(async move {
                    sleep(delay).await;
                    let _ = signals.send(Signal::Retry(row));
                });
            }
            (Job::Take, Outcome::Blob { id, address, blob }) => {
                self.receive(&route, id, address, &blob)?;
                if self.servers.is_hosted(route.server()) {
                    self.take(&route)?;
                }
            }
            (Job::Take | Job::Cover, _) => {}
        }
        // The next visit then waits longer than the one before.
        if is_distrusted
            && route.is_receiving()
            && let Some(circuit) = self.circuits.get_mut(&route)
        {
            circuit.end();
        }
        Ok(())
    }

    fn resend_after_restart(&mut self, route: &Route, instance: u64) -> Result<()> {
        let sender = self.senders.iter().find(|(_, used)| *used == route);
        let Some(((server, contact), _)) = sender else {
            return Ok(());
        };
        // Sending to all contacts at once would show that they belong to one user.
        // Strangers could otherwise pretend to restart again and again.
        let delay = jitter(if self.servers.is_distrusted(server) {
            self.pace.late_receipt
        } else {
            self.pace.resend
        });
        self.core.database.transact(|connection| {
            outbox::resend_after_restart(connection, *contact, server, instance, delay)
        })
    }

    fn receive(
        &mut self,
        route: &Route,
        id: u64,
        address: Address,
        blob: &[u8],
    ) -> Result<()> {
        if let Some(contact) = self.contacts.get(&address) {
            match self.core.receive(*contact, blob) {
                Err(error) if error.is_storage() => return Err(error),
                Err(error) => debug!("ignored a blob: {error}"),
                // Repeats are confirmed later, or a server could repeat old messages to
                // see which mailbox the answer goes to.
                Ok(false) => {}
                Ok(true) => {
                    let planned = Instant::now() + jitter(self.pace.receipt);
                    self.receipts_at.get_or_insert(planned);
                }
            }
            self.core.reach_caller(&self.dialer);
            self.core.database.transact(|connection| {
                database::finish_move(connection, *contact, route.server())
            })?;
        }
        self.acknowledged.entry(route.clone()).or_default().push(id);
        Ok(())
    }

    fn prepare_circuits(&mut self) -> Result<()> {
        for server in self.servers.shared.clone() {
            let is_online = (0..RECEIVE_CIRCUITS)
                .any(|lane| self.is_open(&Route::Receive(server.clone(), lane)));
            if is_online && self.spares(&server).len() < SPARE_CIRCUITS {
                self.open(Route::Send(server, rand::random()));
            }
        }

        // Opening all circuits at once would show that they belong to one user.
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
        match contact {
            Ok(contact) if self.servers.is_shared(&contact.writes_to) => {
                self.assign_sender(&contact.writes_to, id).map(|_| ())
            }
            Err(error) if error.is_storage() => Err(error),
            _ => Ok(()),
        }
    }

    fn assign_sender(&mut self, server: &str, contact: i64) -> Result<bool> {
        let key = (server.to_owned(), contact);
        if self.senders.contains_key(&key) {
            return Ok(false);
        }
        let spares = self.spares(server);
        let spare = spares.iter().find(|route| self.is_open(route));
        let spare = spare.or(spares.first()).cloned();
        let opens = spare.is_none();
        let route = spare.unwrap_or_else(|| {
            let route = Route::Send(server.to_owned(), rand::random());
            self.open(route.clone());
            route
        });
        self.senders.insert(key, route.clone());
        let circuit = self.circuits.get(&route);
        if let Some(instance) = circuit.and_then(|circuit| circuit.instance) {
            self.resend_after_restart(&route, instance)?;
        }
        Ok(opens)
    }

    fn spares(&self, server: &str) -> Vec<Route> {
        self.circuits
            .keys()
            .filter(|route| !route.is_receiving() && route.server() == server)
            .filter(|route| !self.senders.values().any(|used| used == *route))
            .cloned()
            .collect()
    }

    fn shows_connection(&self, route: &Route) -> bool {
        let reads_elsewhere = self
            .circuits
            .keys()
            .any(|open| open.is_receiving() && !self.servers.is_hosted(open.server()));
        !self.servers.is_hosted(route.server()) || !reads_elsewhere
    }

    fn is_open(&self, route: &Route) -> bool {
        self.circuits
            .get(route)
            .is_some_and(|circuit| circuit.is_open)
    }

    fn has_open_circuits(&self) -> bool {
        self.circuits.iter().any(|(route, circuit)| {
            circuit.is_open
                && !circuit.requests.is_closed()
                && !self.servers.is_hosted(route.server())
        })
    }

    // Cover counts like real frames, so skipping one reveals nothing. Frames to other
    // servers do not count: a contact could name a silent one to stop the traffic.
    fn is_line_full(&self) -> bool {
        let shared = self.circuits.iter().filter(|(route, circuit)| {
            self.servers.is_shared(route.server()) && !circuit.requests.is_closed()
        });
        let underway: usize = shared.map(|(_, circuit)| circuit.unanswered).sum();
        underway >= MAX_FRAMES_UNDERWAY
    }

    fn request(&mut self, route: &Route, request: Request, job: Job) -> bool {
        let Some(circuit) = self.circuits.get_mut(route) else {
            return false;
        };
        let is_sent = circuit.requests.try_send((request, job)).is_ok();
        if is_sent {
            circuit.unanswered += 1;
            circuit.used_at = Instant::now();
        }
        is_sent
    }

    fn redial_delay(&self, server: &str) -> Duration {
        let doublings = self.redials.get(server).copied().unwrap_or_default();
        self.pace.retry * 2u32.pow(doublings)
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
                instance: None,
                price: 0,
                puzzle: None,
                proof: None,
                used_at: Instant::now(),
            },
        );

        let dialer = self.dialer.clone();
        let signals = self.signals.clone();
        let retry = self.pace.retry;
        let failure_delay = self.redial_delay(route.server());
        let is_distrusted = self.servers.is_distrusted(route.server());
        let mailboxes = self
            .servers
            .is_hosted(route.server())
            .then(|| self.core.hosted_mailboxes(route.server()));
        self.exchanges.spawn(async move {
            let dialed = match mailboxes {
                Some(mailboxes) => {
                    mailboxes.map(|mailboxes| (connect_locally(mailboxes), None))
                }
                None => connect(&*dialer, route.server()).await,
            };
            let is_failure = dialed
                .as_ref()
                .is_err_and(|error| !matches!(error, Error::PeerOffline));
            let was_open = dialed.is_ok();
            let result = match dialed {
                Ok((stream, challenge)) => {
                    let _ = signals.send(Signal::Opened(route.clone(), challenge));
                    exchange(stream, &route, waiting, &signals).await
                }
                Err(error) => Err(error),
            };
            debug!("{route:?} closed: {result:?}");
            let has_peer_failed =
                matches!(result, Err(Error::PeerOffline)) || is_distrusted && was_open;
            let delay = if has_peer_failed {
                let _ = signals.send(Signal::PeerFailed(route.server().to_owned()));
                failure_delay
            } else {
                retry
            };
            sleep(delay).await;
            let _ = signals.send(Signal::Closed(route, is_failure));
        });
    }
}

fn has_room(circuit: &Circuit) -> bool {
    circuit.unanswered < MAX_UNANSWERED_PER_CIRCUIT
        && circuit.requests.capacity() > 0
        && !circuit.requests.is_closed()
}

async fn connect(
    dialer: &dyn Dialer,
    server: &str,
) -> Result<(Box<dyn Connection>, Option<[u8; 32]>)> {
    let stream = dialer.dial(server).await?;
    // The bridge has worked by now. If this counted against it, a server could push the
    // user from bridge to bridge.
    let connected = timeout(HANDSHAKE_TIMEOUT, tls::connect(stream, None)).await;
    let stream = connected
        .map_err(|_| Error::PeerOffline)?
        .map_err(|_| Error::PeerOffline)?;
    let challenge = tls::challenge(stream.get_ref().1)?;
    Ok((Box::new(stream), Some(challenge)))
}

fn connect_locally(mailboxes: Arc<Mailboxes>) -> Box<dyn Connection> {
    let (near, far) = duplex(LOCAL_BUFFER);
    tokio::spawn(async move { mailboxes.handle(far, None).await });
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
                visitors.spawn(async move { mailboxes.welcome(stream).await });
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
            debug!("{route:?} answered after {:?}", sent_at.elapsed());
            signals
                .send(Signal::Answered(route.clone(), job, response))
                .map_err(|_| Error::Offline)?;
        }
        Err::<(), Error>(Error::Offline)
    };
    tokio::try_join!(write, read)?;
    Ok(())
}
