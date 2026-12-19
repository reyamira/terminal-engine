//! Private enrollment state. The caller holds the daemon's stable sibling lock.

use super::{Contact, GuestGrant, Identity, now};
use crate::{EndpointAddr, EndpointId, Error, Result, SecretKey};
use iroh_tickets::endpoint::EndpointTicket;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

mod storage;
#[cfg(test)]
mod tests;

const VERSION: u32 = 2;
const MAX_TICKET: usize = 64 * 1024;

/// Trusted-owner admission policy. Existing grants survive a lower limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub invitations: usize,
    pub guests: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            invitations: 128,
            guests: 32,
        }
    }
}

impl Limits {
    pub fn validate(&self) -> Result<()> {
        if self.invitations == 0 || self.guests == 0 {
            return Err(Error::Invalid("registry limits must be positive".into()));
        }
        Ok(())
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    #[serde(deserialize_with = "unique_map")]
    pub devices: HashMap<EndpointId, Identity>,
    #[serde(deserialize_with = "unique_map")]
    pub apps: HashMap<EndpointId, Identity>,
    /// Dedicated publishing keys have no broker or device privileges.
    #[serde(default, deserialize_with = "unique_map")]
    pub publishers: HashMap<EndpointId, Identity>,
    #[serde(deserialize_with = "unique_map")]
    pub pending: HashMap<EndpointId, Identity>,
    #[serde(deserialize_with = "unique_map")]
    pub hosts: HashMap<EndpointId, Contact>,
    /// Temporary session guests are not enrolled devices.
    #[serde(default, deserialize_with = "unique_map")]
    pub guests: HashMap<EndpointId, GuestGrant>,
}

// Duplicate decoded identities must not silently replace an earlier grant.
fn unique_map<'de, D, K, V>(deserializer: D) -> std::result::Result<HashMap<K, V>, D::Error>
where
    D: serde::Deserializer<'de>,
    K: Deserialize<'de> + Eq + std::hash::Hash,
    V: Deserialize<'de>,
{
    struct UniqueMap<K, V>(std::marker::PhantomData<(K, V)>);
    impl<'de, K, V> serde::de::Visitor<'de> for UniqueMap<K, V>
    where
        K: Deserialize<'de> + Eq + std::hash::Hash,
        V: Deserialize<'de>,
    {
        type Value = HashMap<K, V>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a map without duplicate identities")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut entries: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut map = HashMap::new();
            while let Some((key, value)) = entries.next_entry()? {
                if map.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate registry identity"));
                }
            }
            Ok(map)
        }
    }
    deserializer.deserialize_map(UniqueMap(std::marker::PhantomData))
}

/// Inbound policy only. A write grant is not a writer lease or evidence of attachment.
#[derive(Debug, Serialize, Deserialize)]
pub struct Sharing {
    pub session: crate::SessionId,
    pub devices: HashMap<EndpointId, Identity>,
    pub guests: HashMap<EndpointId, GuestGrant>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Invitation {
    identity: Identity,
    expires: u64,
    automatic: bool,
    #[serde(default)]
    generation: u64,
    #[serde(default)]
    guest: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    version: u32,
    device: EndpointId,
    owner: EndpointId,
    snapshot: Snapshot,
    #[serde(deserialize_with = "unique_map")]
    invitations: HashMap<String, Invitation>,
    #[serde(default)]
    revoked: HashSet<EndpointId>,
    #[serde(default)]
    require_explicit_approval: bool,
    #[serde(default)]
    generation: u64,
    #[serde(default, deserialize_with = "unique_map")]
    invalidated: HashMap<EndpointId, u64>,
    #[serde(default)]
    tailnet: HashSet<EndpointId>,
}

impl State {
    fn new(device: EndpointId, owner: EndpointId) -> Self {
        Self {
            version: VERSION,
            device,
            owner,
            snapshot: Snapshot::default(),
            invitations: HashMap::new(),
            revoked: HashSet::new(),
            require_explicit_approval: false,
            generation: 0,
            invalidated: HashMap::new(),
            tailnet: HashSet::new(),
        }
    }

