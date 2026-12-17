use super::{
    Boundary, Command, CommandKey, Document, ExecutionMetadata, Gaps, HistoryMatch, Order, Outcome,
    Query, Reference, Unavailable,
};
use crate::{Result, SessionId, ShellProtocol};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Compound evidence filters. Empty `All` matches everything; empty `Any` matches nothing.
/// A negation inverts a predicate, including its treatment of unknown evidence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Filter {
    /// Existing filters retain their AND semantics; their presentation order is ignored.
    Match(Query),
    All(Vec<Filter>),
    Any(Vec<Filter>),
    Not(Box<Filter>),
    Protocol(ShellProtocol),
    Command(CommandKey),
    ChildOf(CommandKey),
    Prompt {
        document: uuid::Uuid,
        prompt_id: u64,
    },
    Duration {
        minimum: Option<Duration>,
        maximum: Option<Duration>,
    },
    Outcome(Outcome),
    OutputUnavailable(Unavailable),
}

impl Default for Filter {
    fn default() -> Self {
        Self::All(Vec::new())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryQuery {
    pub filter: Filter,
    pub order: Order,
}

impl From<Query> for HistoryQuery {
    fn from(query: Query) -> Self {
        Self {
            order: query.order,
            filter: Filter::Match(query),
        }
    }
}

/// Shared evidence for live and durable history. Old archive records lack metadata.
#[derive(Clone, Copy)]
pub(super) struct Evidence<'a> {
    pub reference: Reference,
    pub command_id: Option<u64>,
    pub protocol: ShellProtocol,
    pub boundary: Boundary,
    pub exit_code: Option<i32>,
    pub text: Option<&'a str>,
    pub unavailable: Option<Unavailable>,
    pub execution: Option<ExecutionMetadata>,
}

impl<'a> From<&'a Command> for Evidence<'a> {
    fn from(command: &'a Command) -> Self {
        Self {
            reference: command.reference,
            command_id: Some(command.command_id),
            protocol: command.protocol,
            boundary: command.boundary,
            exit_code: command.exit_code,
            text: command.output.text(),
            unavailable: match command.output {
                super::Output::Unavailable(reason) => Some(reason),
                _ => None,
            },
            execution: Some(command.execution),
        }
    }
}

impl HistoryQuery {
    /// Bound recursive work before searching or accepting a serialized cursor.
    pub fn validate(&self) -> Result<()> {
        fn visit(filter: &Filter, depth: usize, remaining: &mut usize) -> Result<()> {
            if depth > 16 || *remaining == 0 {
                return Err("history filter exceeds 16 levels or 256 predicates".into());
            }
            *remaining -= 1;
            match filter {
                Filter::All(filters) | Filter::Any(filters) => {
                    for filter in filters {
                        visit(filter, depth + 1, remaining)?;
                    }
                }
                Filter::Not(filter) => visit(filter, depth + 1, remaining)?,
                Filter::Duration {
                    minimum: Some(minimum),
                    maximum: Some(maximum),
                } if minimum > maximum => return Err("history duration bounds are reversed".into()),
                _ => {}
            }
            Ok(())
        }
        visit(&self.filter, 1, &mut 256)
    }

    pub(super) fn matches(&self, evidence: Evidence<'_>) -> bool {
        self.filter.matches(evidence)
    }
}

