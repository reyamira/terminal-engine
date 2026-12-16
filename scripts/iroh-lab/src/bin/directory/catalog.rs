use anyhow::{Result, ensure};
use iroh::{EndpointId, SecretKey, Signature};
use serde::{Deserialize, Serialize};

const DOMAIN: &[u8] = b"terminal-engine/private-directory/v1\0";

/// Only stable IDs and freshness data cross the directory boundary.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    pub device: EndpointId,
    pub sessions: Vec<String>,
    pub revision: u64,
    pub expires: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedCatalog {
    pub catalog: Catalog,
    signature: Signature,
}

fn message(catalog: &Catalog) -> Result<Vec<u8>> {
    let mut bytes = DOMAIN.to_vec();
    serde_json::to_writer(&mut bytes, catalog)?;
    Ok(bytes)
}

impl SignedCatalog {
    pub fn sign(key: &SecretKey, catalog: Catalog) -> Result<Self> {
        ensure!(key.public() == catalog.device, "wrong signing host");
        let signature = key.sign(&message(&catalog)?);
        Ok(Self { catalog, signature })
    }

    pub fn verify(&self, trusted_host: EndpointId, now: u64, floor: u64) -> Result<()> {
        ensure!(self.catalog.device == trusted_host, "untrusted host");
        trusted_host.verify(&message(&self.catalog)?, &self.signature)?;
        ensure!(self.catalog.expires > now, "stale catalog");
        ensure!(self.catalog.revision >= floor, "replayed catalog");
        ensure!(self.catalog.revision > 0, "invalid revision");
        Ok(())
    }
}

/// The caller supplies the clock. No freshness timer or network activity is needed.
#[derive(Default)]
pub struct View {
    current: Option<SignedCatalog>,
}

impl View {
    pub fn accept(&mut self, signed: SignedCatalog, host: EndpointId, now: u64) -> Result<bool> {
        let floor = self.current.as_ref().map_or(0, |c| c.catalog.revision);
        signed.verify(host, now, floor)?;
        if let Some(current) = &self.current {
            if signed.catalog.revision == current.catalog.revision {
                ensure!(signed.catalog == current.catalog, "conflicting revision");
                return Ok(false);
            }
        }
        self.current = Some(signed);
        Ok(true)
    }

    pub fn current(&self, now: u64) -> Option<&Catalog> {
        self.current
            .as_ref()
            .filter(|c| c.catalog.expires > now)
            .map(|c| &c.catalog)
    }
}

pub fn assert_policy(key: &SecretKey, first: &SignedCatalog, now: u64) -> Result<()> {
    let host = key.public();
    let mut view = View::default();
    ensure!(view.accept(first.clone(), host, now)?);
    ensure!(
        !view.accept(first.clone(), host, now)?,
        "duplicate changed view"
    );
    let mut tampered = first.clone();
    tampered.catalog.sessions.push("injected-session".into());
    ensure!(view.accept(tampered, host, now).is_err());
    ensure!(
        view.accept(first.clone(), SecretKey::generate().public(), now)
            .is_err()
    );
    ensure!(
        view.current(first.catalog.expires).is_none(),
        "expired catalog remained visible"
    );
    ensure!(
        view.accept(first.clone(), host, first.catalog.expires)
            .is_err()
    );
    let mut next = first.catalog.clone();
    next.revision += 1;
    ensure!(view.accept(SignedCatalog::sign(key, next.clone())?, host, now)?);
    ensure!(
        view.accept(first.clone(), host, now).is_err(),
        "rollback accepted"
    );
    next.sessions.clear();
    ensure!(
        view.accept(SignedCatalog::sign(key, next)?, host, now)
            .is_err(),
        "equivocation accepted"
    );
    Ok(())
}

pub fn assert_private(bytes: &[u8], forbidden: &[String]) -> Result<()> {
    let json: serde_json::Value = serde_json::from_slice(bytes)?;
    let outer = json.as_object().expect("signed object");
    ensure!(outer.len() == 2 && outer.contains_key("catalog") && outer.contains_key("signature"));
    let catalog = outer["catalog"].as_object().expect("catalog object");
    ensure!(catalog.len() == 4);
    for field in ["device", "sessions", "revision", "expires"] {
        ensure!(catalog.contains_key(field), "unexpected directory schema");
    }
    let text = std::str::from_utf8(bytes)?;
    for secret in forbidden {
        ensure!(!text.contains(secret), "private field leaked");
    }
    for field in [
        "contents",
        "credentials",
        "addresses",
        "grants",
        "access",
        "command",
        "title",
    ] {
        ensure!(!catalog.contains_key(field), "private metadata leaked");
    }
    let mut extra = json;
    extra["catalog"]["grants"] = serde_json::json!({"write": true});
    ensure!(serde_json::from_value::<SignedCatalog>(extra).is_err());
    Ok(())
}
