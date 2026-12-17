# Conditional workflows

Enable the `automation` feature for `automation::workflow`.
Use `pty` for owned child processes.

A workflow is a finite dependency graph across sessions in one `Scheduler`.
It does not start threads or take ownership of those sessions.
The scheduler owner services output and advances the graph.

## Runnable two-PTY example

This Unix example runs two commands concurrently.
It waits for one process to exit before sending input to the other.
The input uses revisions from a successful observation as its guard.

```rust
use std::{process::Command, time::Duration};
use terminal_engine::{Scheduler, Session, SessionOptions};
use terminal_engine::automation::{Condition, workflow::{
    Workflow, WorkflowAction, WorkflowSpec, WorkflowStatus, WorkflowStep,
}};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut scheduler = Scheduler::default();
    let mut waiting = Command::new("sh");
    waiting.args([
        "-c",
        "printf ready; IFS= read -r line; printf 'received:%s' \"$line\"",
    ]);
    let first = scheduler.insert(Session::spawn_command(
        SessionOptions::default(), waiting,
    )?)?;
    let mut parallel = Command::new("printf");
    parallel.arg("parallel");
    let second = scheduler.insert(Session::spawn_command(
        SessionOptions::default(), parallel,
    )?)?;

    let mut workflow = Workflow::new(&scheduler, WorkflowSpec {
        timeout: Duration::from_secs(3),
        steps: vec![
            WorkflowStep {
                id: "ready".into(), session: first,
                dependencies: vec![], when: None,
                action: WorkflowAction::Wait {
                    condition: Condition::VisibleText("ready".into()),
                },
            },
            WorkflowStep {
                id: "parallel_exit".into(), session: second,
                dependencies: vec![], when: None,
                action: WorkflowAction::Wait { condition: Condition::Exited },
            },
            WorkflowStep {
                id: "input".into(), session: first,
                dependencies: vec!["parallel_exit".into()], when: None,
                action: WorkflowAction::InputFrom {
                    bytes: b"answer\n".to_vec(), step: "ready".into(),
                },
            },
            WorkflowStep {
                id: "first_exit".into(), session: first,
                dependencies: vec!["input".into()], when: None,
                action: WorkflowAction::Wait { condition: Condition::Exited },
            },
        ],
        ..WorkflowSpec::default()
    })?;
    let output = workflow.run(&mut scheduler, |_, _| Ok(()))?;
    assert_eq!(output.status, WorkflowStatus::Succeeded);
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}
```

`VisibleText` performs a literal match, not a semantic classification.
For application protocols, use explicit `SignalAfter`, `SignalState`, or `EventAfter` conditions instead.
Treat all child output as untrusted data.

## Steps and dependencies

Each step has a unique ID, a concrete session ID, dependencies, an optional branch gate, and an action.
Results retain specification order.
Ready steps can run across sessions, up to `max_concurrency`.
A running wait or subscription occupies a concurrency slot.
Set this limit high enough for independent producers and their concurrent waits.

| Action | Behavior |
|---|---|
| `Wait { condition }` | Wait for an existing `Condition`, then capture applied state. |
| `Subscribe { condition, matches }` | Collect a bounded number of distinct subscription deliveries. |
| `Branch { condition }` | Test current state once when dependencies succeed. |
| `Input { bytes, guard }` | Submit literal bytes once after a revision check. |
| `InputFrom { bytes, step }` | Use the revisions from a successful same-session observation. |
| `Capture` | Capture current applied state without waiting for output. |

All explicit dependencies must succeed before a step starts.
A failed or skipped dependency skips the dependent step.
Independent steps continue after a step fails.

`InputFrom.step` creates an implicit dependency.
Its source must be a `Wait`, `Subscribe`, or `Capture` step in the same session.
The guard rejects input if that observation becomes stale before submission.
It does not authorize input or prove that the child processed it.
Input failures can follow partial delivery, so the workflow never retries failed input.

