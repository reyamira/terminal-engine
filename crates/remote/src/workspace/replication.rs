//! Explicit, transport-independent three-way exchange of one workspace.

use super::{
    Lifecycle, Limits, Member, Relationship, Store, Workspace, WorkspaceId, invalid,
    storage::Bounded, validate_contents,
};
use crate::{EndpointId, Result, mobility::SessionRef};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashSet},
};

/// A single workspace, or an explicit deletion of its stable ID.
/// This is application data, not proof of authorship or terminal access.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    version: u32,
    id: WorkspaceId,
    workspace: Option<SharedWorkspace>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SharedWorkspace {
    name: String,
    lifecycle: Lifecycle,
    metadata: BTreeMap<String, String>,
    members: Vec<SharedMember>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SharedMember {
    reference: SessionRef,
    metadata: BTreeMap<String, String>,
}

impl Snapshot {
    /// Use only when both sides agree this ID did not exist at their common baseline.
    /// An absent snapshot also represents an explicitly exported deletion.
    pub fn absent(id: WorkspaceId) -> Self {
        Self {
            version: 1,
            id,
            workspace: None,
        }
    }

    pub fn id(&self) -> WorkspaceId {
        self.id
    }

    pub fn is_absent(&self) -> bool {
        self.workspace.is_none()
    }

    /// Check the byte budget before parsing any untrusted content.
    pub fn from_bytes(bytes: &[u8], limits: Limits) -> Result<Self> {
        limits.validate()?;
        if bytes.len() as u64 > limits.max_file_bytes {
            return Err(invalid("replication snapshot byte budget exceeded"));
        }
        let mut snapshot: Self = serde_json::from_slice(bytes).map_err(invalid)?;
        snapshot.validate(limits)?;
        if let Some(workspace) = &mut snapshot.workspace {
            workspace
                .members
                .sort_unstable_by_key(|member| key(member.reference));
        }
        Ok(snapshot)
    }

    /// Encode bounded descriptive data. Metadata must not contain application secrets.
    pub fn to_bytes(&self, limits: Limits) -> Result<Vec<u8>> {
        self.validate(limits)?;
        let mut bytes = Vec::new();
        serde_json::to_writer(Bounded::new(&mut bytes, limits.max_file_bytes), self)
            .map_err(invalid)?;
        Ok(bytes)
    }

    fn validate(&self, limits: Limits) -> Result<()> {
        limits.validate()?;
        if self.version != 1 {
            return Err(invalid("unsupported replication snapshot version"));
        }
        if let Some(workspace) = &self.workspace {
            validate_contents(
                &workspace.name,
                &workspace.metadata,
                workspace
                    .members
                    .iter()
                    .map(|member| (member.reference, &member.metadata)),
                limits,
            )?;
        }
        Ok(())
    }

    fn check(&self, limits: Limits) -> Result<()> {
        self.validate(limits)?;
        serde_json::to_writer(Bounded::new(std::io::sink(), limits.max_file_bytes), self)
            .map_err(invalid)
    }

    /// All inputs have already passed snapshot validation and identify the same workspace.
    pub(super) fn merge<'a>(
        &'a self,
        local: &'a Snapshot,
        incoming: &'a Snapshot,
    ) -> std::result::Result<Cow<'a, Snapshot>, Vec<Conflict>> {
        if incoming == self || incoming == local {
            return Ok(Cow::Borrowed(local));
        }
        if local == self {
            return Ok(Cow::Borrowed(incoming));
        }
        let mut conflicts = Vec::new();
        let workspace = match (&self.workspace, &local.workspace, &incoming.workspace) {
            (Some(base), Some(local), Some(remote)) => {
                Some(merge_workspace(base, local, remote, &mut conflicts))
            }
            (None, Some(_), Some(_)) => {
                conflicts.push(Conflict::Creation);
                None
            }
            _ => {
                conflicts.push(Conflict::Deletion);
                None
            }
        };
        if conflicts.is_empty() {
            Ok(Cow::Owned(Self {
                version: 1,
                id: self.id,
                workspace,
            }))
        } else {
            Err(conflicts)
        }
    }
}

