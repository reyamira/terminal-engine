use std::{borrow::Cow, path::Path, sync::Arc};

use anyhow::{Context, anyhow, ensure};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty, Limited};
use hyper::{Request, StatusCode, client::conn::http1};
use hyper_util::rt::TokioIo;
use iroh_relay::tls::default_provider;
use rustls::{
    ClientConfig, RootCertStore,
    client::{WebPkiServerVerifier, danger::ServerCertVerifier},
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject},
    sign::CertifiedKey,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use url::{Host, Url};

use super::{DEADLINE, Result, state};

const BODY_LIMIT: usize = 4096;

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Deployment {
    pub(super) probe_url: String,
    pub(super) custom_ca: bool,
    pub(super) certificate_sha256: String,
}

pub(super) fn validate_url(value: &str) -> Result<Url> {
    // Check the original authority and path before URL parsing can normalize them.
    let (scheme, remainder) = value.split_once("://").ok_or_else(invalid_url)?;
    let (authority, path) = remainder.split_once('/').ok_or_else(invalid_url)?;
    ensure!(
        scheme.eq_ignore_ascii_case("https")
            && !authority.is_empty()
            && !authority.contains('@')
            && path == "healthz"
            && !value.chars().any(|character| {
                character.is_control() || character.is_whitespace() || character == '\\'
            }),
        invalid_url()
    );
    let target = Url::parse(value).map_err(|_| invalid_url())?;
    ensure!(
        target.scheme() == "https"
            && target.host().is_some()
            && target.username().is_empty()
            && target.password().is_none()
            && target.path() == "/healthz"
            && target.query().is_none()
            && target.fragment().is_none(),
        invalid_url()
    );
    ensure!(target.port() != Some(0), "probe port must not be zero");
    Ok(target)
}

fn invalid_url() -> anyhow::Error {
    anyhow!("probe URL must be https://HOST[:PORT]/healthz without credentials")
}

fn hostname(target: &Url) -> Cow<'_, str> {
    match target.host().expect("validated probe URL has a host") {
        Host::Domain(host) => Cow::Borrowed(host),
        Host::Ipv4(host) => Cow::Owned(host.to_string()),
        Host::Ipv6(host) => Cow::Owned(host.to_string()),
    }
}

fn certificates(pem: &[u8]) -> Result<Vec<CertificateDer<'static>>> {
    let chain = CertificateDer::pem_slice_iter(pem)
        .collect::<std::result::Result<Vec<_>, _>>()
        .context("TLS certificate PEM is invalid")?;
    ensure!(!chain.is_empty(), "TLS certificate is missing");
    Ok(chain)
}

fn certificate_fingerprint(certificate: &[u8]) -> String {
    hex::encode(Sha256::digest(certificate))
}

pub(super) fn fingerprint(pem: &[u8]) -> Result<String> {
    let leaf = CertificateDer::pem_slice_iter(pem)
        .next()
        .transpose()
        .context("TLS certificate PEM is invalid")?
        .context("TLS certificate is missing")?;
    Ok(certificate_fingerprint(leaf.as_ref()))
}

fn deployment(directory: &Path) -> Result<Deployment> {
    serde_json::from_slice(&state::read(&directory.join("deployment.json"), false)?)
        .map_err(|_| anyhow!("deployment metadata is invalid"))
}

fn roots(directory: &Path, custom_ca: bool) -> Result<RootCertStore> {
    let mut roots = RootCertStore::empty();
    if custom_ca {
        for certificate in certificates(&state::read(&directory.join("ca.crt"), false)?)? {
            roots
                .add(certificate)
                .context("TLS trust certificate is invalid")?;
        }
    } else {
        let native = rustls_native_certs::load_native_certs();
        // Native stores can contain unsupported entries alongside usable roots.
        roots.add_parsable_certificates(native.certs);
    }
    ensure!(
        !roots.is_empty(),
        "TLS trust store has no usable certificates"
    );
    Ok(roots)
}

