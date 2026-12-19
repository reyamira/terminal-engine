use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

#[cfg(feature = "discovery")]
use futures_util::StreamExt;
#[cfg(feature = "discovery")]
use iroh::address_lookup::{DnsAddressLookup, PkarrPublisher};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, Watcher, address_lookup::memory::MemoryLookup,
    endpoint::Builder,
};
#[cfg(feature = "discovery")]
use iroh_mdns_address_lookup::{DiscoveryEvent, MdnsAddressLookup};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{broadcast, watch};

#[cfg(feature = "discovery")]
use crate::Error;
use crate::Result;

/// Discovery is private by default. Each external service requires its own opt-in.
/// mDNS advertises the endpoint identity and addresses to the local network.
/// DNS sends queried identities to system DNS and the configured origin.
/// The publisher sends signed relay addresses to the configured HTTP(S) server.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Discovery {
    #[cfg(feature = "discovery")]
    #[serde(default)]
    pub mdns: bool,
    #[cfg(feature = "discovery")]
    /// Self-hosted DNS origin domain; no built-in public origin is used.
    #[serde(default)]
    pub dns: Option<String>,
    #[cfg(feature = "discovery")]
    /// Self-hosted pkarr publication URL; IP addresses are not published.
    #[serde(default)]
    pub publisher: Option<String>,
    #[serde(skip)]
    state: Arc<State>,
}

#[derive(Debug)]
struct State {
    memory: MemoryLookup,
    remembered: Mutex<BTreeMap<EndpointId, EndpointAddr>>,
    #[cfg(feature = "discovery")]
    local: Mutex<BTreeMap<EndpointId, EndpointAddr>>,
    events: broadcast::Sender<Event>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            memory: MemoryLookup::new(),
            remembered: Mutex::default(),
            #[cfg(feature = "discovery")]
            local: Mutex::default(),
            events: broadcast::channel(64).0,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Event {
    Remembered { addr: EndpointAddr },
    Forgotten { id: EndpointId },
    Discovered { addr: EndpointAddr },
    Expired { id: EndpointId },
}

impl Discovery {
    /// Replace a private route. Clones and already-bound endpoints share it.
    pub fn remember(&self, addr: EndpointAddr) {
        let mut remembered = self
            .state
            .remembered
            .lock()
            .expect("discovery state poisoned");
        if remembered.get(&addr.id) == Some(&addr) {
            return;
        }
        self.state.memory.set_endpoint_info(addr.clone());
        remembered.insert(addr.id, addr.clone());
        let _ = self.state.events.send(Event::Remembered { addr });
    }

    /// Remove the private lookup entry, not an authorization grant or live route.
    pub fn forget(&self, id: EndpointId) {
        let mut remembered = self
            .state
            .remembered
            .lock()
            .expect("discovery state poisoned");
        if remembered.remove(&id).is_none() {
            return;
        }
        self.state.memory.remove_endpoint_info(id);
        let _ = self.state.events.send(Event::Forgotten { id });
    }

    /// Local mDNS results and remembered routes; neither implies authorization.
    pub fn discovered(&self) -> Vec<EndpointAddr> {
        #[cfg(feature = "discovery")]
        let mut addresses = self
            .state
            .local
            .lock()
            .expect("discovery state poisoned")
            .clone();
        #[cfg(not(feature = "discovery"))]
        let mut addresses = BTreeMap::new();
        addresses.extend(
            self.state
                .remembered
                .lock()
                .expect("discovery state poisoned")
                .iter()
                .map(|(id, addr)| (*id, addr.clone())),
        );
        addresses.into_values().collect()
    }

    /// Subscribe before calling discovered(). On lag, read discovered() again.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.state.events.subscribe()
    }

