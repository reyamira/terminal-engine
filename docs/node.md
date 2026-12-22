# Node.js integration

Use `@terminal-engine/node` for local PTY sessions from Node.js applications.
The package includes CommonJS, ESM, and TypeScript entry points.
Native waits and shutdown joins run outside the JavaScript event loop.
Node.js 18 or later is required.
The addon uses Node-API 6, not a Node.js minor-version ABI.

## Build and install

Build the packages from the matching source checkout:

```sh
node crates/node/scripts/build.mjs
```

The script uses a locked release Cargo build.
It requires Rust, Zig, npm, and the engine's native build prerequisites.
It writes two tarballs under `crates/node/dist`: the JavaScript package and one platform-native package.
It does not publish either package.
`--reuse` uses an existing release artifact and checks its native version and features on the build host.
For cross-builds, use `--target RUST_TARGET` and verify installation on that target.

For Linux x86-64 with glibc, install both local tarballs into an independent application:

```sh
SDK="$PWD/crates/node/dist"
mkdir -p /tmp/terminal-engine-node-app
cd /tmp/terminal-engine-node-app
npm install --ignore-scripts --offline --omit=optional --no-audit --no-fund \
  "$SDK/terminal-engine-node-1.6.0-rc.1.tgz" \
  "$SDK/terminal-engine-node-linux-x64-gnu-1.6.0-rc.1.tgz"
./node_modules/.bin/terminal-engine-node local
./node_modules/.bin/terminal-engine-node run /usr/bin/printf 'hello\n'
```

Use the native tarball for the application host, not the build host.
Offline installation lists both packages explicitly because npm cannot download optional dependencies.
For a registry installation, keep optional dependencies enabled and pin the JavaScript package version.
These source-build commands do not require registry publication.

The packaged `local` example exchanges input with a real shell.
The `run` command executes a literal program with separate arguments.
It prints the final terminal screen and returns the child's exit code.
It has a 30-second deadline and always shuts down the terminal.
It does not forward host keyboard input or provide a graphical terminal.

## Embed a real application

Save this as `vim.cjs` in the installed application directory:

```javascript
const { Session } = require('@terminal-engine/node');

async function main() {
  const session = await Session.spawn({
    program: 'vim',
    arguments: ['-Nu', 'NONE', '-n', '-i', 'NONE', '-c', "echo 'vim-ready'"],
  });
  try {
    await session.waitText('vim-ready', 3000);
    await session.resize(100, 30);
    await session.send(Buffer.from(':q!\r'));
    const final = await session.waitExit(3000);
    if (final.exitCode !== 0 || !final.outputDrained) throw new Error('Vim failed');
    console.log('Vim exited with drained output');
  } finally {
    await session.shutdown();
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
```

Run it with `node vim.cjs` after installing Vim.
For ESM, use `import { Session } from '@terminal-engine/node'`.
TypeScript uses the included declarations without a separate types package.

## Session contracts

`Session.spawn` starts a real PTY and one native session owner.
Always await `shutdown()` in `finally`.
Do not depend on garbage collection for child cleanup.
Await dependent calls; concurrent calls can finish in another order.
The default permits one pending wait per session.
Use `pendingOperationLimit` to set a larger finite capacity.
An `AbortSignal` cancels a wait without closing the session.
`waitExit` includes final output ingestion and PTY EOF.
`waitText` alone does not prove process exit or final output drainage.

`send` returns admission evidence, not proof that the child processed input.
Use `inputDelivery` to inspect operating-system delivery.
Do not resend admitted bytes because a later wait timed out.
Revision values are `bigint`; do not convert them to JavaScript `number`.
Match `EngineError.code`, not its diagnostic message.

Raw output retention is opt-in through `outputLimit`.
`takeEvents()` can return sensitive output and echoed input.
An overflow raises `OUTPUT_OVERFLOW`; snapshots remain available.
The default disables raw output retention.

## Launch policies

Optional policy groups preserve native defaults for omitted fields:

```javascript
const session = await Session.spawn({
  program: '/bin/sh',
  terminal: {
    semanticCapture: 'metadata',
    replyPolicy: 'host_managed',
    titleReportEnabled: false,
  },
  retention: { commandCapacity: 512n, timelineCapacity: 8192n },
  owner: { mailboxCapacity: 512n, requestsPerTurn: 128n, requestTimeBudgetMs: 2n },
  pendingOperationLimit: 4n,
});
try {
  const configuration = await session.effectiveConfiguration();
  console.log(configuration);
  // After validating a child request, submit the host's terminal reply:
  await session.submitHostReply(Buffer.from('\x1b[0n'));
} finally {
  await session.shutdown();
}
```

