use super::*;
use std::collections::{HashMap, HashSet, VecDeque};

impl WorkflowSpec {
    /// Validate without touching a scheduler or submitting input.
    pub fn validate(&self) -> Result<(), WorkflowError> {
        if self.steps.is_empty() || self.steps.len() > MAX_STEPS {
            return Err(invalid(None, "workflow requires 1..=1024 steps"));
        }
        if !(1..=MAX_STEPS).contains(&self.max_concurrency)
            || !(1..=MAX_STEPS).contains(&self.max_steps_per_poll)
            || !(1..=MAX_INPUT_BYTES).contains(&self.max_input_bytes_per_poll)
        {
            return Err(invalid(
                None,
                "workflow limits must be nonzero and within hard bounds",
            ));
        }
        if self.max_output_bytes > MAX_OUTPUT_BYTES {
            return Err(invalid(None, "retained output limit exceeds 16 MiB"));
        }
        let mut ids = HashMap::with_capacity(self.steps.len());
        let mut input_bytes = 0usize;
        let mut condition_bytes = SizeLimit(4 * MAX_INPUT_BYTES);
        for (index, step) in self.steps.iter().enumerate() {
            if step.id.is_empty()
                || step.id.len() > 128
                || ids.insert(step.id.as_str(), index).is_some()
            {
                return Err(invalid(
                    Some(&step.id),
                    "step IDs must be unique and contain 1..=128 bytes",
                ));
            }
            if step.dependencies.len() > MAX_STEPS {
                return Err(invalid(Some(&step.id), "too many dependencies"));
            }
            match &step.action {
                WorkflowAction::Input { bytes, .. } | WorkflowAction::InputFrom { bytes, .. } => {
                    input_bytes = input_bytes.saturating_add(bytes.len());
                    if input_bytes > MAX_INPUT_BYTES || bytes.len() > self.max_input_bytes_per_poll
                    {
                        return Err(invalid(
                            Some(&step.id),
                            "input exceeds the total or atomic poll byte bound",
                        ));
                    }
                }
                WorkflowAction::Subscribe { matches, .. } if !(1..=MAX_STEPS).contains(matches) => {
                    return Err(invalid(
                        Some(&step.id),
                        "subscription matches must be 1..=1024",
                    ));
                }
                _ => {}
            }
            if let Some(condition) = condition(&step.action) {
                validate_condition(condition)
                    .map_err(|message| invalid(Some(&step.id), message))?;
                serde_json::to_writer(&mut condition_bytes, condition)
                    .map_err(|_| invalid(Some(&step.id), "condition data exceeds 4 MiB"))?;
            }
        }
        let mut incoming = vec![0usize; self.steps.len()];
        let mut outgoing = vec![Vec::new(); self.steps.len()];
        for (index, step) in self.steps.iter().enumerate() {
            let mut dependencies =
                HashSet::with_capacity(step.dependencies.len() + usize::from(step.when.is_some()));
            for name in &step.dependencies {
                let dependency = *ids
                    .get(name.as_str())
                    .ok_or_else(|| invalid(Some(&step.id), "unknown dependency"))?;
                if !dependencies.insert(dependency) {
                    return Err(invalid(Some(&step.id), "duplicate dependency"));
                }
            }
            if let Some(branch) = &step.when {
                let dependency = *ids
                    .get(branch.step.as_str())
                    .ok_or_else(|| invalid(Some(&step.id), "unknown branch dependency"))?;
                if !matches!(self.steps[dependency].action, WorkflowAction::Branch { .. }) {
                    return Err(invalid(Some(&step.id), "when must refer to a branch step"));
                }
                dependencies.insert(dependency);
            }
            if let WorkflowAction::InputFrom { step: source, .. } = &step.action {
                let dependency = *ids
                    .get(source.as_str())
                    .ok_or_else(|| invalid(Some(&step.id), "unknown input observation"))?;
                if self.steps[dependency].session != step.session
                    || !matches!(
                        self.steps[dependency].action,
                        WorkflowAction::Wait { .. }
                            | WorkflowAction::Subscribe { .. }
                            | WorkflowAction::Capture
                    )
                {
                    return Err(invalid(
                        Some(&step.id),
                        "input observation must be a same-session wait, subscription or capture",
                    ));
                }
                dependencies.insert(dependency);
            }
            incoming[index] = dependencies.len();
            for dependency in dependencies {
                outgoing[dependency].push(index);
            }
        }
        let mut ready: VecDeque<_> = incoming
            .iter()
            .enumerate()
            .filter_map(|(index, count)| (*count == 0).then_some(index))
            .collect();
        let mut visited = 0;
        while let Some(index) = ready.pop_front() {
            visited += 1;
            for &dependent in &outgoing[index] {
                incoming[dependent] -= 1;
                if incoming[dependent] == 0 {
                    ready.push_back(dependent);
                }
            }
        }
        if visited != self.steps.len() {
            return Err(invalid(None, "workflow dependencies contain a cycle"));
        }
        Ok(())
    }
}

fn condition(action: &WorkflowAction) -> Option<&Condition> {
    match action {
        WorkflowAction::Wait { condition }
        | WorkflowAction::Subscribe { condition, .. }
        | WorkflowAction::Branch { condition } => Some(condition),
        _ => None,
    }
}

fn validate_condition(root: &Condition) -> Result<(), &'static str> {
    let mut stack = vec![(root, 1usize)];
    let mut nodes = 0;
    while let Some((condition, depth)) = stack.pop() {
        nodes += 1;
        if nodes > MAX_STEPS || depth > 32 {
            return Err("condition exceeds 1024 nodes or depth 32");
        }
        match condition {
            Condition::All(children) | Condition::Any(children) => {
                if children.len() + stack.len() + nodes > MAX_STEPS {
                    return Err("condition exceeds 1024 nodes");
                }
                stack.extend(children.iter().map(|child| (child, depth + 1)));
            }
            Condition::Not(child)
            | Condition::Fresh {
                condition: child, ..
            } => stack.push((child, depth + 1)),
            _ => {}
        }
    }
    Ok(())
}

fn invalid(step: Option<&str>, message: &str) -> WorkflowError {
    WorkflowError {
        code: WorkflowErrorCode::InvalidSpec,
        message: message.into(),
        step: step.map(str::to_owned),
        details: None,
    }
}

/// Count serialized bytes without allocating a second copy of condition strings.
struct SizeLimit(usize);
impl std::io::Write for SizeLimit {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.0 {
            return Err(std::io::Error::other("size bound exceeded"));
        }
        self.0 -= bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
