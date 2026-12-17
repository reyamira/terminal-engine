#[cfg(test)]
mod tests;

use super::{Archive, ArchivedCommand};
use crate::{Result, SessionId, document::Query};
use serde::{Deserialize, Serialize};

/// Empty `sources` selects every source in this host-authorized archive.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ArchiveQuery {
    pub query: Query,
    pub sources: Vec<SessionId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveCursor {
    pub(super) archive: uuid::Uuid,
    pub(super) high_water: u64,
    pub(super) position: u64,
    pub(super) query: ArchiveQuery,
}

#[derive(Debug, Serialize)]
pub struct ArchivePage {
    pub commands: Vec<(u64, ArchivedCommand)>,
    /// Continue even when commands is empty: the scan budget may exclude matches.
    pub next: Option<ArchiveCursor>,
    pub scanned: usize,
    /// Cursors below this value have been evicted, or never existed.
    pub oldest_available: Option<u64>,
}

pub(super) fn validate_limits(
    sources: &[SessionId],
    limit: usize,
    scan_limit: usize,
) -> Result<()> {
    if !(1..=256).contains(&limit) || !(1..=256).contains(&scan_limit) {
        return Err("history query and scan limits must be in 1..=256".into());
    }
    if sources.len() > 256 {
        return Err("history source filter exceeds 256 sessions".into());
    }
    Ok(())
}

impl Archive {
    /// Search across committed sessions in insertion or reverse insertion order.
    /// `limit` and `scan_limit` must be 1..=256. Each scan decodes at most 8 MiB.
    /// Cursors bind the query, archive handle, and initial committed high-water mark.
    /// This performs database IO; run outside the terminal parsing thread.
    pub fn query(
        &self,
        query: &ArchiveQuery,
        cursor: Option<&ArchiveCursor>,
        limit: usize,
        scan_limit: usize,
    ) -> Result<ArchivePage> {
        validate_limits(&query.sources, limit, scan_limit)?;
        if cursor.is_some_and(|cursor| cursor.archive != self.0.id || cursor.query != *query) {
            return Err("history cursor does not belong to this query or archive".into());
        }
        let page = self.0.state.store.scan(
            query.query.order,
            &query.sources,
            cursor.map(|cursor| (cursor.high_water, cursor.position)),
            limit,
            scan_limit,
            |entry| {
                query
                    .query
                    .matches(
                        entry.command.reference,
                        entry.command.boundary,
                        entry.command.exit_code,
                        entry.command.output.text(),
                    )
                    .then_some(entry.command)
            },
        )?;
        Ok(ArchivePage {
            commands: page.commands,
            next: page.next.map(|(high_water, position)| ArchiveCursor {
                archive: self.0.id,
                high_water,
                position,
                query: query.clone(),
            }),
            scanned: page.scanned,
            oldest_available: page.oldest_available,
        })
    }
}
