# Reproducible execution and offline replay

Enable `automation`, `recording`, and `pty` to use `automation::reproduction`.

`capture` executes one literal command through the existing automation executor. It does not insert a shell, retry, or execute a saved artifact.

```rust,no_run
use std::{collections::BTreeMap, time::Duration};
use terminal_engine::automation::reproduction::{self, Inputs, Options, OutputCapture, Value};

let mut options = Options::default();
options.timeout = Duration::from_secs(2);
options.output = OutputCapture::Retain { max_bytes: 16 * 1024 };
let captured = reproduction::capture(
    Inputs {
        program: "/usr/bin/printf".into(),
        arguments: vec![Value::Public("hello\n".into())],
        directory: "/tmp".into(),
        environment: BTreeMap::new(),
        artifacts: BTreeMap::from([("source_revision".into(), "reviewed-revision".into())]),
    },
    options,
)?;
assert!(captured.verify()?.is_empty());
let bytes = captured.to_json()?;
let restored = reproduction::Capture::from_json(&bytes, 4 * 1024 * 1024)?;
let mut replay = restored.into_playback()?;
replay.seek(replay.duration())?;
# Ok::<(), terminal_engine::Error>(())
```

## Inputs and provenance

Program and working directory paths must be absolute. Arguments remain literal. Use an explicit shell program only when shell behavior is required.

The child does not inherit the parent environment. An absent `LANG` becomes `C.UTF-8`.

The engine supplies `TERM`, `COLORTERM`, `TERM_PROGRAM`, and `TERM_PROGRAM_VERSION`. These effective values appear in provenance. Callers cannot override engine-owned variables or `OSC7577_TOKEN`.

Provenance includes the engine version, operating system, architecture, arguments, environment, geometry, working directory, and timeout. Use `artifacts` for reviewed source revisions, executable digests, and external input identifiers.

Artifact labels are caller assertions. The engine does not read, hash, archive, or restore executables, files, network resources, or dependencies automatically.

The command is not sandboxed. Filesystem state, system configuration, time, scheduling, and network services can change a new execution's result.

## Secrets and retention

Output retention is off by default. Select `OutputCapture::Retain` only after reviewing the command and its output risks.

Use `Value::Secret` for sensitive argument or environment values. Provenance preserves their positions or names, but omits their values.

Any secret input disables all output retention, even when the caller requests output. Derived terminal state then contains no child output.

Secret-bearing captures remain incomplete and cannot verify as complete executions. No heuristic redaction or secret detection runs.

Public values, paths, artifact labels, and explicitly retained output can contain secrets. Review these fields before capture or export.

The API does not persist files. Applications own storage permissions, encryption, access control, and deletion. Child commands can create their own files independently.

## Bounds and completion

`Options` bounds execution time, input bytes, input field counts, terminal cells, retained output bytes, recording events, and recording heap bytes.
Create `Options` with `Default`, then change its public fields.
Use `recording::RetentionLimits::new(max_events, max_heap_bytes)` when replacing recording limits; both bounds remain required.

The existing executor drains excess output without retaining it. Its deadline covers execution and output drain. Owned PTY cleanup can extend beyond the deadline.

Recording uses the existing bounded native recorder. It can stop before the retained output ends. The retained recording remains an inspectable prefix.

`incomplete` reports omitted output, secret inputs, output limits, recording limits, or interrupted execution. Incomplete capture never verifies as a complete execution.

A nonzero process exit remains a complete execution when output drained without limits. Completion preserves exit codes, signals, and wait failures separately.

`duration` measures execution and cleanup. Recording timestamps describe reconstruction after capture, not the original process timeline or output arrival times.

## Deterministic offline verification

`verify` restores the initial native checkpoint and applies every event without sleeps. It compares the resulting screen text with the captured final screen text.

`verify_against` compares two existing captures. It checks provenance, completion, and exact merged PTY output bytes, independent of output chunk boundaries and timing.

Output diagnostics identify the first differing byte offset and both lengths. Terminal diagnostics use UTF-8 byte offsets. Diagnostics do not include output excerpts.

Verification does not compare execution durations. It does not prove pixel, color, image, filesystem, or external-service equivalence.

`into_playback` moves the recording into existing process-free playback. It never opens a PTY or sends input. Execution completion remains separate artifact metadata.

The artifact format is versioned. `from_json` checks its serialized byte bound before decoding and validates native recording structure.

Load native artifacts only from trusted sources. Native snapshots follow the recording compatibility contract. This format provides neither signatures nor tamper-proof provenance.
