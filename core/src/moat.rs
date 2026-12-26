// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use base64::prelude::{BASE64_STANDARD, Engine};
use reqwest::{Client, Proxy};
use rustls::{ClientConfig, RootCertStore};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::timeout;

use crate::{Error, Result};

const MOAT: &str = "https://bridges.torproject.org/moat";
// Domain fronting: censors only see a connection to a content network.
const FRONT: &str =
    "targets=https://1723079976.rsc.cdn77.org|www.cdn77.com+www.phpmyadmin.net";
const TIMEOUT: Duration = Duration::from_secs(60);
// The service currently shows the same word in every captcha.
const PLACEHOLDER_ANSWER: &str = "freedom";

#[derive(uniffi::Record)]
pub struct Captcha {
    pub image: Vec<u8>,
    pub challenge: String,
}

pub enum Bridges {
    Received(Vec<String>),
    NeedsCaptcha(Captcha),
}

#[derive(Deserialize)]
struct Answer {
    data: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    #[serde(default)]
    image: String,
    #[serde(default)]
    challenge: String,
    #[serde(default)]
    bridges: Option<Vec<String>>,
}

pub struct Moat {
    client: Client,
    _transport: Child,
}

impl Moat {
    pub async fn open(directory: &Path, lyrebird: &str) -> Result<Self> {
        let mut transport = Command::new(lyrebird)
            .env("TOR_PT_MANAGED_TRANSPORT_VER", "1")
            .env("TOR_PT_CLIENT_TRANSPORTS", "meek_lite")
            .env("TOR_PT_STATE_LOCATION", directory.join("moat"))
            .env("TOR_PT_EXIT_ON_STDIN_CLOSE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let address = timeout(TIMEOUT, listening_address(&mut transport))
            .await
            .map_err(|_| Error::Moat)??;

        let proxy = Proxy::all(format!("socks5h://{address}"))?.basic_auth(FRONT, "\0");
        let client = Client::builder()
            .proxy(proxy)
            .timeout(TIMEOUT)
            .tls_backend_preconfigured(trusted_roots())
            .build()?;
        Ok(Self {
            client,
            _transport: transport,
        })
    }

    pub async fn request_bridges(&self) -> Result<Bridges> {
        let challenge = self.fetch().await?.challenge;
        let bridges = self.solve(&challenge, PLACEHOLDER_ANSWER).await?;
        if !bridges.is_empty() {
            return Ok(Bridges::Received(bridges));
        }

        let Entry {
            image, challenge, ..
        } = self.fetch().await?;
        let image = BASE64_STANDARD.decode(image).map_err(|_| Error::Moat)?;
        Ok(Bridges::NeedsCaptcha(Captcha { image, challenge }))
    }

    async fn fetch(&self) -> Result<Entry> {
        let request = json!({
            "version": "0.1.0",
            "type": "client-transports",
            "supported": ["webtunnel"],
        });
        self.post("fetch", request).await
    }

    pub async fn solve(&self, challenge: &str, solution: &str) -> Result<Vec<String>> {
        let request = json!({
            "id": "2",
            "version": "0.1.0",
            "type": "moat-solution",
            "transport": "webtunnel",
            "challenge": challenge,
            "solution": solution,
            "qrcode": "false",
        });
        let bridges = self
            .post("check", request)
            .await?
            .bridges
            .unwrap_or_default();
        Ok(bridges
            .into_iter()
            .filter(|line| line.starts_with("webtunnel "))
            .collect())
    }

    async fn post(&self, path: &str, request: Value) -> Result<Entry> {
        let response = self
            .client
            .post(format!("{MOAT}/{path}"))
            .header("Content-Type", "application/vnd.api+json")
            .body(json!({ "data": [request] }).to_string())
            .send()
            .await?;
        let answer: Answer = response.error_for_status()?.json().await?;
        answer.data.into_iter().next().ok_or(Error::Moat)
    }
}

async fn listening_address(transport: &mut Child) -> Result<String> {
    let output = transport.stdout.take().ok_or(Error::Moat)?;
    let mut lines = BufReader::new(output).lines();
    while let Some(line) = lines.next_line().await? {
        if let Some(address) = line.strip_prefix("CMETHOD meek_lite socks5 ") {
            let address = address.to_owned();
            // The transport would block once nobody reads its output.
            tokio::spawn(
                async move { while let Ok(Some(_)) = lines.next_line().await {} },
            );
            return Ok(address);
        }
    }
    Err(Error::Moat)
}

fn trusted_roots() -> ClientConfig {
    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("the provider supports TLS 1.3")
        .with_root_certificates(roots)
        .with_no_client_auth()
}