pub(super) fn validate(directory: &Path) -> Result<()> {
    let record = deployment(directory)?;
    let target = validate_url(&record.probe_url)?;
    let chain = certificates(&state::read(&directory.join("relay.crt"), false)?)?;
    let key_pem = state::read(&directory.join("relay.key"), true)?;
    let key = PrivateKeyDer::from_pem_slice(&key_pem).context("TLS private key PEM is invalid")?;
    let provider = default_provider();
    let identity = CertifiedKey::from_der(chain, key, &provider)
        .context("TLS certificate and private key are invalid")?;
    // Reject providers that cannot prove the key match as well as mismatched keys.
    identity
        .keys_match()
        .context("TLS certificate and private key do not match")?;
    let verifier = WebPkiServerVerifier::builder_with_provider(
        Arc::new(roots(directory, record.custom_ca)?),
        provider,
    )
    .build()
    .context("TLS trust verifier is invalid")?;
    let host = hostname(&target);
    let server_name = ServerName::try_from(host.as_ref()).context("probe hostname is invalid")?;
    verifier
        .verify_server_cert(
            &identity.cert[0],
            &identity.cert[1..],
            &server_name,
            &[],
            UnixTime::now(),
        )
        .context("offline TLS identity validation failed")?;
    Ok(())
}

pub(super) async fn probe(directory: &Path) -> Result<()> {
    tokio::time::timeout(DEADLINE, probe_inner(directory))
        .await
        .context("relay network health probe timed out")?
}

async fn probe_inner(directory: &Path) -> Result<()> {
    let record = deployment(directory)?;
    let target = validate_url(&record.probe_url)?;
    let config = ClientConfig::builder_with_provider(default_provider())
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots(directory, record.custom_ca)?)
        .with_no_client_auth();
    let host = hostname(&target);
    // Connect directly: no proxy environment or redirect handling is involved.
    let socket = TcpStream::connect((host.as_ref(), target.port_or_known_default().unwrap()))
        .await
        .context("could not connect to relay health endpoint")?;
    let server_name =
        ServerName::try_from(host.into_owned()).context("probe hostname is invalid")?;
    let stream = TlsConnector::from(Arc::new(config))
        .connect(server_name, socket)
        .await
        .context("relay health TLS handshake failed")?;
    let leaf = stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|chain| chain.first())
        .context("relay health endpoint did not send a certificate")?;
    ensure!(
        certificate_fingerprint(leaf.as_ref()) == record.certificate_sha256,
        "health probe reached a different certificate"
    );
    // Authenticate the release before HTTP can send any request bytes.
    let (mut sender, connection) = http1::Builder::new()
        .max_buf_size(8192)
        .handshake(TokioIo::new(stream))
        .await?;
    let request = Request::builder()
        .method("GET")
        .uri("/healthz")
        .header(
            "Host",
            &target[url::Position::BeforeHost..url::Position::AfterPort],
        )
        .header("Connection", "close")
        .body(Empty::<Bytes>::new())?;
    let exchange = async {
        let response = sender.send_request(request).await?;
        ensure!(
            response.status() == StatusCode::OK,
            "relay network health probe failed"
        );
        let body = Limited::new(response.into_body(), BODY_LIMIT)
            .collect()
            .await
            .map_err(|_| anyhow!("relay health response is invalid or exceeds 4096 bytes"))?
            .to_bytes();
        let status: serde_json::Value = serde_json::from_slice(&body)
            .map_err(|_| anyhow!("relay health response is not valid JSON"))?;
        ensure!(
            status.get("status").and_then(|status| status.as_str()) == Some("ok"),
            "relay network health probe failed"
        );
        Ok(())
    };
    tokio::pin!(connection);
    tokio::pin!(exchange);
    tokio::select! {
        biased;
        result = &mut exchange => result,
        result = &mut connection => {
            result.context("relay health HTTP connection failed")?;
            // A clean close can leave the complete response buffered for the reader.
            exchange.await
        }
    }
}

#[cfg(test)]
mod tests;
