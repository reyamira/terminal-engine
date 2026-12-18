//! Durable named groups of stable session references. Membership is not authority.
//! Opening, recovering, archiving, or deleting a workspace never starts or stops a PTY.

mod attachment;
pub mod exchange;
mod replication;
mod storage;
pub mod sync;

pub use attachment::{Attachment, Batch, BatchLimits, Discovery};
pub use replication::{Conflict, Reconcile, Snapshot};

use crate::{Error, Result, Uuid, mobility::SessionRef};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
};
use tokio::sync::watch;

/// Stable workspace identity, independent of its mutable name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkspaceId(pub Uuid);

/// Where the member is owned relative to the application maintaining this catalog.
/// This is descriptive metadata, not a connection route or permission grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relationship {
    Local,
    Published,
    Remote,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Member {
    pub reference: SessionRef,
    pub relationship: Relationship,
    /// Application-defined display and organization data. Never interpreted as commands.
    pub metadata: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lifecycle {
    Active,
    Archived,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    id: WorkspaceId,
    name: String,
    lifecycle: Lifecycle,
    metadata: BTreeMap<String, String>,
    members: Vec<Member>,
}

impl Workspace {
    pub fn id(&self) -> WorkspaceId {
        self.id
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn lifecycle(&self) -> Lifecycle {
        self.lifecycle
    }
    pub fn metadata(&self) -> &BTreeMap<String, String> {
        &self.metadata
    }
    pub fn members(&self) -> &[Member] {
        &self.members
    }
}

/// Bounds cover the entire catalog, including archived groups.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct Limits {
    pub max_workspaces: usize,
    pub max_members_per_workspace: usize,
    pub max_members: usize,
    pub max_metadata_bytes_per_workspace: usize,
    pub max_file_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_workspaces: 256,
            max_members_per_workspace: 256,
            max_members: 4096,
            max_metadata_bytes_per_workspace: 64 * 1024,
            max_file_bytes: 4 * 1024 * 1024,
        }
    }
}

impl Limits {
    fn validate(self) -> Result<()> {
        if self.max_workspaces == 0
            || self.max_members_per_workspace == 0
            || self.max_members == 0
            || self.max_metadata_bytes_per_workspace == 0
            || self.max_file_bytes == 0
            || self.max_file_bytes == u64::MAX
        {
            return Err(invalid("resource limits must be positive and finite"));
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    version: u32,
    revision: u64,
    workspaces: Vec<Workspace>,
}

/// Single-writer, private on-disk catalog. Keep this owner alive while using its snapshot.
/// Changes use atomic replacement and file synchronization. Subscribers receive revisions,
/// not terminal contents. A revision is a reason to inspect the current catalog.
/// Disk operations are synchronous; open and mutate it on the application's storage thread.
pub struct Store {
    storage: storage::Storage,
    limits: Limits,
    catalog: Catalog,
    changed: watch::Sender<u64>,
}

impl Store {
    /// Open an existing private directory, or create the final directory with mode 0700.
    /// A second owner receives `Error::Busy`. No network discovery occurs here.
    pub fn open(directory: &Path, limits: Limits) -> Result<Self> {
        limits.validate()?;
        let storage = storage::Storage::open(directory)?;
        let catalog = storage.load(limits.max_file_bytes)?.unwrap_or(Catalog {
            version: 1,
            revision: 0,
            workspaces: Vec::new(),
        });
        validate(&catalog, limits)?;
        let (changed, _) = watch::channel(catalog.revision);
        Ok(Self {
            storage,
            limits,
            catalog,
            changed,
        })
    }

    pub fn revision(&self) -> u64 {
        self.catalog.revision
    }
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }
    pub fn workspaces(&self) -> &[Workspace] {
        &self.catalog.workspaces
    }
    pub fn get(&self, id: WorkspaceId) -> Option<&Workspace> {
        self.catalog
            .workspaces
            .iter()
            .find(|workspace| workspace.id == id)
    }
    pub fn named(&self, name: &str) -> Option<&Workspace> {
        self.catalog
            .workspaces
            .iter()
            .find(|workspace| workspace.name == name)
    }
    /// Discover every group containing exactly this authenticated owner/session pair.
    pub fn containing(&self, reference: SessionRef) -> impl Iterator<Item = &Workspace> {
        self.catalog.workspaces.iter().filter(move |workspace| {
            workspace
                .members
                .iter()
                .any(|member| member.reference == reference)
        })
    }

    pub fn create(&mut self, name: impl Into<String>) -> Result<WorkspaceId> {
        let id = WorkspaceId(Uuid::new_v4());
        self.catalog.workspaces.push(Workspace {
            id,
            name: name.into(),
            lifecycle: Lifecycle::Active,
            metadata: BTreeMap::new(),
            members: Vec::new(),
        });
        if let Err(error) = self.save() {
            if !matches!(error, Error::Uncertain(_)) {
                self.catalog.workspaces.pop();
            }
            return Err(error);
        }
        Ok(id)
    }

    pub fn rename(&mut self, id: WorkspaceId, name: impl Into<String>) -> Result<()> {
        let name = name.into();
        self.update(id, |workspace| workspace.name = name)
    }

    /// Archiving prevents new batch attachments. It does not revoke existing handles.
    pub fn set_lifecycle(&mut self, id: WorkspaceId, lifecycle: Lifecycle) -> Result<()> {
        self.update(id, |workspace| workspace.lifecycle = lifecycle)
    }

    pub fn set_metadata(
        &mut self,
        id: WorkspaceId,
        metadata: BTreeMap<String, String>,
    ) -> Result<()> {
        self.update(id, |workspace| workspace.metadata = metadata)
    }

    /// Insert or replace one membership without changing other groups.
    pub fn put_member(&mut self, id: WorkspaceId, member: Member) -> Result<()> {
        self.update(id, |workspace| {
            match workspace
                .members
                .iter_mut()
                .find(|item| item.reference == member.reference)
            {
                Some(existing) => *existing = member,
                None => workspace.members.push(member),
            }
        })
    }

    /// Replace membership as one durable transaction, including an empty group.
    pub fn set_members(&mut self, id: WorkspaceId, members: Vec<Member>) -> Result<()> {
        self.update(id, |workspace| workspace.members = members)
    }

    pub fn remove_member(&mut self, id: WorkspaceId, reference: SessionRef) -> Result<()> {
        self.update(id, |workspace| {
            workspace
                .members
                .retain(|member| member.reference != reference)
        })
    }

    /// Remove group metadata only. Sessions and publications remain untouched.
    pub fn delete(&mut self, id: WorkspaceId) -> Result<()> {
        let index = self.index(id)?;
        let previous = self.catalog.workspaces.remove(index);
        if let Err(error) = self.save() {
            if !matches!(error, Error::Uncertain(_)) {
                self.catalog.workspaces.insert(index, previous);
            }
            return Err(error);
        }
        Ok(())
    }

    fn index(&self, id: WorkspaceId) -> Result<usize> {
        self.catalog
            .workspaces
            .iter()
            .position(|workspace| workspace.id == id)
            .ok_or_else(|| invalid("unknown workspace"))
    }

    fn update(&mut self, id: WorkspaceId, update: impl FnOnce(&mut Workspace)) -> Result<()> {
        let index = self.index(id)?;
        // Retain one group's previous value for failures before atomic replacement.
        let previous = self.catalog.workspaces[index].clone();
        update(&mut self.catalog.workspaces[index]);
        if let Err(error) = self.save() {
            if !matches!(error, Error::Uncertain(_)) {
                self.catalog.workspaces[index] = previous;
            }
            return Err(error);
        }
        Ok(())
    }

    fn save(&mut self) -> Result<()> {
        validate(&self.catalog, self.limits)?;
        let revision = self
            .catalog
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("revision exhausted"))?;
        let previous = self.catalog.revision;
        self.catalog.revision = revision;
        let durability_error = match self.storage.save(&self.catalog, self.limits.max_file_bytes) {
            Ok(error) => error,
            Err(error) => {
                self.catalog.revision = previous;
                return Err(error);
            }
        };
        self.changed.send_replace(revision);
        match durability_error {
            Some(error) => Err(Error::Uncertain(format!(
                "workspace replacement is visible, but directory synchronization failed: {error}"
            ))),
            None => Ok(()),
        }
    }
}

