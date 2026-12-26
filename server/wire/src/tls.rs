// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use std::io::{Error, Result};
use std::sync::Arc;

use rcgen::{CertificateParams, KeyPair, PKCS_ML_DSA_65};
use rustls::client::Resumption;
use rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use rustls::crypto::aws_lc_rs::{default_provider, kx_group::X25519MLKEM768};
use rustls::crypto::{CryptoProvider, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::version::TLS13;
use rustls::{
    CertificateError, ClientConfig, ConnectionCommon, DigitallySignedStruct,
    PeerIncompatible, ServerConfig, SignatureScheme,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::client::TlsStream;
use tokio_rustls::{TlsAcceptor, TlsConnector};

const HOST: &str = "latchat";

pub fn create_acceptor() -> Result<(TlsAcceptor, Vec<u8>)> {
    let key = KeyPair::generate_for(&PKCS_ML_DSA_65).map_err(Error::other)?;
    let certificate = CertificateParams::new([HOST.to_owned()])
        .and_then(|parameters| parameters.self_signed(&key))
        .map_err(Error::other)?;
    let certificate = certificate.der().clone();

    let mut config = ServerConfig::builder_with_provider(post_quantum())
        .with_protocol_versions(&[&TLS13])
        .map_err(Error::other)?
        .with_no_client_auth()
        .with_single_cert(
            vec![certificate.clone()],
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .map_err(Error::other)?;
    // Tickets would link the connections of one client.
    config.send_tls13_tickets = 0;
    Ok((TlsAcceptor::from(Arc::new(config)), certificate.to_vec()))
}

pub async fn connect<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    // None for servers, because their onion address already authenticates them.
    expected_certificate: Option<Vec<u8>>,
) -> Result<TlsStream<S>> {
    let provider = post_quantum();
    let verifier = PinnedCertificate {
        expected: expected_certificate,
        provider: provider.clone(),
    };
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .map_err(Error::other)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    // Resuming would link the connections of one client.
    config.resumption = Resumption::disabled();

    let name = ServerName::try_from(HOST).map_err(Error::other)?;
    TlsConnector::from(Arc::new(config))
        .connect(name, stream)
        .await
}

pub fn challenge<T>(connection: &ConnectionCommon<T>) -> Result<[u8; 32]> {
    connection
        .export_keying_material([0; 32], b"latchat proof", None)
        .map_err(Error::other)
}

fn post_quantum() -> Arc<CryptoProvider> {
    Arc::new(CryptoProvider {
        // No classical group, so nobody can negotiate the post-quantum protection away.
        kx_groups: vec![X25519MLKEM768],
        ..default_provider()
    })
}

#[derive(Debug)]
struct PinnedCertificate {
    expected: Option<Vec<u8>>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedCertificate {
    fn verify_server_cert(
        &self,
        certificate: &CertificateDer,
        _: &[CertificateDer],
        _: &ServerName,
        _: &[u8],
        _: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        match &self.expected {
            Some(expected) if **expected != **certificate => {
                Err(CertificateError::UnknownIssuer.into())
            }
            _ => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer,
        _: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Err(PeerIncompatible::Tls12NotOffered.into())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, certificate, signature, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

    use super::*;

    #[tokio::test]
    async fn only_the_pinned_certificate_is_accepted() {
        let (acceptor, certificate) = create_acceptor().unwrap();
        let (_, other) = create_acceptor().unwrap();

        for (expected, is_accepted) in [
            (None, true),
            (Some(certificate), true),
            (Some(other), false),
        ] {
            let (near, far) = duplex(64 * 1024);
            let (accepted, connected) =
                tokio::join!(acceptor.accept(far), connect(near, expected));
            assert_eq!(connected.is_ok(), is_accepted);
            assert_eq!(accepted.is_ok(), is_accepted);
        }
    }

    #[tokio::test]
    async fn the_key_exchange_is_post_quantum() {
        let (acceptor, _) = create_acceptor().unwrap();
        let (near, far) = duplex(64 * 1024);
        let (accepted, connected) =
            tokio::join!(acceptor.accept(far), connect(near, None));
        let (mut accepted, mut connected) = (accepted.unwrap(), connected.unwrap());

        let group = connected.get_ref().1.negotiated_key_exchange_group();
        assert_eq!(group.unwrap().name(), X25519MLKEM768.name());

        assert_eq!(
            challenge(connected.get_ref().1).unwrap(),
            challenge(accepted.get_ref().1).unwrap(),
        );
        connected.write_all(b"hello").await.unwrap();
        connected.flush().await.unwrap();
        let mut received = [0; 5];
        accepted.read_exact(&mut received).await.unwrap();
        assert_eq!(&received, b"hello");
    }
}