/// Conflicting fields remain unchanged until the application supplies a resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Conflict {
    Creation,
    Deletion,
    Name,
    Lifecycle,
    Metadata(String),
    Member(SessionRef),
    MemberMetadata { reference: SessionRef, key: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reconcile {
    Applied,
    Unchanged,
    /// No field or revision was changed, including fields without conflicts.
    Conflicts(Vec<Conflict>),
}

impl Store {
    /// Export exactly one ID. Absence is explicit, never inferred from another catalog.
    pub fn export_workspace(&self, id: WorkspaceId) -> Result<Snapshot> {
        let snapshot = Snapshot {
            version: 1,
            id,
            workspace: self.get(id).map(SharedWorkspace::from),
        };
        snapshot.check(self.limits)?;
        Ok(snapshot)
    }

    /// Reconcile against a common snapshot explicitly retained by both applications.
    /// The caller authenticates the source and authorizes this workspace import.
    /// No transport, route, grant, writer claim, or PTY operation occurs here.
    pub fn import_workspace(
        &mut self,
        common: &Snapshot,
        incoming: &Snapshot,
        local_owner: EndpointId,
    ) -> Result<Reconcile> {
        if common.id != incoming.id {
            return Err(invalid(
                "replication snapshots identify different workspaces",
            ));
        }
        common.check(self.limits)?;
        incoming.check(self.limits)?;
        if incoming == common {
            self.storage.ensure_durable()?;
            return Ok(Reconcile::Unchanged);
        }
        let local = self.export_workspace(common.id)?;
        let merged = match common.merge(&local, incoming) {
            Ok(merged) => merged,
            Err(conflicts) => return Ok(Reconcile::Conflicts(conflicts)),
        };
        if merged.as_ref() == &local {
            self.storage.ensure_durable()?;
            return Ok(Reconcile::Unchanged);
        }
        let id = common.id;
        let Some(merged) = merged.into_owned().workspace else {
            self.delete(id)?;
            return Ok(Reconcile::Applied);
        };
        let published: HashSet<_> = self
            .get(id)
            .into_iter()
            .flat_map(|workspace| &workspace.members)
            .filter(|member| {
                member.reference.owner == local_owner
                    && member.relationship == Relationship::Published
            })
            .map(|member| member.reference)
            .collect();
        let workspace = Workspace {
            id,
            name: merged.name,
            lifecycle: merged.lifecycle,
            metadata: merged.metadata,
            members: merged
                .members
                .into_iter()
                .map(|member| Member {
                    reference: member.reference,
                    relationship: if member.reference.owner == local_owner {
                        // Preserve an existing local publication, never import one.
                        if published.contains(&member.reference) {
                            Relationship::Published
                        } else {
                            Relationship::Local
                        }
                    } else {
                        Relationship::Remote
                    },
                    metadata: member.metadata,
                })
                .collect(),
        };
        if self.get(id).is_some() {
            self.update(id, |existing| *existing = workspace)?;
        } else {
            self.catalog.workspaces.push(workspace);
            if let Err(error) = self.save() {
                if !matches!(error, crate::Error::Uncertain(_)) {
                    self.catalog.workspaces.pop();
                }
                return Err(error);
            }
        }
        Ok(Reconcile::Applied)
    }
}

impl From<&Workspace> for SharedWorkspace {
    fn from(workspace: &Workspace) -> Self {
        let mut members: Vec<_> = workspace
            .members
            .iter()
            .map(|member| SharedMember {
                reference: member.reference,
                metadata: member.metadata.clone(),
            })
            .collect();
        members.sort_unstable_by_key(|member| key(member.reference));
        Self {
            name: workspace.name.clone(),
            lifecycle: workspace.lifecycle,
            metadata: workspace.metadata.clone(),
            members,
        }
    }
}

fn key(reference: SessionRef) -> (EndpointId, crate::SessionId) {
    (reference.owner, reference.session)
}

/// Missing values participate in the same comparison as present values.
/// This detects delete-versus-edit instead of silently resurrecting or deleting data.
fn choose<'a, T: Eq>(
    base: Option<&'a T>,
    local: Option<&'a T>,
    incoming: Option<&'a T>,
) -> std::result::Result<Option<&'a T>, ()> {
    if local == incoming || incoming == base {
        Ok(local)
    } else if local == base {
        Ok(incoming)
    } else {
        Err(())
    }
}

