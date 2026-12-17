#[cfg(test)]
mod tests;

use super::{Boundary, Command, Document, Gaps, Reference, index};
use crate::{Result, SessionId};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitFilter {
    #[default]
    Any,
    Success,
    Failure,
    Code(i32),
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    #[default]
    Any,
    Available,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    #[default]
    OldestFirst,
    NewestFirst,
}

/// Filters combine with AND. Literals are case-sensitive UTF-8 text, not patterns.
/// An empty literal matches no commands. References are exclusive bounds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Query {
    pub literal: Option<String>,
    pub exit: ExitFilter,
    pub boundary: Option<Boundary>,
    pub availability: Availability,
    pub after: Option<Reference>,
    pub before: Option<Reference>,
    pub order: Order,
}

impl Query {
    pub(super) fn matches(
        &self,
        reference: Reference,
        boundary: Boundary,
        exit_code: Option<i32>,
        text: Option<&str>,
    ) -> bool {
        if self.after.is_some_and(|bound| {
            bound.document != reference.document || reference.sequence <= bound.sequence
        }) || self.before.is_some_and(|bound| {
            bound.document != reference.document || reference.sequence >= bound.sequence
        }) {
            return false;
        }
        let exit = match self.exit {
            ExitFilter::Any => true,
            ExitFilter::Success => exit_code == Some(0),
            ExitFilter::Failure => exit_code.is_some_and(|code| code != 0),
            ExitFilter::Code(code) => exit_code == Some(code),
            ExitFilter::Unknown => exit_code.is_none(),
        };
        exit && self.boundary.is_none_or(|wanted| wanted == boundary)
            && match self.availability {
                Availability::Any => true,
                Availability::Available => text.is_some(),
                Availability::Unavailable => text.is_none(),
            }
            && self.literal.as_ref().is_none_or(|literal| {
                !literal.is_empty() && text.is_some_and(|text| text.contains(literal))
            })
    }
}

/// Opaque keyset cursor. It binds the query and excludes later appends.
/// Eviction can remove results between pages; `Page::gaps` reports retention gaps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageCursor {
    document: uuid::Uuid,
    high_water: u64,
    sequence: u64,
    query: Query,
}

#[derive(Debug, Serialize)]
pub struct Page<'a> {
    pub commands: Vec<&'a Command>,
    pub next: Option<PageCursor>,
    pub gaps: Gaps,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Navigation {
    Previous,
    Next,
    First,
    Last,
}

#[derive(Debug)]
pub struct HistoryMatch<'a> {
    pub source: SessionId,
    pub command: &'a Command,
}

/// Search borrowed sessions without copying output or creating a global index.
/// Source order comes from the caller; query order applies within each document.
/// Supplying a source is the host's authorization to read it.
pub fn search_history<'a>(
    sources: impl IntoIterator<Item = (SessionId, &'a Document)> + 'a,
    query: &'a Query,
) -> impl Iterator<Item = HistoryMatch<'a>> + 'a {
    sources.into_iter().flat_map(move |(source, document)| {
        document
            .query(query)
            .map(move |command| HistoryMatch { source, command })
    })
}

impl Document {
    /// Filter immutable commands lazily without allocating output or snapshots.
    pub fn query<'a, 'q>(
        &'a self,
        query: &'q Query,
    ) -> impl Iterator<Item = &'a Command> + use<'a, 'q> {
        let newest = query.order == Order::NewestFirst;
        let needed = query.literal.as_deref().map(index);
        self.commands
            .iter()
            .rev()
            .take(if newest { usize::MAX } else { 0 })
            .chain(
                self.commands
                    .iter()
                    .take(if newest { 0 } else { usize::MAX }),
            )
            .filter(move |command| {
                needed.is_none_or(|needed| {
                    command
                        .index
                        .iter()
                        .zip(needed)
                        .all(|(have, need)| have & need == need)
                }) && query.matches(
                    command.reference,
                    command.boundary,
                    command.exit_code,
                    command.output.text(),
                )
            })
    }

    pub fn page<'a>(
        &'a self,
        query: &Query,
        cursor: Option<&PageCursor>,
        limit: usize,
    ) -> Result<Page<'a>> {
        if !(1..=256).contains(&limit) {
            return Err("document page limit must be in 1..=256".into());
        }
        if cursor.is_some_and(|cursor| {
            cursor.document != self.id
                || cursor.query != *query
                || cursor.high_water > self.next_sequence
                || cursor.sequence > cursor.high_water
        }) {
            return Err("document cursor does not belong to this query".into());
        }
        let high_water = cursor.map_or(self.next_sequence, |cursor| cursor.high_water);
        // The iterator borrows the query, but returned commands borrow only the document.
        let mut matches = self.query(query).filter(|command| {
            command.reference.sequence <= high_water
                && cursor.is_none_or(|cursor| match query.order {
                    Order::OldestFirst => command.reference.sequence > cursor.sequence,
                    Order::NewestFirst => command.reference.sequence < cursor.sequence,
                })
        });
        let commands: Vec<_> = matches.by_ref().take(limit).collect();
        let next = if matches.next().is_some() {
            commands.last().map(|command| PageCursor {
                document: self.id,
                high_water,
                sequence: command.reference.sequence,
                query: query.clone(),
            })
        } else {
            None
        };
        Ok(Page {
            commands,
            next,
            gaps: self.gaps,
        })
    }

    /// Navigate retained matching commands. Direction ignores query presentation order.
    /// Foreign document references never select a command.
    pub fn navigate(
        &self,
        reference: Reference,
        direction: Navigation,
        query: &Query,
    ) -> Option<&Command> {
        if reference.document != self.id {
            return None;
        }
        let mut matches = self.commands.iter().filter(|command| {
            query.matches(
                command.reference,
                command.boundary,
                command.exit_code,
                command.output.text(),
            )
        });
        match direction {
            Navigation::Previous => matches
                .rev()
                .find(|command| command.reference.sequence < reference.sequence),
            Navigation::Next => {
                matches.find(|command| command.reference.sequence > reference.sequence)
            }
            Navigation::First => matches.next(),
            Navigation::Last => matches.last(),
        }
    }
}
