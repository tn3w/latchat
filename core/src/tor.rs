use std::fs::{remove_dir_all, remove_file};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use arti_client::config::pt::TransportConfigBuilder;
use arti_client::config::{
    BoolOrAuto, BridgeConfigBuilder, CfgPath, TorClientConfigBuilder,
};
use arti_client::{
    BootstrapBehavior, ErrorKind, HasKind, StreamPrefs, TorClient, TorClientConfig,
};
use async_trait::async_trait;
use futures::future::select_ok;
use futures::{FutureExt, Stream, StreamExt, future};
use rusqlite::OpenFlags;
use safelog::DisplayRedacted;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout, timeout_at};
use tor_cell::relaycell::msg::Connected;
use tor_config::{ExplicitOrAuto, Reconfigure};
use tor_guardmgr::{ExternalActivity, VanguardMode};
use tor_hscrypto::pk::{HsId, HsIdKey, HsIdKeypair};
use tor_hsservice::config::{OnionServiceConfigBuilder, TokenBucketConfig};
use tor_hsservice::{RendRequest, RunningOnionService};
use tor_keymgr::config::ArtiKeystoreKind;
use tor_llcrypto::pk::ed25519::{ExpandedKeypair, Keypair};
use tor_proto::stream::IncomingStreamRequest;
use tor_rtcompat::PreferredRuntime;

use crate::{ConnectionStatus, Error, Listener, Result};

pub const DEFAULT_SERVER: &str =
    "latchatu3pvrldfzhioxqqrxc55o2pk26q5uplcwl4yh565vfkez3fqd.onion";

const PORT: u16 = 80;
// Circuits over free bridges often need longer than the usual timeout.
const MIN_CIRCUIT_TIMEOUT_MILLISECONDS: i32 = 20000;
const DIAL_TIMEOUT: Duration = Duration::from_secs(60);
const SECOND_ATTEMPT_DELAY: Duration = Duration::from_secs(8);
const RETRY_DELAY: Duration = Duration::from_secs(5);
const DEAD_BRIDGE_TIMEOUT: Duration = Duration::from_secs(20);
const SLOW_BRIDGE_TIMEOUT: Duration = Duration::from_secs(60);
const BRIDGE_REACHED_PERCENT: u32 = 15;
// Limits replace puzzles, which services on phones do not ask for.
const VISITS_PER_SECOND: u32 = 1;
const MAX_VISITS_AT_ONCE: u32 = 20;
const MAX_STREAMS_PER_VISIT: u32 = 1;
const MAX_OPENING_VISITS: usize = 256;
const VISIT_TIMEOUT: Duration = Duration::from_secs(60);

pub trait Connection: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Connection for T {}

#[async_trait]
pub trait Dialer: Send + Sync {
    async fn bootstrap(&self, _listener: &Arc<dyn Listener>) -> Result<()> {
        Ok(())
    }

    fn use_bridges(&self, _bridges: &[String]) -> Result<()> {
        Ok(())
    }

    async fn dial(&self, server: &str) -> Result<Box<dyn Connection>>;

    async fn host(&self, seed: &[u8; 32]) -> Result<OnionService>;
}

pub struct Tor {
    client: Arc<TorClient<PreferredRuntime>>,
    is_bootstrapped: watch::Receiver<bool>,
    directory: PathBuf,
    lyrebird: String,
}

pub struct OnionService {
    pub address: String,
    pub streams: Pin<Box<dyn Stream<Item = Box<dyn Connection>> + Send>>,
    // Dropping it would end the service.
    pub _service: Option<Arc<RunningOnionService>>,
    pub _state: Option<ServiceState>,
}

// These files would show how many calls there were and when.
pub struct ServiceState(PathBuf);

impl Drop for ServiceState {
    fn drop(&mut self) {
        let _ = remove_dir_all(&self.0);
        let _ = remove_file(self.0.with_extension("lock"));
    }
}

fn keypair(seed: &[u8; 32]) -> HsIdKeypair {
    ExpandedKeypair::from(&Keypair::from_bytes(seed)).into()
}

pub fn address_of(seed: &[u8; 32]) -> String {
    let identity = HsIdKey::from(&keypair(seed)).id();
    identity.display_unredacted().to_string()
}

pub fn parse_address(address: &str) -> Result<String> {
    let identity: HsId = address.trim().parse().map_err(|_| Error::InvalidServer)?;
    Ok(identity.display_unredacted().to_string())
}

