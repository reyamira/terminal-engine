use super::*;
use std::collections::{HashMap, HashSet, VecDeque};

impl WorkflowSpec {
    /// Validate without touching a scheduler or submitting input.
    pub fn validate(&self) -> Result<(), WorkflowError> {
        self.validate_with_limits(&WorkflowLimits::default())
    }

    /// Validate against trusted host ceilings without submitting input.
    pub fn validate_with_limits(&self, limits: &WorkflowLimits) -> Result<(), WorkflowError> {
        limits.validate()?;
        if self.steps.is_empty() || self.steps.len() > limits.max_steps {
            return Err(invalid(
                None,
                "workflow step count exceeds host limits or is zero",
            ));
        }
        if !(1..=limits.max_concurrency).contains(&self.max_concurrency)
            || !(1..=limits.max_steps_per_poll).contains(&self.max_steps_per_poll)
            || !(1..=limits.max_input_bytes_per_poll).contains(&self.max_input_bytes_per_poll)
        {
            return Err(invalid(
                None,
                "workflow budgets must be nonzero and within host limits",
            ));
        }
        if self.max_output_bytes > limits.max_output_bytes {
            return Err(invalid(None, "retained output limit exceeds host limit"));
        }
        let mut ids = HashMap::with_capacity(self.steps.len());
        let mut input_bytes = 0usize;
        let mut condition_bytes = SizeLimit(limits.max_condition_bytes);
        for (index, step) in self.steps.iter().enumerate() {
            if step.id.is_empty()
                || step.id.len() > limits.max_step_id_bytes
                || ids.insert(step.id.as_str(), index).is_some()
            {
                return Err(invalid(
                    Some(&step.id),
                    "step IDs must be unique, nonempty, and within the host byte limit",
                ));
            }
            if step.dependencies.len() > limits.max_dependencies_per_step {
                return Err(invalid(Some(&step.id), "too many dependencies"));
            }
            match &step.action {
                WorkflowAction::Input { bytes, .. } | WorkflowAction::InputFrom { bytes, .. } => {
                    input_bytes = input_bytes.checked_add(bytes.len()).ok_or_else(|| {
                        invalid(Some(&step.id), "total input byte count overflows")
                    })?;
                    if input_bytes > limits.max_input_bytes
                        || bytes.len() > self.max_input_bytes_per_poll
                    {
                        return Err(invalid(
                            Some(&step.id),
                            "input exceeds the total or atomic poll byte bound",
                        ));
                    }
                }
                WorkflowAction::Subscribe { matches, .. }
                    if !(1..=limits.max_subscription_matches).contains(matches) =>
                {
                    return Err(invalid(
                        Some(&step.id),
                        "subscription matches must be nonzero and within the host limit",
                    ));
                }
                _ => {}
            }
            if let Some(condition) = condition(&step.action) {
                validate_condition(condition, limits)
                    .map_err(|message| invalid(Some(&step.id), message))?;
                serde_json::to_writer(&mut condition_bytes, condition).map_err(|_| {
                    invalid(Some(&step.id), "condition data exceeds host byte limit")
                })?;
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

fn validate_condition(root: &Condition, limits: &WorkflowLimits) -> Result<(), &'static str> {
    let mut stack = vec![(root, 1usize)];
    let mut remaining = limits.max_condition_nodes;
    while let Some((condition, depth)) = stack.pop() {
        remaining = remaining
            .checked_sub(1)
            .ok_or("condition exceeds host node limit")?;
        if depth > limits.max_condition_depth {
            return Err("condition exceeds host depth limit");
        }
        match condition {
            Condition::All(children) | Condition::Any(children) => {
                if children.len() > remaining.saturating_sub(stack.len()) {
                    return Err("condition exceeds host node limit");
                }
                if !children.is_empty() && depth == limits.max_condition_depth {
                    return Err("condition exceeds host depth limit");
                }
                stack.extend(children.iter().map(|child| (child, depth + 1)));
            }
            Condition::Not(child)
            | Condition::Fresh {
                condition: child, ..
            } => {
                if depth == limits.max_condition_depth {
                    return Err("condition exceeds host depth limit");
                }
                stack.push((child, depth + 1));
            }
            _ => {}
        }
    }
    Ok(())
}

pub(super) fn invalid(step: Option<&str>, message: &str) -> WorkflowError {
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