fn merge_workspace(
    base: &SharedWorkspace,
    local: &SharedWorkspace,
    incoming: &SharedWorkspace,
    conflicts: &mut Vec<Conflict>,
) -> SharedWorkspace {
    let name = match choose(Some(&base.name), Some(&local.name), Some(&incoming.name)) {
        Ok(Some(name)) => name.clone(),
        _ => {
            conflicts.push(Conflict::Name);
            local.name.clone()
        }
    };
    let lifecycle = match choose(
        Some(&base.lifecycle),
        Some(&local.lifecycle),
        Some(&incoming.lifecycle),
    ) {
        Ok(Some(lifecycle)) => *lifecycle,
        _ => {
            conflicts.push(Conflict::Lifecycle);
            local.lifecycle
        }
    };
    let metadata = merge_metadata(
        &base.metadata,
        &local.metadata,
        &incoming.metadata,
        Conflict::Metadata,
        conflicts,
    );
    let base_members: BTreeMap<_, _> = base
        .members
        .iter()
        .map(|member| (key(member.reference), member))
        .collect();
    let local_members: BTreeMap<_, _> = local
        .members
        .iter()
        .map(|member| (key(member.reference), member))
        .collect();
    let incoming_members: BTreeMap<_, _> = incoming
        .members
        .iter()
        .map(|member| (key(member.reference), member))
        .collect();
    let keys: BTreeSet<_> = base_members
        .keys()
        .chain(local_members.keys())
        .chain(incoming_members.keys())
        .collect();
    let mut members = Vec::new();
    for key in keys {
        let base = base_members.get(key).copied();
        let local = local_members.get(key).copied();
        let incoming = incoming_members.get(key).copied();
        match choose(base, local, incoming) {
            Ok(Some(member)) => members.push(member.clone()),
            Ok(None) => (),
            Err(()) => {
                let reference = SessionRef {
                    owner: key.0,
                    session: key.1,
                };
                if let (Some(local), Some(incoming)) = (local, incoming) {
                    let empty = BTreeMap::new();
                    members.push(SharedMember {
                        reference,
                        metadata: merge_metadata(
                            base.map_or(&empty, |member| &member.metadata),
                            &local.metadata,
                            &incoming.metadata,
                            |key| Conflict::MemberMetadata { reference, key },
                            conflicts,
                        ),
                    });
                } else {
                    conflicts.push(Conflict::Member(reference));
                }
            }
        }
    }
    SharedWorkspace {
        name,
        lifecycle,
        metadata,
        members,
    }
}

fn merge_metadata(
    base: &BTreeMap<String, String>,
    local: &BTreeMap<String, String>,
    incoming: &BTreeMap<String, String>,
    conflict: impl Fn(String) -> Conflict,
    conflicts: &mut Vec<Conflict>,
) -> BTreeMap<String, String> {
    let keys: BTreeSet<_> = base
        .keys()
        .chain(local.keys())
        .chain(incoming.keys())
        .collect();
    let mut merged = BTreeMap::new();
    for key in keys {
        match choose(base.get(key), local.get(key), incoming.get(key)) {
            Ok(Some(value)) => {
                merged.insert(key.clone(), value.clone());
            }
            Ok(None) => (),
            Err(()) => conflicts.push(conflict(key.clone())),
        }
    }
    merged
}

#[cfg(test)]
mod tests;
