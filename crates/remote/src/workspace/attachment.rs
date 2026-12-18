use super::{Lifecycle, Member, Relationship, Workspace, WorkspaceId, invalid};
use crate::{
    Error, Result,
    mobility::SessionRef,
    target::{Target, TargetClient, TargetKind},
};
use futures_util::{StreamExt, stream};
use std::{future::Future, time::Duration};
use tokio_util::sync::CancellationToken;

/// Connection fan-out and per-member deadlines, including route resolution.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct BatchLimits {
    pub max_attached: usize,
    pub max_parallel: usize,
    pub member_timeout: Duration,
}

impl Default for BatchLimits {
    fn default() -> Self {
        Self {
            max_attached: 16,
            max_parallel: 4,
            member_timeout: Duration::from_secs(10),
        }
    }
}

impl BatchLimits {
    fn validate(self, members: usize) -> Result<()> {
        if self.max_attached == 0
            || self.max_parallel == 0
            || self.member_timeout.is_zero()
            || tokio::time::Instant::now()
                .checked_add(self.member_timeout)
                .is_none()
        {
            return Err(invalid("batch limits must be positive and finite"));
        }
        if members > self.max_attached {
            return Err(invalid("attachment budget exceeded"));
        }
        Ok(())
    }
}

/// An authenticated membership check, not a cached reachability claim or a grant.
#[non_exhaustive]
pub struct Discovery {
    pub member: Member,
    pub available: Result<bool>,
}

impl Workspace {
    /// Query only existing members through application-approved routes.
    /// This does not attach, publish, scan the network, or reveal additional sessions.
    pub async fn discover<F, Fut>(
        &self,
        limits: BatchLimits,
        cancel: &CancellationToken,
        mut resolve: F,
    ) -> Result<Vec<Discovery>>
    where
        F: FnMut(Member) -> Fut,
        Fut: Future<Output = Result<Target>>,
    {
        limits.validate(self.members.len())?;
        let mut outcomes: Vec<_> = stream::iter(self.members.iter().cloned().enumerate())
            .map(|(index, member)| {
                let route = if cancel.is_cancelled() {
                    None
                } else {
                    Some(resolve(member.clone()))
                };
                async move {
                    let available = match route {
                        Some(route) => {
                            bounded(cancel, limits.member_timeout, async {
                                let target = resolve_target(&member, route).await?;
                                member.reference.rediscover(&target).await
                            })
                            .await
                        }
                        None => Err(cancelled()),
                    };
                    (index, Discovery { member, available })
                }
            })
            .buffer_unordered(limits.max_parallel)
            .collect()
            .await;
        outcomes.sort_unstable_by_key(|(index, _)| *index);
        Ok(outcomes.into_iter().map(|(_, outcome)| outcome).collect())
    }
}

/// One independently recoverable outcome. A failed refresh retains its client,
/// including uncertain writer evidence. Inspect `error` before using that client.
pub struct Attachment {
    member: Member,
    client: Option<TargetClient>,
    error: Option<Error>,
}

impl Attachment {
    pub fn member(&self) -> &Member {
        &self.member
    }
    pub fn client(&self) -> Option<&TargetClient> {
        self.client.as_ref()
    }
    pub fn client_mut(&mut self) -> Option<&mut TargetClient> {
        self.client.as_mut()
    }
    pub fn error(&self) -> Option<&Error> {
        self.error.as_ref()
    }
}

/// A snapshot of group membership, not live ownership of its PTYs.
/// Call `close` before drop, especially after explicitly claiming a device writer.
/// Dropping this value does not perform network work.
pub struct Batch {
    workspace: WorkspaceId,
    attachments: Vec<Attachment>,
    limits: BatchLimits,
}

