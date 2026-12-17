use crate::{Client, Request, Response, Result, SemanticCursor, SemanticUpdate};

/// Incremental host evidence for the attached session, not a replica's replay state.
/// No task or event queue runs in the background. Dropping a pending read cancels it.
/// A failed or cancelled read leaves the last validated cursor unchanged.
pub struct SemanticSubscription<'a> {
    client: &'a Client,
    cursor: Option<SemanticCursor>,
}

impl Client {
    /// Subscribe to host semantic evidence. Requires negotiated support and history access.
    /// `None` starts with current evidence; a cursor resumes retained observations.
    pub async fn subscribe_semantic(
        &self,
        since: Option<SemanticCursor>,
    ) -> Result<SemanticSubscription<'_>> {
        self.preflight(&Request::SemanticWatch { since }).await?;
        Ok(SemanticSubscription {
            client: self,
            cursor: since,
        })
    }
}

impl SemanticSubscription<'_> {
    /// The last validated position. Persist it to resume after dropping this subscription.
    pub fn cursor(&self) -> Option<SemanticCursor> {
        self.cursor
    }

    /// Wait for the next bounded page. Handle `timeline.gap` before using transitions.
    /// An idle read has no discovery timer and does not hold the command stream.
    pub async fn next(&mut self) -> Result<SemanticUpdate> {
        match self
            .client
            .call(Request::SemanticWatch { since: self.cursor })
            .await?
        {
            Response::SemanticUpdate(update) => {
                self.cursor = Some(update.cursor);
                Ok(update)
            }
            _ => Err(crate::validation::unexpected()),
        }
    }
}