Policy counters use unsigned 64-bit `bigint` values.
Platform address limits still apply to capacities.
Mailbox capacity, requests per turn, and pending operation capacity must be positive.
The owner checks its time budget between requests.
An active request is indivisible.

`effectiveConfiguration()` reports terminal, retention, owner, and pending operation settings.
It includes effective values for omitted fields.
Owner defaults are 256 queued requests, 64 requests per turn, and a 2-millisecond time budget.
The default pending operation capacity is one.
Increasing these limits does not grant access or enable capture.

`terminal.semanticCapture` accepts `disabled`, `metadata`, or `full`.
The default is `metadata`.
Full capture also requires `terminal.fullCaptureConsent: true`.
Full capture can retain sensitive terminal content.

`terminal.replyPolicy` accepts `native`, `host_managed`, or `disabled`.
The default is `native`.
Only `host_managed` permits `submitHostReply()`.
Host replies do not provide input receipts or prove child processing.
Validate child requests before you submit a reply.

`terminal.titleReportEnabled` controls title reports and defaults to `true`.
`terminal.clipboardRead` and `terminal.clipboardWrite` default to `false`.
`terminal.clipboardWriteMaxBytes` defaults to 64 MiB.
The byte limit does not grant clipboard access.

`terminal.imageStorageLimit` sets the decoded image byte budget per screen.
Omit it to keep the native default.
Set it to `0n` to disable image commands.
`effectiveConfiguration()` reports the budget as `bigint`, or `null` when no limit is reported.

`terminal.imageFileAccess`, `terminal.imageTempFileAccess`, and `terminal.imageSharedMemoryAccess` each default to `false`.
These settings grant host resource access for image commands.
Temporary-file access permits reads and deletion of validated temporary image files.
Shared-memory access permits reads and unlinking of named shared-memory objects.
An image budget does not enable these grants.

`retention` controls `commandCapacity`, `promptCapacity`, `signalCapacity`, and `timelineCapacity`.
Commands, prompts, and signals each default to 256 entries.
Timeline retention defaults to zero.
Zero disables retained entries, not live evidence.
These settings do not change raw output retention through `outputLimit`.

## Versions and upgrades

Install the JavaScript package and native package from the same release.
To upgrade an offline application, repeat installation with both new tarballs.
Restart Node.js processes after replacement.
Do not copy only a `.node` file into an older installation.

The loader rejects native libraries with another compiled engine version or feature set.
The package builder checks host-loadable artifacts before packing them.
A missing optional dependency produces an installation error with the selected platform name.
These checks detect accidental mismatches; they do not authenticate an untrusted package.

A checkout-local `terminal-engine.PLATFORM.node` takes priority over optional packages.
This supports source development; the JavaScript tarball excludes these local artifacts.
Rebuild the checkout addon after changing native code.

## Platform and API boundaries

The package targets Linux x86-64 and ARM64 with glibc or musl, plus macOS x86-64 and ARM64.
Each native tarball contains one target, linked dependencies, and `PLATFORM.json` build metadata.
Linux packages record their required glibc symbol version where applicable.
A normal host build does not promise compatibility with older distributions.
Use `TERMINAL_ENGINE_GLIBC=2.MINOR` with cargo-zigbuild for an explicit GNU Linux baseline.
The builder rejects an artifact that exceeds that baseline.
macOS builds record load commands; they do not certify an older deployment target.
Review linked libraries and redistribution notices before distribution.

Linux verification does not prove ARM64, musl, or macOS execution.
Windows, browsers, Electron-specific packaging, GPU rendering, remote clients, and document APIs are outside this Node package's supported surface.
The Python package offers additional generated client APIs.
The N-API addon uses Rust session owners directly. It does not use the [C ABI](client-interfaces.md#native-c-sdk) shared by Python, Swift and Kotlin.

## Verify packaged consumers

From the source checkout, run:

```sh
node crates/node/scripts/check-package.mjs
```

This installs both host tarballs offline into a temporary directory outside the checkout.
It runs the packaged CLI, CommonJS and ESM imports, TypeScript checking, local PTY contracts, and shared conformance cases.
If Vim is installed, it also starts Vim, resizes its terminal, sends its quit command, and verifies drained exit.
The TypeScript check requires `tsc` on `PATH`.
No display server or GPU is required.
