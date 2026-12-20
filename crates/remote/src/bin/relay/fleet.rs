//! Coordinated local changes, not a distributed transaction. Never undo a revocation.
use super::{
    Result,
    control::{Change, Request, call},
    state,
};
use anyhow::{Context, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
struct Entry {
    state: PathBuf,
    release: String,
}

struct Node {
    state: PathBuf,
    change: Change,
}

impl Node {
    async fn restore(&self) -> Result<()> {
        let rollback = Change {
            expected: self.change.release.clone(),
            release: self.change.expected.clone(),
        };
        if call(&self.state, Request::Rollback(rollback))
            .await
            .is_err()
        {
            // The failed apply may already have restored its previous release.
            let status = call(&self.state, Request::Status).await?;
            ensure!(
                status["release"] == self.change.expected,
                "old release not confirmed"
            );
        }
        Ok(())
    }
}

pub(super) async fn deploy(manifest: &Path) -> Result<Value> {
    let entries: Vec<Entry> = serde_json::from_slice(&state::read(manifest, false)?)?;
    ensure!(
        !entries.is_empty(),
        "fleet manifest must contain at least one relay"
    );
    let mut nodes = Vec::new();
    let mut seen = HashSet::new();
    let mut policy = None;
    let mut revocation = false;
    for entry in entries {
        let state = state::open(&entry.state)?;
        ensure!(
            seen.insert(state.clone()),
            "duplicate fleet state directory"
        );
        let candidate = state::config(&state, &entry.release)?;
        let approved = policy.get_or_insert_with(|| candidate.approved.clone());
        ensure!(
            *approved == candidate.approved,
            "fleet candidates have different approved endpoints"
        );
        let status = call(&state, Request::Status).await?;
        let expected = status["release"]
            .as_str()
            .context("missing active release")?
            .to_owned();
        revocation |= !state::config(&state, &expected)?
            .approved
            .is_subset(approved);
        let change = Change {
            expected,
            release: entry.release,
        };
        call(&state, Request::Prepare(change.clone())).await?;
        nodes.push(Node { state, change });
    }
    for (index, node) in nodes.iter().enumerate() {
        if let Err(error) = call(&node.state, Request::Apply(node.change.clone())).await {
            let mut unconfirmed = Vec::new();
            // Include the failed node: a lost reply does not prove the change failed.
            let action = if revocation {
                for stale in &nodes[index..] {
                    if call(&stale.state, Request::Quarantine(stale.change.clone()))
                        .await
                        .is_err()
                    {
                        unconfirmed.push(stale.state.clone());
                    }
                }
                "confirmed revocations retained; quarantine requested for remaining relays"
            } else {
                for changed in nodes[..=index].iter().rev() {
                    if changed.restore().await.is_err() {
                        unconfirmed.push(changed.state.clone());
                    }
                }
                "restoration requested for affected relays"
            };
            let error = error.context(format!("fleet deployment failed; {action}"));
            return if unconfirmed.is_empty() {
                Err(error)
            } else {
                Err(error.context(format!(
                    "isolate unconfirmed relays before allowing traffic: {unconfirmed:?}"
                )))
            };
        }
    }
    Ok(json!({"healthy": true, "relays": nodes.len()}))
}