fn invalid(message: impl std::fmt::Display) -> Error {
    Error::Invalid(format!("workspace: {message}"))
}

fn validate(catalog: &Catalog, limits: Limits) -> Result<()> {
    if catalog.version != 1 || catalog.workspaces.len() > limits.max_workspaces {
        return Err(invalid(
            "unsupported catalog version or workspace budget exceeded",
        ));
    }
    let mut ids = HashSet::new();
    let mut names = HashSet::new();
    let mut total = 0usize;
    for workspace in &catalog.workspaces {
        if !ids.insert(workspace.id) || !names.insert(workspace.name.as_str()) {
            return Err(invalid("workspace identity and name must be unique"));
        }
        total = total
            .checked_add(validate_contents(
                &workspace.name,
                &workspace.metadata,
                workspace
                    .members
                    .iter()
                    .map(|member| (member.reference, &member.metadata)),
                limits,
            )?)
            .ok_or_else(|| invalid("member budget exceeded"))?;
        if total > limits.max_members {
            return Err(invalid("catalog member budget exceeded"));
        }
    }
    Ok(())
}

fn validate_contents<'a>(
    name: &str,
    metadata: &BTreeMap<String, String>,
    members: impl ExactSizeIterator<Item = (SessionRef, &'a BTreeMap<String, String>)>,
    limits: Limits,
) -> Result<usize> {
    if name.trim() != name
        || name.is_empty()
        || name.len() > 256
        || name.chars().any(char::is_control)
    {
        return Err(invalid(
            "name must contain 1 to 256 bytes without controls or edge whitespace",
        ));
    }
    let count = members.len();
    if count > limits.max_members_per_workspace || count > limits.max_members {
        return Err(invalid("workspace member budget exceeded"));
    }
    let mut references = HashSet::new();
    let mut text = metadata_bytes(metadata)?;
    for (reference, metadata) in members {
        if !references.insert(reference) {
            return Err(invalid("duplicate session reference"));
        }
        text = text
            .checked_add(metadata_bytes(metadata)?)
            .ok_or_else(|| invalid("metadata budget exceeded"))?;
    }
    if text > limits.max_metadata_bytes_per_workspace {
        return Err(invalid("metadata budget exceeded"));
    }
    Ok(count)
}

fn metadata_bytes(metadata: &BTreeMap<String, String>) -> Result<usize> {
    metadata.iter().try_fold(0usize, |size, (key, value)| {
        if key.is_empty() {
            return Err(invalid("metadata keys must not be empty"));
        }
        size.checked_add(key.len())
            .and_then(|size| size.checked_add(value.len()))
            .ok_or_else(|| invalid("metadata budget exceeded"))
    })
}

#[cfg(test)]
mod tests;