    /// Receive complete private address snapshots, including the initial view.
    /// Lag automatically triggers a fresh read. No worker runs in the background.
    /// Addresses do not prove presence or authorize terminal access.
    pub fn watch(
        &self,
    ) -> impl futures_util::Stream<Item = Vec<EndpointAddr>> + Send + Unpin + use<'_> {
        Box::pin(futures_util::stream::unfold(
            (self.subscribe(), true),
            move |(mut events, initial)| async move {
                if !initial {
                    match events.recv().await {
                        Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => return None,
                    }
                }
                Some((self.discovered(), (events, false)))
            },
        ))
    }

    pub(crate) async fn configure(&self, builder: Builder, id: EndpointId) -> Result<Builder> {
        let builder = builder.address_lookup(self.state.memory.clone());
        #[cfg(feature = "discovery")]
        let builder = self.external(builder, id).await?;
        #[cfg(not(feature = "discovery"))]
        let _ = id;
        Ok(builder)
    }

    #[cfg(feature = "discovery")]
    async fn external(&self, mut builder: Builder, id: EndpointId) -> Result<Builder> {
        if let Some(origin) = &self.dns {
            // Accept a DNS name, not a URL, search path, or empty implicit default.
            let domain = origin.strip_suffix('.').unwrap_or(origin);
            if domain.len() > 253
                || domain.is_empty()
                || domain.split('.').any(|label| {
                    label.is_empty()
                        || label.len() > 63
                        || label.starts_with('-')
                        || label.ends_with('-')
                        || !label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
            {
                return Err(Error::Invalid(
                    "discovery DNS origin must be a domain name".into(),
                ));
            }
            builder = builder.address_lookup(DnsAddressLookup::builder(domain.to_owned()));
        }
        if let Some(url) = &self.publisher {
            let url = url
                .parse::<iroh::RelayUrl>()
                .map_err(|error| Error::Invalid(format!("invalid discovery publisher: {error}")))?;
            if !matches!(url.scheme(), "http" | "https")
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
            {
                return Err(Error::Invalid(
                    "discovery publisher must be an HTTP(S) URL without credentials or fragment"
                        .into(),
                ));
            }
            builder = builder.address_lookup(PkarrPublisher::builder(url.into()));
        }
        if self.mdns {
            let lookup = MdnsAddressLookup::builder()
                .service_name("terminal-engine")
                .build(id)
                .map_err(|error| Error::Disconnected(error.to_string()))?;
            let mut events = lookup.subscribe().await;
            let state = Arc::downgrade(&self.state);
            tokio::spawn(async move {
                while let Some(event) = events.next().await {
                    let Some(state) = state.upgrade() else { return };
                    match event {
                        DiscoveryEvent::Discovered { endpoint_info, .. } => {
                            let addr = endpoint_info.to_endpoint_addr();
                            state
                                .local
                                .lock()
                                .expect("discovery state poisoned")
                                .insert(addr.id, addr.clone());
                            let _ = state.events.send(Event::Discovered { addr });
                        }
                        DiscoveryEvent::Expired { endpoint_id } => {
                            state
                                .local
                                .lock()
                                .expect("discovery state poisoned")
                                .remove(&endpoint_id);
                            let _ = state.events.send(Event::Expired { id: endpoint_id });
                        }
                        _ => {}
                    }
                }
            });
            builder = builder.address_lookup(lookup);
        }
        Ok(builder)
    }
}

/// Privacy-safe counters only; no identities, addresses, relay URLs, or raw errors.
/// This does not open a metrics listener or send data.
pub fn diagnostics(endpoint: &Endpoint) -> Value {
    let address = endpoint.addr();
    let relays = endpoint.home_relay_status().get();
    json!({
        "closed": endpoint.is_closed(),
        "direct_addresses": address.ip_addrs().count(),
        "relay_addresses": address.relay_urls().count(),
        "home_relays": relays.len(),
        "connected_home_relays": relays.iter().filter(|relay| relay.is_connected()).count(),
        "failed_home_relays": relays.iter().filter(|relay| relay.last_error().is_some()).count(),
        "lookup_services": endpoint.address_lookup().map(|services| services.len()).unwrap_or(0),
        "metrics": endpoint.metrics(),
    })
}

/// Watch local address/relay changes without polling. Drop the receiver to stop.
/// Call diagnostics() after a notification for the latest counters.
pub fn subscribe(endpoint: &Endpoint) -> watch::Receiver<Value> {
    let mut addresses = endpoint.watch_addr();
    let mut relays = endpoint.home_relay_status();
    let (sender, receiver) = watch::channel(diagnostics(endpoint));
    let endpoint = endpoint.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = sender.closed() => return,
                _ = endpoint.closed() => {
                    sender.send_replace(diagnostics(&endpoint));
                    return;
                }
                update = addresses.updated() => {
                    if update.is_err() { return; }
                    sender.send_replace(diagnostics(&endpoint));
                }
                update = relays.updated() => {
                    if update.is_err() { return; }
                    sender.send_replace(diagnostics(&endpoint));
                }
            }
        }
    });
    receiver
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;

    #[tokio::test]
    async fn snapshot_watch_recovers_lag_without_caller_resubscription() {
        use futures_util::StreamExt;
        let discovery = Discovery::default();
        let mut snapshots = discovery.watch();
        assert!(snapshots.next().await.unwrap().is_empty());
        let id = SecretKey::generate().public();
        for port in 1..=80 {
            discovery.remember(EndpointAddr::from(id).with_ip_addr(([127, 0, 0, 1], port).into()));
        }
        assert_eq!(snapshots.next().await.unwrap(), discovery.discovered());
    }

    #[test]
    fn remembered_routes_replace_and_retract_across_clones() {
        let discovery = Discovery::default();
        let clone = discovery.clone();
        let id = SecretKey::generate().public();
        let first = EndpointAddr::from(id).with_ip_addr("127.0.0.1:1234".parse().unwrap());
        let second = EndpointAddr::from(id).with_ip_addr("127.0.0.1:5678".parse().unwrap());
        let mut events = clone.subscribe();
        discovery.remember(first);
        discovery.remember(second.clone());
        assert_eq!(
            clone
                .state
                .memory
                .get_endpoint_info(id)
                .unwrap()
                .into_endpoint_addr(),
            second
        );
        assert_eq!(clone.discovered(), vec![second]);
        clone.forget(id);
        assert!(discovery.state.memory.get_endpoint_info(id).is_none());
        assert!(discovery.discovered().is_empty());
        assert!(matches!(
            events.try_recv().unwrap(),
            Event::Remembered { .. }
        ));
        assert!(matches!(
            events.try_recv().unwrap(),
            Event::Remembered { .. }
        ));
        assert!(
            matches!(events.try_recv().unwrap(), Event::Forgotten { id: forgotten } if forgotten == id)
        );
    }

    #[test]
    fn serialized_config_never_exports_private_contacts() {
        let discovery: Discovery = serde_json::from_str("{}").unwrap();
        let id = SecretKey::generate().public();
        discovery.remember(EndpointAddr::from(id));
        let encoded = serde_json::to_value(&discovery).unwrap();
        #[cfg(feature = "discovery")]
        assert_eq!(
            encoded,
            json!({ "mdns": false, "dns": null, "publisher": null })
        );
        #[cfg(not(feature = "discovery"))]
        {
            assert_eq!(encoded, json!({}));
            assert!(serde_json::from_str::<Discovery>(r#"{"mdns":true}"#).is_err());
        }
        let restored: Discovery = serde_json::from_value(encoded).unwrap();
        assert!(restored.discovered().is_empty());
        assert!(serde_json::from_str::<Discovery>(r#"{"public_defaults":true}"#).is_err());
    }
}