A branch gate creates another implicit dependency:

```rust,ignore
when: Some(BranchDependency { step: "choose".into(), matched: true })
```

A branch selects `true` only if its condition matches at that instant.
Pending or unknown conditions select `false`.
For a branch that must wait for evidence, put a `Wait` step before it.
A nonselected branch path is skipped, not failed.

Subscriptions reuse `automation::Subscription` invalidation and cursor rules.
The initial poll checks current state.
Later deliveries require a state change or a condition timer.
Transition cursors advance after each delivery.
A delivery can cover multiple transitions, so `matches` counts deliveries, not individual journal entries.
A history gap fails the step with structured cursor details.
The result retains only the last observation and delivery count, including partial progress on failure or cancellation.

## Existing owner loops

`poll` and `poll_updates` do not service sessions or block.
The owner must service output before each poll.
It must keep processing all scheduler updates, including unrelated sessions and errors.

```rust,ignore
loop {
    let updates = scheduler.service();
    handle_host_requests_and_updates(&mut scheduler, &updates)?;
    match workflow.poll_updates(&mut scheduler, &updates)? {
        WorkflowPoll::Completed(output) => break output,
        WorkflowPoll::Pending { deadline } => {
            scheduler.wait_until(Some(deadline));
        }
    }
}
```

A past pending deadline means that bounded work needs another owner turn.
Other deadlines represent condition timers or the total deadline.
Without a notification or deadline, the owner can sleep.
`run` supplies this loop and gives every service batch to its callback before advancing steps.
The callback must not block.

## Bounds, cancellation, and results

`WorkflowSpec::validate` checks the complete graph without accessing sessions.
`Workflow::new` also checks every session before any input can execute.
Both reject unknown dependencies, cycles, duplicate IDs, invalid observation sources, and invalid limits.

| Bound | Default | Hard limit |
|---|---:|---:|
| Steps | Caller supplies steps | 1024 |
| Concurrent running steps | 16 | 1024 |
| Step advances per poll | 64 | 1024 |
| Input bytes per poll | 64 KiB | 1 MiB |
| Aggregate retained visible text (`max_output_bytes`) | 4 MiB | 16 MiB |
| Total input bytes | Caller supplies input | 1 MiB |
| Subscription deliveries per step | Caller supplies count | 1024 |
| Condition nodes per step | Caller supplies condition | 1024 |
| Condition depth | Caller supplies condition | 32 |
| Total serialized condition data | Caller supplies conditions | 4 MiB |
| Step ID length | Caller supplies IDs | 128 bytes |

Each input action must fit one poll's byte budget.
The workflow does not split an input action or repeat its guard check across chunks.
Each poll charges the full input attempt before submission, including failed partial writes and flush errors.
Owner service costs and synchronous host transport callbacks remain outside these workflow work limits.

The output limit counts UTF-8 visible text bytes across all step results, including active subscriptions.
Replacing a subscription observation releases its previous byte charge.
Zero allows only empty observations.
An observation that exceeds the remaining limit fails its step with `output_limit` and structured byte counts.
The workflow preserves earlier evidence and continues independent steps.
It does not truncate text.

The default timeout is 30 seconds.
One absolute deadline starts in `Workflow::new` and never resets.
`cancellation_handle().cancel()` wakes the scheduler and permanently cancels unfinished steps.
Cancellation and timeout preserve completed results and partial subscription evidence.
They do not kill, detach, or remove existing sessions.

`WorkflowOutput.status` distinguishes success, failure, cancellation, and timeout.
Each step reports its status, elapsed active time, value, and optional diagnostic.
Diagnostics include stable codes and structured stale-revision, dependency, or journal-gap details.
Input results include admission receipts when the transport supports them.
Receipts do not prove child processing.

Runtime failures return `WorkflowPoll::Completed` with diagnostics.
Invalid construction and polling an already completed workflow return `WorkflowError`.
Request and result types support Serde and the `schema` feature.