    fn upgrade(&mut self) {
        if self.version == 1 {
            // Legacy tickets cannot prove they followed a recorded revocation.
            self.generation = 1;
            self.invalidated = self.revoked.iter().map(|id| (*id, 1)).collect();
            for invitation in self.invitations.values_mut() {
                invitation.generation = 0;
            }
            // Legacy device records do not identify their enrollment source.
            self.tailnet.clear();
            self.version = VERSION;
        }
    }

    fn invalidate(&mut self, id: EndpointId) -> Result<()> {
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or_else(|| Error::Invalid("registry generation exhausted".into()))?;
        self.invalidated.insert(id, self.generation);
        self.revoked.insert(id);
        self.tailnet.remove(&id);
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        if self.version != VERSION || self.device == self.owner {
            return Err(Error::Invalid(
                "unsupported registry version or duplicate local identities".into(),
            ));
        }
        if self
            .invalidated
            .values()
            .any(|generation| *generation == 0 || *generation > self.generation)
            || self.invitations.values().any(|invitation| {
                invitation.generation > self.generation
                    || (invitation.guest
                        && (!invitation.automatic
                            || invitation.identity.grant.session.is_none()
                            || invitation.identity.grant.expires.is_none()
                            || invitation.identity.grant.access.files))
            })
            || self
                .revoked
                .iter()
                .any(|id| !self.invalidated.contains_key(id))
            || self
                .tailnet
                .iter()
                .any(|id| !self.snapshot.devices.contains_key(id))
        {
            return Err(Error::Invalid(
                "inconsistent registry enrollment state".into(),
            ));
        }
        for id in self
            .snapshot
            .devices
            .keys()
            .chain(self.snapshot.pending.keys())
        {
            self.external(*id)?;
            if self.snapshot.apps.contains_key(id) {
                return Err(Error::Invalid(
                    "an identity cannot be both an app and a device".into(),
                ));
            }
        }
        for id in self.snapshot.apps.keys() {
            self.external(*id)?;
        }
        for id in self.snapshot.publishers.keys() {
            self.external(*id)?;
            if self.snapshot.apps.contains_key(id)
                || self.snapshot.devices.contains_key(id)
                || self.snapshot.pending.contains_key(id)
                || self.snapshot.hosts.contains_key(id)
            {
                return Err(Error::Denied);
            }
        }
        for (id, guest) in &self.snapshot.guests {
            self.external(*id)?;
            let grant = &guest.identity.grant;
            if grant.session.is_none()
                || grant.expires.is_none()
                || grant.access.files
                || (grant.access.write && !guest.control_allowed)
                || self.snapshot.devices.contains_key(id)
                || self.snapshot.apps.contains_key(id)
                || self.snapshot.publishers.contains_key(id)
                || self.snapshot.pending.contains_key(id)
                || self.revoked.contains(id)
            {
                return Err(Error::Denied);
            }
        }
        if self
            .snapshot
            .pending
            .keys()
            .any(|id| self.snapshot.devices.contains_key(id))
        {
            return Err(Error::Invalid(
                "a device cannot be both approved and pending".into(),
            ));
        }
        if self
            .revoked
            .iter()
            .any(|id| self.snapshot.devices.contains_key(id))
        {
            return Err(Error::Invalid(
                "a device cannot be both approved and revoked".into(),
            ));
        }
        if self
            .snapshot
            .hosts
            .iter()
            .any(|(id, contact)| *id != contact.addr.id)
        {
            return Err(Error::Invalid(
                "saved host ID does not match its address".into(),
            ));
        }
        Ok(())
    }

    fn external(&self, id: EndpointId) -> Result<()> {
        if id == self.device || id == self.owner {
            return Err(Error::Denied);
        }
        Ok(())
    }
}

pub struct Registry {
    dir: PathBuf,
    state: Mutex<State>,
    unusable: AtomicBool,
    limits: Limits,
}

impl Registry {
    /// Open an initialized private registry. This never creates or repairs keys.
    /// Current invitation authorization fields are required; version 1 stores remain readable.
    pub fn open(dir: &Path) -> Result<Self> {
        Self::open_with_limits(dir, Limits::default())
    }