impl Batch {
    /// Resolve explicit application-approved routes, then attach read-only.
    /// Each resolver must return a fresh Target, not a shared switchable connection.
    /// Host/device grants and expiry are checked by the existing Target transport.
    /// Failure or cancellation affects only that member; successful handles remain usable.
    pub async fn attach<F, Fut>(
        workspace: &Workspace,
        limits: BatchLimits,
        cancel: &CancellationToken,
        mut resolve: F,
    ) -> Result<Self>
    where
        F: FnMut(Member) -> Fut,
        Fut: Future<Output = Result<Target>>,
    {
        limits.validate(workspace.members.len())?;
        if workspace.lifecycle != Lifecycle::Active {
            return Err(invalid("workspace is archived"));
        }
        let mut outcomes: Vec<_> = stream::iter(workspace.members.iter().cloned().enumerate())
            .map(|(index, member)| {
                let route = if cancel.is_cancelled() {
                    None
                } else {
                    Some(resolve(member.clone()))
                };
                async move {
                    let result = match route {
                        Some(route) => {
                            bounded(cancel, limits.member_timeout, connect(&member, route)).await
                        }
                        None => Err(cancelled()),
                    };
                    let (client, error) = match result {
                        Ok(client) => (Some(client), None),
                        Err(error) => (None, Some(error)),
                    };
                    (
                        index,
                        Attachment {
                            member,
                            client,
                            error,
                        },
                    )
                }
            })
            .buffer_unordered(limits.max_parallel)
            .collect()
            .await;
        outcomes.sort_unstable_by_key(|(index, _)| *index);
        Ok(Self {
            workspace: workspace.id,
            attachments: outcomes.into_iter().map(|(_, outcome)| outcome).collect(),
            limits,
        })
    }

    pub fn workspace(&self) -> WorkspaceId {
        self.workspace
    }
    pub fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }
    pub fn attachments_mut(&mut self) -> &mut [Attachment] {
        &mut self.attachments
    }
    pub fn get_mut(&mut self, reference: SessionRef) -> Option<&mut Attachment> {
        self.attachments
            .iter_mut()
            .find(|attachment| attachment.member.reference == reference)
    }

    /// Refresh existing handles after wake and retry missing attachments once.
    /// This never claims a writer, repeats input, or recreates a session.
    /// Closed handles stay closed: create another batch for explicit reattachment.
    pub async fn recover<F, Fut>(&mut self, cancel: &CancellationToken, mut resolve: F)
    where
        F: FnMut(Member) -> Fut,
        Fut: Future<Output = Result<Target>>,
    {
        let limits = self.limits;
        stream::iter(self.attachments.iter_mut())
            .map(|attachment| {
                let route = if attachment.client.is_none() && !cancel.is_cancelled() {
                    Some(resolve(attachment.member.clone()))
                } else {
                    None
                };
                async move {
                    let result = match &mut attachment.client {
                        Some(client) => bounded(cancel, limits.member_timeout, client.resume())
                            .await
                            .map(|_| ()),
                        None => match route {
                            Some(route) => bounded(
                                cancel,
                                limits.member_timeout,
                                connect(&attachment.member, route),
                            )
                            .await
                            .map(|client| attachment.client = Some(client)),
                            None => Err(cancelled()),
                        },
                    };
                    attachment.error = result.err();
                }
            })
            .buffer_unordered(limits.max_parallel)
            .collect::<()>()
            .await;
    }

    /// Attempt every release, with bounded concurrency. Failed closes retain their
    /// handles and error for another explicit call. Successful handles remain closed.
    pub async fn close(&mut self) {
        let timeout = self.limits.member_timeout;
        stream::iter(self.attachments.iter_mut())
            .map(|attachment| async move {
                if let Some(client) = &mut attachment.client {
                    attachment.error = match tokio::time::timeout(timeout, client.close()).await {
                        Ok(result) => result.err(),
                        Err(_) => Some(Error::Uncertain(
                            "workspace close deadline; retry close, never replay input".into(),
                        )),
                    };
                }
            })
            .buffer_unordered(self.limits.max_parallel)
            .collect::<()>()
            .await;
    }
}

async fn resolve_target(
    member: &Member,
    route: impl Future<Output = Result<Target>>,
) -> Result<Target> {
    let target = route.await?;
    match member.relationship {
        Relationship::Local if target.kind() != TargetKind::Local => return Err(Error::Denied),
        Relationship::Published if target.kind() != TargetKind::Device => {
            return Err(Error::Denied);
        }
        Relationship::Remote if target.kind() == TargetKind::Local => return Err(Error::Denied),
        _ => (),
    }
    Ok(target)
}

async fn connect(
    member: &Member,
    route: impl Future<Output = Result<Target>>,
) -> Result<TargetClient> {
    let target = resolve_target(member, route).await?;
    // A local Host has no network identity. Its trusted owner supplies the mapping.
    member.reference.attach(target).await
}

async fn bounded<T>(
    cancel: &CancellationToken,
    timeout: Duration,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(cancelled()),
        result = tokio::time::timeout(timeout, work) => result.unwrap_or_else(|_| {
            Err(Error::Disconnected("workspace member deadline exceeded".into()))
        }),
    }
}

fn cancelled() -> Error {
    Error::Disconnected("workspace operation cancelled".into())
}