impl Filter {
    fn matches(&self, evidence: Evidence<'_>) -> bool {
        match self {
            Self::Match(query) => query.matches(
                evidence.reference,
                evidence.boundary,
                evidence.exit_code,
                evidence.text,
            ),
            Self::All(filters) => filters.iter().all(|filter| filter.matches(evidence)),
            Self::Any(filters) => filters.iter().any(|filter| filter.matches(evidence)),
            Self::Not(filter) => !filter.matches(evidence),
            Self::Protocol(protocol) => *protocol == evidence.protocol,
            Self::Command(key) => {
                key.document == evidence.reference.document
                    && Some(key.command_id) == evidence.command_id
            }
            Self::ChildOf(key) => {
                key.document == evidence.reference.document
                    && evidence
                        .execution
                        .is_some_and(|metadata| metadata.parent_id == Some(key.command_id))
            }
            Self::Prompt {
                document,
                prompt_id,
            } => {
                *document == evidence.reference.document
                    && evidence
                        .execution
                        .is_some_and(|metadata| metadata.prompt_id == Some(*prompt_id))
            }
            Self::Duration { minimum, maximum } => evidence
                .execution
                .and_then(|metadata| metadata.duration)
                .is_some_and(|duration| {
                    minimum.is_none_or(|min| duration >= min)
                        && maximum.is_none_or(|max| duration <= max)
                }),
            Self::Outcome(outcome) => {
                *outcome == Outcome::from_status(evidence.boundary, evidence.exit_code)
            }
            Self::OutputUnavailable(reason) => evidence.unavailable == Some(*reason),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryCursor {
    document: uuid::Uuid,
    high_water: u64,
    sequence: u64,
    query: HistoryQuery,
}

#[derive(Debug, Serialize)]
pub struct HistoryPage<'a> {
    pub commands: Vec<&'a Command>,
    pub next: Option<HistoryCursor>,
    pub gaps: Gaps,
    pub scanned: usize,
}

impl Document {
    pub fn query_history<'a, 'q>(
        &'a self,
        query: &'q HistoryQuery,
    ) -> Result<impl Iterator<Item = &'a Command> + use<'a, 'q>> {
        query.validate()?;
        Ok(self
            .ordered(query.order)
            .filter(move |command| query.matches((*command).into())))
    }

    /// Both limits are 1..=256. Empty pages may have a continuation cursor.
    /// Appends after the first page stay outside this scan.
    pub fn history_page<'a>(
        &'a self,
        query: &HistoryQuery,
        cursor: Option<&HistoryCursor>,
        limit: usize,
        scan_limit: usize,
    ) -> Result<HistoryPage<'a>> {
        query.validate()?;
        if !(1..=256).contains(&limit) || !(1..=256).contains(&scan_limit) {
            return Err("history result and scan limits must be in 1..=256".into());
        }
        if cursor.is_some_and(|cursor| {
            cursor.document != self.id
                || cursor.query != *query
                || cursor.high_water > self.next_sequence
                || cursor.sequence > cursor.high_water
        }) {
            return Err("history cursor does not belong to this document or query".into());
        }
        let high_water = cursor.map_or(self.next_sequence, |cursor| cursor.high_water);
        let mut remaining = self.ordered(query.order).filter(|command| {
            command.reference.sequence <= high_water
                && cursor.is_none_or(|cursor| match query.order {
                    Order::OldestFirst => command.reference.sequence > cursor.sequence,
                    Order::NewestFirst => command.reference.sequence < cursor.sequence,
                })
        });
        let mut commands = Vec::new();
        let mut scanned = 0;
        let mut sequence = cursor.map_or(0, |cursor| cursor.sequence);
        while scanned < scan_limit && commands.len() < limit {
            let Some(command) = remaining.next() else {
                break;
            };
            scanned += 1;
            sequence = command.reference.sequence;
            if query.matches(command.into()) {
                commands.push(command);
            }
        }
        let next = remaining.next().map(|_| HistoryCursor {
            document: self.id,
            high_water,
            sequence,
            query: query.clone(),
        });
        Ok(HistoryPage {
            commands,
            next,
            gaps: self.gaps,
            scanned,
        })
    }

    pub(super) fn ordered(&self, order: Order) -> impl Iterator<Item = &Command> {
        let newest = order == Order::NewestFirst;
        self.commands
            .iter()
            .rev()
            .take(if newest { usize::MAX } else { 0 })
            .chain(
                self.commands
                    .iter()
                    .take(if newest { 0 } else { usize::MAX }),
            )
    }
}

/// The caller selects authorized sources. Keys never relate commands across documents.
/// Results stay borrowed; source order is caller order, then query order within each source.
pub fn search_history_query<'a>(
    sources: impl IntoIterator<Item = (SessionId, &'a Document)> + 'a,
    query: &'a HistoryQuery,
) -> Result<impl Iterator<Item = HistoryMatch<'a>> + 'a> {
    query.validate()?;
    Ok(sources.into_iter().flat_map(move |(source, document)| {
        document
            .ordered(query.order)
            .filter(move |command| query.matches((*command).into()))
            .map(move |command| HistoryMatch { source, command })
    }))
}

#[cfg(test)]
mod tests;
