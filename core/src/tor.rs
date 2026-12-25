use std::fs::remove_dir_all;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use arti_client::config::pt::TransportConfigBuilder;
use arti_client::config::{
    BoolOrAuto, BridgeConfigBuilder, CfgPath, TorClientConfigBuilder,
};
use arti_client::{StreamPrefs, TorClient, TorClientConfig};
use async_trait::async_trait;
use futures::{Stream, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::timeout;
use tor_cell::relaycell::msg::Connected;
use tor_config::ExplicitOrAuto;
use tor_guardmgr::VanguardMode;
use tor_hsservice::config::OnionServiceConfigBuilder;
use tor_hsservice::{RunningOnionService, handle_rend_requests};
use tor_keymgr::config::ArtiKeystoreKind;
use tor_proto::stream::IncomingStreamRequest;
use tor_rtcompat::PreferredRuntime;

use crate::{ConnectionStatus, Error, Listener, Result};

pub const SERVER: &str = "latchatu3pvrldfzhioxqqrxc55o2pk26q5uplcwl4yh565vfkez3fqd.onion";

const PORT: u16 = 80;
const DIAL_TIMEOUT: Duration = Duration::from_secs(90);
const PUBLISH_TIMEOUT: Duration = Duration::from_secs(120);

pub trait Connection: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Connection for T {}

#[async_trait]
pub trait Dialer: Send + Sync {
    async fn dial(&self) -> Result<Box<dyn Connection>>;
}

pub struct Tor {
    client: Arc<TorClient<PreferredRuntime>>,
}

pub struct CallService {
    pub address: String,
    pub streams: std::pin::Pin<Box<dyn Stream<Item = Box<dyn Connection>> + Send>>,
    _service: Arc<RunningOnionService>,
}

impl Tor {
    pub async fn connect(
        directory: &Path,
        lyrebird: &str,
        bridges: &[String],
        listener: &Arc<dyn Listener>,
    ) -> Result<Self> {
        let _ = remove_dir_all(directory.join("state/hss"));
        let config = configure(directory, lyrebird, bridges)?;
        let client = TorClient::builder()
            .config(config)
            .create_unbootstrapped()?;

        let mut events = client.bootstrap_events();
        let progress = async {
            while let Some(status) = events.next().await {
                let percent = (status.as_frac() * 100.0) as u32;
                listener.connection_changed(ConnectionStatus::Connecting { percent });
            }
            std::future::pending().await
        };
        tokio::select! {
            result = client.bootstrap() => result?,
            () = progress => {}
        }
        Ok(Self { client })
    }

    pub async fn connect_to(&self, onion: &str) -> Result<Box<dyn Connection>> {
        let mut preferences = StreamPrefs::new();
        preferences.new_isolation_group();
        preferences.connect_to_onion_services(BoolOrAuto::Explicit(true));
        let connecting = self.client.connect_with_prefs((onion, PORT), &preferences);
        let stream = timeout(DIAL_TIMEOUT, connecting)
            .await
            .map_err(|_| Error::Offline)??;
        Ok(Box::new(stream))
    }

    pub async fn host_call(&self) -> Result<CallService> {
        let nickname = format!("call{:032x}", rand::random::<u128>());
        let config = OnionServiceConfigBuilder::default()
            .nickname(nickname.parse().map_err(|_| Error::Offline)?)
            .build()
            .map_err(|_| Error::Offline)?;
        let (service, requests) = self
            .client
            .launch_onion_service(config)?
            .ok_or(Error::Offline)?;

        let mut events = service.status_events();
        let reachable = async {
            while let Some(status) = events.next().await {
                if status.state().is_fully_reachable() {
                    return Ok(());
                }
            }
            Err(Error::Offline)
        };
        timeout(PUBLISH_TIMEOUT, reachable)
            .await
            .map_err(|_| Error::Offline)??;

        let address = service.onion_address().ok_or(Error::Offline)?;
        let address = safelog::DisplayRedacted::display_unredacted(&address).to_string();
        let streams = handle_rend_requests(requests).filter_map(|request| async {
            let IncomingStreamRequest::Begin(begin) = request.request() else {
                return None;
            };
            if begin.port().get() != PORT {
                return None;
            }
            let stream = request.accept(Connected::new_empty()).await.ok()?;
            Some(Box::new(stream) as Box<dyn Connection>)
        });
        Ok(CallService {
            address,
            streams: Box::pin(streams),
            _service: service,
        })
    }
}

#[async_trait]
impl Dialer for Tor {
    async fn dial(&self) -> Result<Box<dyn Connection>> {
        self.connect_to(SERVER).await
    }
}

fn configure(
    directory: &Path,
    lyrebird: &str,
    bridges: &[String],
) -> Result<TorClientConfig> {
    if bridges.is_empty() {
        return Err(Error::NoBridges);
    }

    let mut builder = TorClientConfigBuilder::from_directories(
        directory.join("state"),
        directory.join("cache"),
    );
    builder.bridges().enabled(BoolOrAuto::Explicit(true));
    for line in bridges {
        let bridge: BridgeConfigBuilder = line.parse().map_err(|_| Error::NoBridges)?;
        builder.bridges().bridges().push(bridge);
    }

    let mut transport = TransportConfigBuilder::default();
    transport
        .protocols(vec!["webtunnel".parse().map_err(|_| Error::NoBridges)?])
        .path(CfgPath::new_literal(lyrebird))
        .run_on_startup(true);
    builder.bridges().transports().push(transport);

    builder
        .vanguards()
        .mode(ExplicitOrAuto::Explicit(VanguardMode::Full));
    builder
        .storage()
        .keystore()
        .primary()
        .kind(ExplicitOrAuto::Explicit(ArtiKeystoreKind::Ephemeral));
    if cfg!(target_os = "android") {
        builder.storage().permissions().dangerously_trust_everyone();
    }
    builder.build().map_err(|_| Error::NoBridges)
}