impl Tor {
    pub fn open(directory: &Path, lyrebird: &str, bridges: &[String]) -> Result<Self> {
        // Tor would also prefer earlier bridges to the chosen one.
        forget_traces(directory);
        let client = TorClient::builder()
            .config(configure(directory, lyrebird, bridges)?)
            .bootstrap_behavior(BootstrapBehavior::Manual)
            .create_unbootstrapped()?;
        let (finished, is_bootstrapped) = watch::channel(false);
        tokio::spawn(bootstrap(client.clone(), finished));
        Ok(Self {
            client,
            is_bootstrapped,
            directory: directory.to_owned(),
            lyrebird: lyrebird.to_owned(),
        })
    }

    async fn connect(&self, server: &str) -> Result<Box<dyn Connection>> {
        let mut preferences = StreamPrefs::new();
        // Shared circuits would let servers link the contacts of the user.
        preferences.new_isolation_group();
        preferences.connect_to_onion_services(BoolOrAuto::Explicit(true));
        let target = (server, PORT);
        match self.client.connect_with_prefs(target, &preferences).await {
            Ok(stream) => Ok(Box::new(stream)),
            Err(error) if is_peer_offline(&error) => Err(Error::PeerOffline),
            Err(error) => Err(error.into()),
        }
    }
}

// Tor writes its bridges into plain files, but only reads them when it starts.
pub fn forget_bridges(directory: &Path) {
    let _ = remove_file(directory.join("state/state/guards.json"));
    let _ = remove_file(directory.join("state/state/guards.tmp"));
    let _ = forget_bridge_descriptors(&directory.join("cache/dir.sqlite3"));
}

pub fn forget_traces(directory: &Path) {
    forget_bridges(directory);
    // Every service gets a new nickname, so this state is never used again.
    let _ = remove_dir_all(directory.join("state/hss"));
}

fn forget_bridge_descriptors(cache: &Path) -> rusqlite::Result<()> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE;
    let connection = rusqlite::Connection::open_with_flags(cache, flags)?;
    connection.pragma_update(None, "secure_delete", true)?;
    connection.execute("DELETE FROM BridgeDescs", [])?;
    Ok(())
}

fn is_peer_offline(error: &arti_client::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::OnionServiceNotFound
            | ErrorKind::OnionServiceNotRunning
            | ErrorKind::OnionServiceConnectionFailed
            // The service has not come to the meeting point in time.
            | ErrorKind::RemoteNetworkTimeout
    )
}

#[async_trait]
impl Dialer for Tor {
    async fn bootstrap(&self, listener: &Arc<dyn Listener>) -> Result<()> {
        let mut is_bootstrapped = self.is_bootstrapped.clone();
        let mut events = self.client.bootstrap_events();
        let watch = async {
            let mut reached = 0;
            let mut deadline = Instant::now() + DEAD_BRIDGE_TIMEOUT;
            while let Ok(Some(status)) = timeout_at(deadline, events.next()).await {
                let percent = (status.as_frac() * 100.0) as u32;
                listener.connection_changed(ConnectionStatus::Connecting { percent });
                if percent > reached {
                    reached = percent;
                    // A reached bridge can still need long to load the directory.
                    let patience = if percent < BRIDGE_REACHED_PERCENT {
                        DEAD_BRIDGE_TIMEOUT
                    } else {
                        SLOW_BRIDGE_TIMEOUT
                    };
                    deadline = Instant::now() + patience;
                }
            }
            Err(Error::Offline)
        };
        tokio::select! {
            finished = is_bootstrapped.wait_for(|is_done| *is_done) => {
                finished.map(|_| ()).map_err(|_| Error::Offline)
            }
            stalled = watch => stalled,
        }
    }

    fn use_bridges(&self, bridges: &[String]) -> Result<()> {
        let config = configure(&self.directory, &self.lyrebird, bridges)?;
        self.client
            .reconfigure(&config, Reconfigure::AllOrNothing)?;

        let active = parse_bridge(&bridges[0])?
            .build()
            .map_err(|_| Error::NoBridges)?;
        if let Ok(circuits) = self.client.circmgr() {
            // Tor may have marked the bridge as down after earlier failures.
            circuits.note_external_success(&active, ExternalActivity::DirCache);
        }
        Ok(())
    }