    /// Apply owner-selected capacity without changing stored authorization.
    pub fn open_with_limits(dir: &Path, limits: Limits) -> Result<Self> {
        limits.validate()?;
        let state = storage::load(dir)?;
        Ok(Self {
            dir: dir.to_path_buf(),
            state: Mutex::new(state),
            unusable: AtomicBool::new(false),
            limits,
        })
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    pub fn snapshot(&self) -> Snapshot {
        self.state
            .lock()
            .expect("registry lock poisoned")
            .snapshot
            .clone()
    }
    /// One locked read keeps approval and revocation states mutually exclusive.
    pub(super) fn enrollment(
        &self,
    ) -> Result<std::collections::BTreeMap<EndpointId, super::EnrollmentState>> {
        use super::EnrollmentState;
        let state = self.state.lock().map_err(|_| Error::Denied)?;
        if self.unusable.load(Ordering::Acquire) {
            return Err(Error::Denied);
        }
        let mut report = std::collections::BTreeMap::new();
        for (id, identity) in &state.snapshot.devices {
            report.insert(
                *id,
                if identity.grant.valid() {
                    EnrollmentState::Approved(identity.clone())
                } else {
                    EnrollmentState::Expired(identity.clone())
                },
            );
        }
        for (id, identity) in &state.snapshot.pending {
            report.insert(
                *id,
                if identity.grant.valid() {
                    EnrollmentState::Pending(identity.clone())
                } else {
                    EnrollmentState::Expired(identity.clone())
                },
            );
        }
        for (id, guest) in &state.snapshot.guests {
            report.insert(
                *id,
                if guest.identity.grant.valid() {
                    EnrollmentState::Guest(guest.clone())
                } else {
                    EnrollmentState::Expired(guest.identity.clone())
                },
            );
        }
        for id in &state.revoked {
            // A new pending invitation can follow an older revocation. Its
            // owner-visible request takes priority; it still grants no access.
            report.entry(*id).or_insert(EnrollmentState::Revoked);
        }
        Ok(report)
    }

    #[cfg(feature = "directory")]
    pub(super) fn directory_grant(&self, peer: EndpointId) -> Result<super::Grant> {
        self.terminal_grant(peer)
    }

    pub(super) fn publisher_grant(&self, peer: EndpointId) -> Result<super::Grant> {
        self.grant(|snapshot| snapshot.publishers.get(&peer))
    }

    pub(super) fn terminal_grant(&self, peer: EndpointId) -> Result<super::Grant> {
        self.grant(|snapshot| {
            snapshot
                .devices
                .get(&peer)
                .or_else(|| snapshot.guests.get(&peer).map(|guest| &guest.identity))
        })
    }

    fn grant(&self, lookup: impl FnOnce(&Snapshot) -> Option<&Identity>) -> Result<super::Grant> {
        let state = self.state.lock().map_err(|_| Error::Denied)?;
        if self.unusable.load(Ordering::Acquire) {
            return Err(Error::Denied);
        }
        lookup(&state.snapshot)
            .filter(|identity| identity.grant.valid())
            .map(|identity| identity.grant.clone())
            .ok_or(Error::Denied)
    }

    /// Local revocation, pending consent, identity roles, and recovered state
    /// take precedence over external automatic enrollment systems.
    pub fn is_revoked(&self, id: EndpointId) -> bool {
        let state = self.state.lock().expect("registry lock poisoned");
        self.unusable.load(Ordering::Acquire)
            || state.external(id).is_err()
            || state.revoked.contains(&id)
            || state.snapshot.apps.contains_key(&id)
            || state.snapshot.publishers.contains_key(&id)
            || state.snapshot.pending.contains_key(&id)
            || state.snapshot.guests.contains_key(&id)
            || state
                .snapshot
                .devices
                .get(&id)
                .is_some_and(|identity| !identity.grant.valid())
            || (state.require_explicit_approval && !state.snapshot.devices.contains_key(&id))
    }

    // The candidate isolates failed writes from live state. Publish only after the
    // durable commit. An uncertain commit poisons further mutations until reopen.
    fn change<T>(&self, apply: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
        let mut current = self
            .state
            .lock()
            .map_err(|_| Error::Disconnected("registry must be reopened".into()))?;
        if self.unusable.load(Ordering::Acquire) {
            return Err(Error::Disconnected(
                "registry must be reopened after an uncertain commit".into(),
            ));
        }
        let mut candidate = current.clone();
        let result = apply(&mut candidate)?;
        self.commit(&mut current, candidate)?;
        Ok(result)
    }

    fn commit(&self, current: &mut State, candidate: State) -> Result<()> {
        candidate.validate()?;
        if let Err(error) = storage::save(&self.dir, &candidate) {
            if matches!(&error, Error::Uncertain(_)) {
                self.unusable.store(true, Ordering::Release);
            }
            return Err(error);
        }
        *current = candidate;
        Ok(())
    }

    /// Mint a bearer ticket. Its destination is an Iroh endpoint ticket; only a
    /// hash of the independent random enrollment capability is stored on disk.
    pub fn invite(
        &self,
        addr: EndpointAddr,
        identity: Identity,
        ttl: u64,
        automatic: bool,
    ) -> Result<String> {
        self.invitation(addr, identity, ttl, automatic, false)
    }

    /// Create a one-shot guest capability. Its grant must be finite and scoped.
    pub fn share(&self, addr: EndpointAddr, identity: Identity, ttl: u64) -> Result<String> {
        if identity.grant.session.is_none()
            || identity.grant.expires.is_none()
            || identity.grant.access.files
        {
            return Err(Error::Denied);
        }
        self.invitation(addr, identity, ttl.min(300), true, true)
    }

    fn invitation(
        &self,
        addr: EndpointAddr,
        identity: Identity,
        ttl: u64,
        automatic: bool,
        guest: bool,
    ) -> Result<String> {
        let expires = now().checked_add(ttl).filter(|_| ttl != 0).ok_or_else(|| {
            Error::Invalid("invitation lifetime must be positive and finite".into())
        })?;
        if !identity.grant.valid() {
            return Err(Error::Denied);
        }
        let secret = SecretKey::generate();
        let token = blake3::hash(&secret.to_bytes()).to_hex();
        let endpoint = addr.id;
        let ticket = format!("{}:{token}", EndpointTicket::new(addr));
        if ticket.len() > MAX_TICKET {
            return Err(Error::Invalid("invitation is too large".into()));
        }
        let hash = ticket_hash(&ticket);
        self.change(|state| {
            if endpoint != state.device {
                return Err(Error::Denied);
            }
            state
                .invitations
                .retain(|_, invite| invite.expires > now() && invite.identity.grant.valid());
            if state.invitations.len() >= self.limits.invitations {
                return Err(Error::Busy);
            }
            state.invitations.insert(
                hash,
                Invitation {
                    identity,
                    expires,
                    automatic,
                    generation: state.generation,
                    guest,
                },
            );
            Ok(())
        })?;
        Ok(ticket)
    }

    /// Consume a ticket and persist approval or pending consent in one commit.
    /// Expired grants and pending requests can be replaced by fresh consent.
    pub fn redeem(&self, peer: EndpointId, ticket: &str) -> Result<bool> {
        self.redeem_ticket(peer, ticket, false)
    }

    /// Redeem only a temporary share; a guest can never accidentally enroll.
    pub fn redeem_guest(&self, peer: EndpointId, ticket: &str) -> Result<bool> {
        self.redeem_ticket(peer, ticket, true)
    }

    fn redeem_ticket(&self, peer: EndpointId, ticket: &str, guest_only: bool) -> Result<bool> {
        let addr = destination(ticket)?;
        let hash = ticket_hash(ticket);
        self.change(|state| {
            state.external(peer)?;
            if addr.id != state.device
                || state
                    .snapshot
                    .guests
                    .get(&peer)
                    .is_some_and(|guest| guest.identity.grant.valid())
                || state
                    .snapshot
                    .devices
                    .get(&peer)
                    .is_some_and(|identity| identity.grant.valid())
                || state.snapshot.apps.contains_key(&peer)
                || state
                    .snapshot
                    .pending
                    .get(&peer)
                    .is_some_and(|identity| identity.grant.valid())
            {
                return Err(Error::Denied);
            }
            let guest = state
                .invitations
                .get(&hash)
                .is_some_and(|invite| invite.guest);
            if guest
                && (state.snapshot.devices.contains_key(&peer)
                    || state.snapshot.pending.contains_key(&peer)
                    || state.snapshot.publishers.contains_key(&peer))
            {
                return Err(Error::Denied);
            }
            let invitation = state.invitations.get(&hash).ok_or(Error::Denied)?;
            if guest_only && !invitation.guest {
                return Err(Error::Denied);
            }
            if invitation.expires <= now()
                || !invitation.identity.grant.valid()
                || (invitation.automatic
                    && state
                        .invalidated
                        .get(&peer)
                        .is_some_and(|generation| invitation.generation < *generation))
            {
                return Err(Error::Denied);
            }
            let invitation = state
                .invitations
                .remove(&hash)
                .expect("validated invitation");
            if invitation.guest {
                state
                    .snapshot
                    .guests
                    .retain(|_, guest| guest.identity.grant.valid());
                if state.snapshot.guests.len() >= self.limits.guests {
                    return Err(Error::Busy);
                }
                let mut identity = invitation.identity;
                let control_allowed = identity.grant.access.write;
                identity.grant.access.write = false;
                state.snapshot.guests.insert(
                    peer,
                    GuestGrant {
                        identity,
                        control_allowed,
                        control_requested: false,
                    },
                );
                state.revoked.remove(&peer);
                return Ok(true);
            }
            state.snapshot.guests.remove(&peer);
            state.snapshot.devices.remove(&peer);
            state.snapshot.pending.remove(&peer);
            state.tailnet.remove(&peer);
            let target = if invitation.automatic {
                &mut state.snapshot.devices
            } else {
                &mut state.snapshot.pending
            };
            target.insert(peer, invitation.identity);
            if invitation.automatic {
                state.revoked.remove(&peer);
            }
            Ok(invitation.automatic)
        })
    }

    pub fn approve(&self, id: EndpointId) -> Result<()> {
        self.change(|state| {
            state.external(id)?;
            if state.snapshot.apps.contains_key(&id) || state.snapshot.devices.contains_key(&id) {
                return Err(Error::Denied);
            }
            let identity = state.snapshot.pending.remove(&id).ok_or(Error::Denied)?;
            if !identity.grant.valid() {
                return Err(Error::Denied);
            }
            state.snapshot.devices.insert(id, identity);
            state.tailnet.remove(&id);
            state.revoked.remove(&id);
            Ok(())
        })
    }

    pub fn deny(&self, id: EndpointId) -> Result<()> {
        self.change(|state| {
            state.external(id)?;
            if state.snapshot.devices.contains_key(&id) {
                return Err(Error::Denied);
            }
            state.snapshot.pending.remove(&id);
            state.invalidate(id)?;
            Ok(())
        })
    }

    pub fn device(&self, id: EndpointId, value: Option<Identity>) -> Result<()> {
        self.change(|state| {
            state.external(id)?;
            if let Some(identity) = value {
                state.tailnet.remove(&id);
                if state.snapshot.guests.contains_key(&id)
                    || state.snapshot.apps.contains_key(&id)
                    || !identity.grant.valid()
                {
                    return Err(Error::Denied);
                }
                state.snapshot.pending.remove(&id);
                state.snapshot.devices.insert(id, identity);
                state.revoked.remove(&id);
            } else {
                state.snapshot.devices.remove(&id);
                state.snapshot.pending.remove(&id);
                state.snapshot.guests.remove(&id);
                state.invalidate(id)?;
            }
            Ok(())
        })
    }

    /// Import external consent without replacing local decisions or local grants.
    /// Only an expired grant from this same source can be renewed automatically.
    pub fn import_tailnet(&self, id: EndpointId, identity: Identity) -> Result<()> {
        self.change(|state| {
            state.external(id)?;
            if !identity.grant.valid()
                || state.require_explicit_approval
                || state.revoked.contains(&id)
                || state.snapshot.apps.contains_key(&id)
                || state.snapshot.pending.contains_key(&id)
                || state.snapshot.guests.contains_key(&id)
                || state
                    .snapshot
                    .devices
                    .get(&id)
                    .is_some_and(|existing| existing.grant.valid() || !state.tailnet.contains(&id))
            {
                return Err(Error::Denied);
            }
            state.snapshot.devices.insert(id, identity);
            state.tailnet.insert(id);
            Ok(())
        })
    }

    pub fn app(&self, id: EndpointId, value: Option<Identity>) -> Result<()> {
        self.change(|state| {
            if let Some(identity) = value {
                state.external(id)?;
                if state.snapshot.devices.contains_key(&id)
                    || state.snapshot.guests.contains_key(&id)
                    || state.snapshot.pending.contains_key(&id)
                    || !identity.grant.valid()
                {
                    return Err(Error::Denied);
                }
                state.snapshot.apps.insert(id, identity);
            } else {
                state.snapshot.apps.remove(&id);
                state.snapshot.publishers.remove(&id);
            }
            Ok(())
        })
    }

    /// Approve publishing only. Removing an app also removes this approval.
    pub fn publisher(&self, id: EndpointId, identity: Identity) -> Result<()> {
        self.change(|state| {
            if !identity.grant.valid() {
                return Err(Error::Denied);
            }
            state.snapshot.publishers.insert(id, identity);
            Ok(())
        })
    }

    /// Withdraw an unredeemed invitation. Redeemed capabilities cannot be reused.
    pub fn revoke_invitation(&self, ticket: &str) -> Result<()> {
        let hash = ticket_hash(ticket);
        self.change(|state| {
            state.invitations.remove(&hash).ok_or(Error::Denied)?;
            Ok(())
        })
    }

    /// Record consent to request control without changing the guest's authority.
    pub fn request_guest_control(&self, id: EndpointId) -> Result<()> {
        let mut current = self.state.lock().map_err(|_| Error::Denied)?;
        if self.unusable.load(Ordering::Acquire) {
            return Err(Error::Denied);
        }
        let guest = current.snapshot.guests.get(&id).ok_or(Error::Denied)?;
        if !guest.identity.grant.valid() || !guest.control_allowed {
            return Err(Error::Denied);
        }
        // A guest can retry consent requests, but cannot force repeated disk commits.
        if guest.control_requested {
            return Ok(());
        }
        let mut candidate = current.clone();
        candidate
            .snapshot
            .guests
            .get_mut(&id)
            .expect("validated guest")
            .control_requested = true;
        self.commit(&mut current, candidate)
    }

    /// Change input permission only. Other guest writers lose input first.
    /// Returns every changed identity so the runtime can cancel active streams.
    pub fn guest_control(&self, id: EndpointId, write: bool) -> Result<Vec<EndpointId>> {
        self.change(|state| {
            let guest = state.snapshot.guests.get(&id).ok_or(Error::Denied)?;
            if !guest.identity.grant.valid()
                || (write && (!guest.control_allowed || !guest.control_requested))
            {
                return Err(Error::Denied);
            }
            let session = guest.identity.grant.session;
            let mut changed = Vec::new();
            for (peer, guest) in &mut state.snapshot.guests {
                if *peer == id
                    || (write
                        && guest.identity.grant.session == session
                        && guest.identity.grant.access.write)
                {
                    guest.identity.grant.access.write = write && *peer == id;
                    guest.control_requested = false;
                    changed.push(*peer);
                }
            }
            Ok(changed)
        })
    }

    pub fn revoke_guest(&self, id: EndpointId) -> Result<()> {
        self.change(|state| {
            state.snapshot.guests.remove(&id).ok_or(Error::Denied)?;
            state.invalidate(id)
        })
    }

    pub(super) fn sharing(&self, session: crate::SessionId) -> Result<Sharing> {
        let state = self.state.lock().map_err(|_| Error::Denied)?;
        if self.unusable.load(Ordering::Acquire) {
            return Err(Error::Denied);
        }
        let snapshot = &state.snapshot;
        Ok(Sharing {
            session,
            devices: snapshot
                .devices
                .iter()
                .filter(|(_, device)| device.grant.allows(session))
                .map(|(&id, device)| (id, device.clone()))
                .collect(),
            guests: snapshot
                .guests
                .iter()
                .filter(|(_, guest)| guest.identity.grant.allows(session))
                .map(|(&id, guest)| (id, guest.clone()))
                .collect(),
        })
    }

    /// Effective terminal grants include guests, but enrollment listings do not.
    pub fn terminal_grants(&self) -> HashMap<EndpointId, super::Grant> {
        let state = self.state.lock().expect("registry lock poisoned");
        if self.unusable.load(Ordering::Acquire) {
            return HashMap::new();
        }
        state
            .snapshot
            .devices
            .iter()
            .map(|(id, identity)| (*id, &identity.grant))
            .chain(
                state
                    .snapshot
                    .guests
                    .iter()
                    .map(|(id, guest)| (*id, &guest.identity.grant)),
            )
            .filter(|(_, grant)| grant.valid())
            .map(|(id, grant)| (id, grant.clone()))
            .collect()
    }

    pub fn host(&self, id: EndpointId, value: Option<Contact>) -> Result<()> {
        self.change(|state| {
            if let Some(contact) = value {
                if contact.addr.id != id {
                    return Err(Error::Invalid(
                        "saved host ID does not match its address".into(),
                    ));
                }
                state.snapshot.hosts.insert(id, contact);
            } else {
                state.snapshot.hosts.remove(&id);
            }
            Ok(())
        })
    }
}

fn ticket_hash(ticket: &str) -> String {
    blake3::hash(ticket.as_bytes()).to_hex().to_string()
}

pub fn destination(ticket: &str) -> Result<EndpointAddr> {
    if ticket.len() > MAX_TICKET {
        return Err(Error::Invalid("invitation is too large".into()));
    }
    let (endpoint, token) = ticket
        .split_once(':')
        .ok_or_else(|| Error::Invalid("invalid device invitation".into()))?;
    if token.len() != 64
        || !token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(Error::Invalid(
            "invalid device invitation capability".into(),
        ));
    }
    let endpoint: EndpointTicket = endpoint
        .parse()
        .map_err(|err| Error::Invalid(format!("invalid endpoint ticket: {err}")))?;
    Ok(endpoint.into())
}

/// Publish a complete new registry atomically. Refuse any existing destination.
/// The parent directory must exist; no existing permissions or keys are changed.
pub fn initialize(dir: &Path) -> Result<()> {
    storage::initialize(dir)
}

/// Create a new, private full backup. Never replace an existing backup.
/// Backups contain secret keys and must be protected like the original directory.
pub fn backup(dir: &Path, backup: &Path) -> Result<()> {
    storage::backup(dir, backup)
}

/// Back up first, then atomically replace both keys. Preserve explicit approvals
/// and contacts, but discard invitations and pending consent.
pub fn rotate(dir: &Path, backup: &Path) -> Result<EndpointId> {
    storage::rotate(dir, backup)
}

/// Restore only the device identity and contacts. Generate a fresh owner key and
/// require all apps/devices to enroll again; stale backups cannot revive grants.
/// Automatic external enrollment also stays disabled for unknown identities.
pub fn recover(dir: &Path, backup: &Path) -> Result<EndpointId> {
    storage::recover(dir, backup)
}
