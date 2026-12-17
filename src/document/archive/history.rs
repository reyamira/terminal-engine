use super::{Archive, ArchivedCommand};
use crate::{
    Result, SessionId,
    document::{ExecutionMetadata, ExecutionResult, HistoryQuery},
};
use serde::{Deserialize, Serialize};

/// New archive evidence is additive; legacy records retain unknown metadata.
/// The flattened command preserves the existing archive record format.
#[derive(Debug, Serialize, Deserialize)]
pub struct ArchivedExecution {
    #[serde(flatten)]
    pub command: ArchivedCommand,
    #[serde(default)]
    pub command_id: Option<u64>,
    #[serde(default)]
    pub execution: Option<ExecutionMetadata>,
}

impl ArchivedExecution {
    pub fn result(&self) -> ExecutionResult {
        ExecutionResult::new(
            self.command.boundary,
            self.command.exit_code,
            self.execution,
            &self.command.output,
        )
    }

    pub(super) fn evidence(&self) -> crate::document::history::Evidence<'_> {
        crate::document::history::Evidence {
            reference: self.command.reference,
            command_id: self.command_id,
            protocol: self.command.protocol,
            boundary: self.command.boundary,
            exit_code: self.command.exit_code,
            text: self.command.output.text(),
            unavailable: match self.command.output {
                crate::document::Output::Unavailable(reason) => Some(reason),
                _ => None,
            },
            execution: self.execution,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveHistoryCursor {
    pub(super) archive: uuid::Uuid,
    pub(super) high_water: u64,
    pub(super) position: u64,
    pub(super) query: HistoryQuery,
    pub(super) sources: Vec<SessionId>,
}

#[derive(Debug, Serialize)]
pub struct ArchiveHistoryPage {
    pub commands: Vec<(u64, ArchivedExecution)>,
    pub next: Option<ArchiveHistoryCursor>,
    pub scanned: usize,
    pub oldest_available: Option<u64>,
}

impl Archive {
    /// Search committed history using compound predicates and explicit relationships.
    /// Sources are host-authorized; empty selects all. Limits and scans are 1..=256.
    /// Each scan decodes at most 8 MiB, including nonmatching records.
    pub fn query_history(
        &self,
        query: &HistoryQuery,
        sources: &[SessionId],
        cursor: Option<&ArchiveHistoryCursor>,
        limit: usize,
        scan_limit: usize,
    ) -> Result<ArchiveHistoryPage> {
        query.validate()?;
        super::query::validate_limits(sources, limit, scan_limit)?;
        if cursor.is_some_and(|cursor| {
            cursor.archive != self.0.id || cursor.query != *query || cursor.sources != sources
        }) {
            return Err("history cursor does not belong to this query or archive".into());
        }
        let page = self.0.state.store.scan(
            query.order,
            sources,
            cursor.map(|cursor| (cursor.high_water, cursor.position)),
            limit,
            scan_limit,
            |command| query.matches(command.evidence()).then_some(command),
        )?;
        Ok(ArchiveHistoryPage {
            commands: page.commands,
            next: page
                .next
                .map(|(high_water, position)| ArchiveHistoryCursor {
                    archive: self.0.id,
                    high_water,
                    position,
                    query: query.clone(),
                    sources: sources.to_vec(),
                }),
            scanned: page.scanned,
            oldest_available: page.oldest_available,
        })
    }
}