    async fn dial(&self, server: &str) -> Result<Box<dyn Connection>> {
        // Helps when the first attempt got a slow circuit.
        let second = async {
            sleep(SECOND_ATTEMPT_DELAY).await;
            self.connect(server).await
        };
        let fastest = select_ok([self.connect(server).boxed(), second.boxed()]);
        let dialed = timeout(DIAL_TIMEOUT, fastest).await;
        let (stream, _) = dialed.map_err(|_| Error::Offline)??;
        Ok(stream)
    }

    async fn host(&self, seed: &[u8; 32]) -> Result<OnionService> {
        let nickname = format!("latchat{:032x}", rand::random::<u128>());
        let config = OnionServiceConfigBuilder::default()
            .nickname(nickname.parse().map_err(|_| Error::Offline)?)
            .rate_limit_at_intro(Some(TokenBucketConfig::new(
                VISITS_PER_SECOND,
                MAX_VISITS_AT_ONCE,
            )))
            .max_concurrent_streams_per_circuit(MAX_STREAMS_PER_VISIT)
            .build()
            .map_err(|_| Error::Offline)?;
        let (service, requests) = self
            .client
            .launch_onion_service_with_hsid(config, keypair(seed))?
            .ok_or(Error::Offline)?;

        let streams = requests
            .map(|visit| async {
                // Silent visitors must not hold circuits.
                timeout(VISIT_TIMEOUT, receive_visit(visit)).await.ok()?
            })
            .buffer_unordered(MAX_OPENING_VISITS)
            .filter_map(future::ready);
        Ok(OnionService {
            address: address_of(seed),
            streams: Box::pin(streams),
            _service: Some(service),
            _state: Some(ServiceState(
                self.directory.join("state/hss").join(nickname),
            )),
        })
    }
}

async fn receive_visit(visit: RendRequest) -> Option<Box<dyn Connection>> {
    let request = visit.accept().await.ok()?.next().await?;
    let IncomingStreamRequest::Begin(begin) = request.request() else {
        return None;
    };
    if begin.port().get() != PORT {
        return None;
    }
    let stream = request.accept(Connected::new_empty()).await.ok()?;
    Some(Box::new(stream))
}

async fn bootstrap(
    client: Arc<TorClient<PreferredRuntime>>,
    finished: watch::Sender<bool>,
) {
    while client.bootstrap().await.is_err() {
        sleep(RETRY_DELAY).await;
    }
    let _ = finished.send(true);
}

pub fn check_bridges(bridges: &[String]) -> Result<()> {
    for line in bridges {
        parse_bridge(line)?.build().map_err(|_| Error::NoBridges)?;
    }
    Ok(())
}

fn parse_bridge(line: &str) -> Result<BridgeConfigBuilder> {
    line.parse().map_err(|_| Error::NoBridges)
}

fn configure(
    directory: &Path,
    lyrebird: &str,
    bridges: &[String],
) -> Result<TorClientConfig> {
    let active_bridge = bridges
        .first()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|address| address.parse().ok())
        .ok_or(Error::NoBridges)?;

    let mut builder = TorClientConfigBuilder::from_directories(
        directory.join("state"),
        directory.join("cache"),
    );
    builder
        .override_net_params()
        .insert("cbtmintimeout".into(), MIN_CIRCUIT_TIMEOUT_MILLISECONDS);
    builder.bridges().enabled(BoolOrAuto::Explicit(true));
    for line in bridges {
        builder.bridges().bridges().push(parse_bridge(line)?);
    }
    builder
        .path_rules()
        // Tor would otherwise choose among all bridges itself.
        .set_reachable_addrs(vec![active_bridge]);

    let mut transport = TransportConfigBuilder::default();
    transport
        .protocols(vec!["webtunnel".parse().map_err(|_| Error::NoBridges)?])
        .path(CfgPath::new_literal(lyrebird))
        .run_on_startup(true);
    builder.bridges().transports().push(transport);

    builder
        .vanguards()
        // Attackers could otherwise find the bridge of a phone that hosts a service.
        .mode(ExplicitOrAuto::Explicit(VanguardMode::Full));
    builder
        .storage()
        .keystore()
        .primary()
        // Keys belong in the encrypted database, not into the plain files of Tor.
        .kind(ExplicitOrAuto::Explicit(ArtiKeystoreKind::Ephemeral));
    // Android owns the folders above the app, which the check of Tor does not expect.
    if cfg!(target_os = "android") {
        builder.storage().permissions().dangerously_trust_everyone();
    }
    builder.build().map_err(|_| Error::NoBridges)
}
