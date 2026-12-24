# Source distribution and registry releases

Use this guide for source bundles, Python wheels, registry archives, and release preparation.
For application setup, return to the [capability index](../README.md).
Read the [compatibility policy](compatibility.md) before upgrading.
Maintainers: start with [Ship and resume](#ship-and-resume).
The lower-level release commands are diagnostics, not a second release procedure.

## Browser SDK and standalone host

For an [embedded terminal](client-interfaces.md#embed-the-browser-client), use the npm tarball.
For a standalone session on GNU/Linux, extract the host archive and run the binaries under `bin/`.
Check `PLATFORM.txt` for the target architecture, required shared libraries and glibc version.
The archive includes the browser assets inside the host. The Iroh companion is optional.

Browser artifact packaging, `npm run build` and `npm pack` use the repository's shared Gihon plan.
The hosted browser workflow uses the same products and returns pinned completion receipts to the CI evidence job.
Prepare the CLI as described under [local release setup](#local-first-build-and-resume).
From a GNU/Linux checkout with native and WASM build tools, create preview artifacts:

```sh
python3 scripts/package-browser.py artifacts --output target/browser
cd target/browser
sha256sum -c terminal-engine-browser-host-*-SHA256SUMS
```

Use a fresh output directory for each build. Verify the checksums before installing or extracting either package.
Use `TERMINAL_ENGINE_GLIBC=2.28` with `cargo-zigbuild` to target that baseline instead of the build machine.
The packaging command checks the binaries' glibc requirements and collects license notices.

For a release, prepare the workspace version first. Add `--release-version VERSION` to the artifact command.
This checks the browser package versions before building. Packaging does not publish to npm or GitHub Releases.
For the later npm publication, see [Publish the browser package to npm](#publish-the-browser-package-to-npm).

### Reuse browser packages with Gihon

Normal builds reuse matching products from this machine's recorded builds and checkpoints.
After a failure or interruption, repeat the command with a fresh output directory.
Gihon decides which products still match and builds the others.

The default store is `target/gihon-ci/store`.
Its pin history is `target/gihon-ci/store-history.json`, outside the store.
With `--gihon-store DIR`, the history file is the store's sibling, named `DIR-history.json`.
These pins identify build results. They do not record release approval.

The command uses the centrally prepared CLI unless you select another trusted program.
Set `TE_GIHON` and `TE_GIHON_SHA256`, or pass both options:

```sh
python3 scripts/package-browser.py artifacts --output target/browser-1 \
  --gihon "$gihon" --gihon-sha256 "$gihon_sha256"
```

Use the SHA-256 from your independent trust record, not from an untrusted program.
The build prints a JSON report with a `manifest` pin.
Keep important pins outside the store, separately from release approval.
To select a trusted build explicitly:

```sh
python3 scripts/package-browser.py artifacts --output target/browser-2 --gihon-base "$pin"
```

The browser build declares these outputs. Gihon repeats an output only when its own inputs change:

| Output | Contents | Uses |
|---|---|---|
| `browser_metadata` | Validated package metadata | SDK and release versions |
| `browser_wasm_base` | Default WASM module | Metadata, sources and `crates/wasm/Cargo.lock` |
| `browser_wasm_webgpu` | WebGPU WASM module | Metadata, sources and `crates/wasm/Cargo.lock` |
| `browser_sdk` | Verified npm package | Both modules, JavaScript files, notices |
| `browser_host_binaries` | Host and Iroh programs | Default module, page files, sources and host lockfile |
| `browser_host` | Host archive | Host binaries, notices, source commit |
| `browser_archives` | Verified archives and checksums | npm package, host archive, source and platform records |

Only the host archive and final archive set record the source commit.
A commit without other changes repeats packaging, but compiles nothing.
The key of each output also includes its tools, the glibc baseline, Cargo configuration, and native dependency files.
The npm package and host archive also include the license files that they copy from the Cargo registry.
Compiled registry sources have the same trust as in a normal Cargo build. If you do not trust the Cargo cache, do not reuse a pin.
Cargo configuration that replaces sources with local files, such as `paths` or a path patch, stops the command.

The output directory must be new or empty. All files appear there in one step.
Relative paths in environment variables, such as `CARGO_HOME`, start at the repository root.

Gihon runs each producer in a private copy that contains only the declared files of its output.
These copies stay in the store, below `trees`. Do not put your own files there. Store cleanup does not remove the copies.
The copies limit the inputs, but they are not a sandbox. Run only producers that you trust.
If a producer needs a new file, declare its input area in `scripts/browser_inputs.py`.
Local builds include new, non-ignored source files in those areas. Hosted builds use the committed source.
Each compiled output has its own Cargo cache below `target/gihon-ci/browser-build`.
Another store or checkout directory changes the compiler paths, so the first build there also compiles everything.
Producers do not receive your other environment settings, such as `RUSTFLAGS` or `CARGO_PROFILE_*`.
Only one build runs at a time. After a killed command, the next build waits until the old producers stop.
Do not edit declared files during a build. The build stops if its inputs change.
When no build runs, you can delete `target/gihon-ci/browser-build` to save space.

Every artifact export runs the normal archive, privacy and checksum steps, even when Gihon reuses all products.

| Option | Use |
|---|---|
| `--gihon-base PIN` | Reuse matching products from a trusted manifest or checkpoint; rebuild changed products. |
| `--gihon-plan` | Explain which outputs would be built and why. Combine it with `--gihon-base`. |
| `--gihon-inventory FILE` | Save the input records of a build. Later, `--gihon-prior-inventory FILE` names the changed files in a plan. |
| `--gihon-checkpoint-log FILE` | Write a pin to a new file after each output. |
| `--gihon-resume CHECKPOINT` | Continue your own stopped build from the last pin in that log. Changed inputs stop it. |
| `--gihon-recover PIN` | Extract the archives of a trusted build without building. If one archive is missing or damaged, you get neither. |
| `--gihon-store DIR` | Select another store. The default is `target/gihon-ci/store`. |

If a version manager selects Node or Python by directory, use the default store. Then the checks and the producers use the same program.

Recovery accepts only a host archive that records the current commit, version, target and glibc baseline.
With `--release-version`, the archive must also record a clean source, and the checkout must be clean.
Recovery does not compare tools or files outside Git. To compare them, use `--gihon-base` instead.

Explicit `--gihon-base`, `--gihon-resume` or `--gihon-checkpoint-log` options do not read or update the automatic pin history.

To extract a trusted build without running producers:

```sh
python3 scripts/package-browser.py artifacts --output target/browser-recovered --gihon-recover "$pin"
```

`npm run build --prefix crates/wasm` builds and installs the two generated WASM modules.
`npm pack --prefix crates/wasm` first recovers a verified SDK payload, including notices and checksums.
The SDK producer uses `npm pack --ignore-scripts`, so packaging cannot call its own prepack hook.
The npm commands do not build the GNU/Linux host.
`crates/wasm/build.sh` remains a low-level producer for direct development work.

The [local release build](#local-first-build-and-resume) runs the same graph through `scripts/local-browser.sh`, with the default store and pin history.
The script accepts no pin or recovery option, because the release graph decides when this build runs.
To select another trusted program for the whole release, set `TE_GIHON` and `TE_GIHON_SHA256`.
The script requires a clean checkout and a fresh browser output. It retains the pinned toolchain, glibc 2.28 and archive checks.

A pin identifies exact bytes. It does not approve a release.

## Local CI checks

Documentation-only changes need only Python 3.11 or newer.
If changes select validation, prepare Gihon and install the selected tools.
Workflow/policy changes also need `actionlint` and `PyYAML==6.0.3`.

```sh
python3 -B scripts/gihon.py --prepare-crate
python3 -B scripts/ci-local.py
python3 -B scripts/ci-local.py --base main --browser
```

The local command uses the same preflight declarations as hosted CI.
These include planning, release tooling, artifact privacy, C ABI declarations, browser metadata and source inventory checks.
Only selected checks run. Workflow/policy changes add workflow lint and repository-policy verification.
With `--browser`, Gihon also runs the selected WASM and browser host products.
The command prints the resulting manifest pin.
The shared graph store keeps matching results and completed work after a failed run.
A result is reused only while its files, build settings, external Cargo configuration and actual programs are unchanged.
This includes a compiler that `CC`, `RUSTC` or a wrapper selects. The seven-SDK gate always starts and then reuses its own products.
Some settings can use files that this identity does not cover, for example a library in `RUSTFLAGS` or `LIBRARY_PATH`.
Builds with such settings work, but a later command does not reuse their results. `release.py local` and `release.py publish` refuse such settings.
If a tool probe fails, run `python3 scripts/build_identity.py settings cargo rust cc ld` to see the reason.

Explicit paths preview routing only. They do not prepare tools, write graph state or run checks:

```sh
python3 -B scripts/ci-local.py src/lib.rs crates/wasm/example/client.js
```

Use `--act-plan` only for an isolated diagnostic of the PR plan job.
It copies tracked worktree files into a temporary checkout and does not change the source index.
It excludes host credentials, local Git settings, dotenv files and untracked files.
It requires a local Unix Docker socket and does not allow a host runner.
Cached actions and the selected container image must already be available.
This diagnostic does not replace the shared graph's checks or approve a release.

## Source bundles and offline consumers

Run these commands from the repository root. Source packaging requires Cargo, Git, Bash, Python 3.11+, GNU tar and gzip.

Create a complete source workspace with `bash scripts/package-source.sh`.
The archive includes all local dependencies, licenses and the Cargo lockfile.
It contains only files that Git tracks. Packaging names untracked files in a warning and leaves them out.
Use `git add` for new source files before you package them. Packaging stops if a tracked source file is missing.
`SOURCE-FILES` lists the contents. When you package an extracted archive again, only the listed files are included.
Add a new file to that list to include it. Files in `native-inputs` need `--native-inputs` again.
To include native source inputs, set `GHOSTTY_SOURCE_ARCHIVE` and
`GHOSTTY_ZIG_SYSTEM_DIR`, then add `--native-inputs`.
The archive preserves the Zig package sources and their license notices.
It does not include Rust dependency sources, Zig, system libraries or fonts.
Use `cargo vendor --locked` separately when Rust dependencies must be offline.

After extraction, use the included native inputs with:

```sh
export GHOSTTY_SOURCE_ARCHIVE="$PWD/native-inputs/ghostty.tar.gz"
export GHOSTTY_ZIG_SYSTEM_DIR="$PWD/native-inputs/deps"
bash scripts/check-external-consumer.sh --source "$PWD"
```

This command uses the shared Gihon graph to build a separate locked consumer.
It checks CPU, GPU, automation and Linux interop support without root patches or GPU hardware execution.
Prepare the trusted Gihon CLI first, as described in [local CI checks](#local-ci-checks).
In an extracted workspace, prepare it there or supply `--gihon PATH --gihon-sha256 SHA256`.
Use `--features ""` for pure Rust or `--features pty` for dedicated PTYs.
Use `--features shared-io` to check shared PTY transport.
Cargo must already have the required Rust dependencies.
Gihon identifies the selected source, compilers, native inputs, features and acceptance modes before reuse.
Use `--gihon-plan` to inspect the selected product without running its checks.

Run `bash scripts/check-external-consumer.sh --source "$PWD" --acceptance all`
from the extracted workspace for independent Gizmo-style, Terma-style and
remote client checks. Use `--acceptance remote` for only the direct QUIC and
PTY exercise. They test engine contracts, not the applications themselves.
The checks require `/bin/sh` and `stty`. By default they need no display.
Use `--acceptance gizmo --gpu required` to require hardware GPU coverage.
GPU modes `auto` and `required` always run fresh for Gizmo acceptance, including `--acceptance all`.
They cannot reuse a base, resume pin or checkpoint.
The source archive check calls the consumer producer directly inside its existing Gihon product, without another scheduler.

All eight workspace packages target `2.0.1`, with exact local dependency versions.
Seven packages support registry publication. `terminal-engine-bindings` is not a registry crate.
See the [native SDK guide](client-interfaces.md#native-c-sdk) for all seven language clients.

## Linux binary baseline

For GNU/Linux tool and Node package builds, target glibc 2.28 instead of the build host's libc.
Install `cargo-zigbuild` 0.25.0 alongside the pinned Zig toolchain.
With native inputs configured, run:

```sh
export TERMINAL_ENGINE_GLIBC=2.28
bash scripts/package-tools.sh
node_sdk=$(mktemp -d)
bash crates/c/build-target.sh x86_64-unknown-linux-gnu "$node_sdk"
node_out=$(mktemp -d)
bash crates/bindings/typescript/package.sh "$node_sdk" "$node_out"
node crates/bindings/typescript/check-package.mjs "$node_out"
```

Both packagers inspect the linked ELF symbol versions before archiving.
The Node package checks both the bridge and C library.
The version limit does not certify the host kernel, Node runtime or other shared libraries.
Host builds without this variable use host requirements.
The seven-SDK release archive retains its separate Linux x86-64 glibc contract and recorded build requirements.

## Prebuilt host tools

Run `bash scripts/package-tools.sh` on the intended Linux build host with the native inputs above.
The shared Gihon graph builds the archive and recovers its exact stored bytes into `target/packages/`.
An unchanged product reuses its checked inputs and tools.
The archive contains the operations, remote, device and supervisor binaries.
It includes TypeScript clients and manifests generated by that operations binary.
The command prints its Gihon pin, archive path and SHA-256.
The graph separates `tools_binaries_linux_x64` from `tools_archive_linux_x64`.
Linux ARM64 uses the corresponding `linux_arm64` products.
Binary products compile the four programs and record their platform requirements.
Archive products reuse those binaries and add clients, notices, checksums and distribution files.
Packaging-only changes do not compile unchanged binaries again.
Use `--gihon-plan` to inspect reuse without building.
To recover an earlier archive without recompiling or repackaging, use:

```sh
bash scripts/package-tools.sh --gihon-recover TRUSTED_PIN --output target/recovered-tools
```

Recovery checks the stored product against the pin and preserves the archive name and bytes.
On a different host, add `--target x86_64-unknown-linux-gnu` or `--target aarch64-unknown-linux-gnu` for the stored archive.
The device binary includes private relay management. See [relay operations](relay.md) for the bundled systemd template and ACME commands.
Use the matching client for CLI, socket, MCP or remote CLI requests.

Check the printed archive digest against a trusted copy before extraction.
Inside the extracted directory, run `sha256sum -c SHA256SUMS`.
Inspect `bin/terminal-engine-operations manifest --surface cli` without starting a terminal.
To exercise the bundled operations host, run these commands in the extracted tools directory with Python 3.11 or newer:

```sh
python3 clients/integration.py --binary ./bin/terminal-engine-operations --surface cli
python3 clients/integration.py --binary ./bin/terminal-engine-operations --surface mcp
```

These examples start local PTYs under your account. See the [permissions and protocol examples](operations.md).

The archive targets the build host, not every system with the same processor.
Read `PLATFORM.txt` for each executable's architecture, required shared libraries and highest referenced glibc version.
The packager uses GNU `readelf` and rejects embedded runtime search paths.
Set `SOURCE_DATE_EPOCH` to fix archive timestamps (default `0`).
Identical archives require identical build inputs, linked binaries and generated files.
Review dynamic library requirements, licenses and corresponding source obligations before redistribution.
This command does not upload artifacts or install a service.

## Use a signed Linux prebuild

For Rust projects, start from the matching Terminal Engine source checkout on Ubuntu 24.04 x86-64.
Install ORAS 1.5, GitHub CLI, `jq` and Python 3.11 or newer.
Use an authenticated GitHub CLI session to verify GitHub attestations.

```sh
bash scripts/install-vt.sh
```

Copy the three printed exports into the shell that runs Cargo.
Keep the manifest digest with the installation. Do not derive a replacement digest from an existing installation.
This selects the static VT library with `kitty-graphics` and `osc-context`. It does not include the offscreen renderer.
If the package is unavailable, omit the exports to build from pinned sources with Zig.
Do not bypass a failed signature or integrity check.

## Seven native SDK packages

The native release export contains the exact tested C archive, Python wheel, Swift tarball,
Kotlin JAR, Node.js/TypeScript npm tarball, Go module tarball and C# NuGet package.
It also includes their checksum sidecars, `runtime.json`, `release-manifest.json` and the attestation bundle.
These packages target Linux x86_64 with glibc only. They do not establish support for other targets.
Consult the signed `runtime.json` and each package's build record for host requirements.
The glibc symbol floor does not certify every newer Linux system.

Set `version` to the release version and `commit` to the full source commit from a trusted release record.
Do not obtain that commit from the downloaded files. Download the release bundle and metadata:

```sh
mkdir native-downloads
gh release download "v$version" --repo reyamira/terminal-engine --dir native-downloads \
  --pattern 'attestation.jsonl' --pattern 'runtime.json' --pattern 'release-manifest.json'
```

Download the packages you need from the same release, including their `.sha256` sidecars.
### Release origin and verification

A release has one of two origins:

| Origin | Releases | Signing workflow | What the signature shows |
|---|---|---|---|
| Hosted | `1.7.0` | `ci.yml` | GitHub built, tested and signed the native packages. Browser archives have no signature. |
| Local | `2.0.0` | `sign-local.yml` | The maintainer built and checked the packages. GitHub checked them statically and signed them. |

For another version, take the origin from its release notes or another trusted release record.
Do not change the origin because verification fails.

A local-origin signature does not prove that the packages were built from the source commit.
You must trust the build host and the approving maintainer.
The Linux x86_64 check results are claims of the maintainer.
GitHub tested the other platforms from the same commit, not these package bytes.
Use a local-origin release only if you accept this trust.

For a hosted release, set these verification options in Bash:

```sh
trust=(--signer-workflow reyamira/terminal-engine/.github/workflows/ci.yml)
```

For a local-origin release, set these options instead:

```sh
trust=(--signer-workflow reyamira/terminal-engine/.github/workflows/sign-local.yml
  --signer-digest "$commit"
  --predicate-type https://terminal-engine.dev/attestations/local-release/v1)
```

Before using any package, verify its GitHub attestation against that commit and the selected workflow:

```sh
gh attestation verify "$artifact" --bundle native-downloads/attestation.jsonl \
  --repo reyamira/terminal-engine --source-digest "$commit" --source-ref refs/heads/main \
  "${trust[@]}" --deny-self-hosted-runners
```

Set `artifact` to each downloaded package in turn. Verify `runtime.json` and `release-manifest.json` the same way.
From `native-downloads`, run `sha256sum -c "$name.sha256"` for each downloaded package name.
A checksum alone does not authenticate a package.
Do not install or extract a package if verification fails.
The [client guide](client-interfaces.md#native-c-sdk) describes the language interfaces.
These native packages are distributed as release files, not published to language registries.

### Swift

Download `terminal-engine-swift-VERSION-x86_64-unknown-linux-gnu.tar.gz` and verify it before extraction.
Local validation retains the same versioned archive name used for release exports.
Set `archive` to the downloaded tarball and `destination` to the directory for the extracted package.
Extract it into a directory that your Swift package can reference:

```sh
mkdir -p "$destination"
tar -xzf "$archive" -C "$destination"
```

In the consumer's `Package.swift`, add `.package(path: "<destination>/swift-package")` to the dependencies.
Add `.product(name: "TerminalEngine", package: "swift-package")` to the target dependencies.
Replace `<destination>` with the actual path. Build and stage the native library beside the executable:

```sh
swift build --configuration release
bin=$(swift build --configuration release --show-bin-path)
cp "$destination/swift-package/lib/libterminal_engine_interop.so.1" "$bin/"
"$bin/<executable>"
```

SwiftPM links the Swift adapter into your executable. The native engine remains a replaceable shared library.
Replace `<executable>` with your executable name. The host must provide the matching Swift runtime.
For deployment, copy the executable and native library together, or put the library in `../lib` relative to the executable.

### Kotlin/JVM

Download `terminal-engine-kotlin-VERSION-x86_64-unknown-linux-gnu.jar` and verify it.
The local producer writes the same bytes as `terminal-engine.jar` and under the versioned release name.
Set `TE_JAR` to its absolute path and `JNA_JAR` to the absolute path of JNA 5.18.1.
For an application in `app.kt`, compile and run:

```sh
kotlinc -jvm-target 1.8 -classpath "$TE_JAR:$JNA_JAR" -include-runtime app.kt -d app.jar
java -cp "app.jar:$TE_JAR:$JNA_JAR" AppKt
```

Import `uniffi.terminal_engine_bindings.*`. The JAR embeds the native library.
JNA and the Kotlin standard library are separate requirements; `-include-runtime` supplies the latter here.

### JavaScript and TypeScript

Version `2.0.0` produces one C-backed `@terminal-engine/node` package for JavaScript and TypeScript.
For its seven-SDK export, verify `terminal-engine-node-VERSION-x86_64-unknown-linux-gnu.tgz`.
Set `archive` to its absolute path.
From the application directory, install the self-contained package without network access or install scripts:

```sh
npm install --offline --ignore-scripts --omit=optional "$archive"
```

Import `@terminal-engine/node`. Node.js 18 or newer is required.
The package embeds its bridge and C library; it needs no runtime SDK path override or consumer build tools.
Self-contained packaging does not include every system library.
Host-compiler Linux builds need system `libstdc++.so.6` at the minimum recorded in `PLATFORM.json` field `bridge.minimumGlibcxx`.
The producer caps that requirement at `GLIBCXX_3.4.32`; inspect the package's actual minimum before deployment.
Zig-built packages, including `TERMINAL_ENGINE_GLIBC` builds, include their C++ runtime.
CommonJS and ESM use the same runtime and included TypeScript declarations.
The separate npm-layout delivery uses that runtime with one of six exact-version optional native packages.
Keep optional dependencies enabled for registry installation.
See the [Node guide](node.md) for source builds, offline npm-pair installation, ownership and migration.

The native SDK CI job selects Node.js 22.
Use `check-package.mjs --node /absolute/path/to/node` locally to check an installed package on Node 18.
A Node 22 CI result does not establish Node 18 execution.
Local Linux x86-64 glibc checks passed on Node 18.0.0, 18.20.8 and 26.15.1.
They covered bundled and npm-pair installation, native lifecycle, remote and device APIs, and unchanged-client library replacement.
Linux x86-64 glibc checks do not establish ARM64, musl or macOS execution.
The six package target names do not widen the stable C ABI target contract.

The historical signed 1.7.0 export remains `terminal-engine-native-1.7.0.tgz`, with import name `@terminal-engine/native`.
That archive requires Node.js 20 or newer and the system C++ runtime.
Use its matching release documentation and preserve its original manifest, attestations and client baseline.
Do not rename or rebuild that historical payload to apply the `2.0.0` migration.

### Go

Download and verify `terminal-engine-go-VERSION-x86_64-unknown-linux-gnu.tar.gz`.
From an independent consumer directory, set `archive` to its absolute path:

```sh
mkdir -p sdk
tar -xzf "$archive" -C sdk
go mod init example.com/consumer
go mod edit -require=github.com/reyamira/terminal-engine/sdk/go@v0.0.0
go mod edit -replace=github.com/reyamira/terminal-engine/sdk/go="$PWD/sdk/terminal-engine-go"
CGO_ENABLED=1 go build -o app .
LD_LIBRARY_PATH="$PWD/sdk/terminal-engine-go/lib" ./app
```

Use an existing module instead of `go mod init` if the application already has one.
Import `github.com/reyamira/terminal-engine/sdk/go`. Go 1.23 or newer and a C compiler are required.

### C# on .NET 10

Download and verify `TerminalEngine.VERSION.nupkg`. Put it in an absolute local feed directory.
Set `PACKAGES_DIR` to that directory and `SDK_VERSION` to the package version:

```sh
dotnet new console --framework net10.0 --output consumer
dotnet add consumer/consumer.csproj package TerminalEngine --version "$SDK_VERSION" --source "$PACKAGES_DIR"
dotnet run --project consumer/consumer.csproj --no-restore
```

The package includes its native library. It does not need a separate C SDK or native search-path setting.

### Build and reuse SDK packages with Gihon

The seven packages, their installed-client checks and the release baseline come from one Gihon graph.
The [seven-SDK check](client-interfaces.md#check-all-seven-sdks), CI and the local release run this graph.
It covers the C archive, Python wheel, Swift, Kotlin, Node.js, Go and C# packages for Linux x86_64 glibc.

This repository pins the public [Gihon 0.1.2 crate](https://crates.io/crates/gihon/0.1.2) and its registry checksum in `scripts/gihon.py`.
The public source repository is [gihon-rs](https://github.com/reyamira/gihon-rs).
Preparation checks the source archive before extraction and builds it with the pinned Rust compiler and locked dependencies.
It records the executable's SHA-256 separately from the source archive checksum.
Prepare it once:

```sh
python3 scripts/gihon.py --prepare-crate
```

Preparation reuses a verified recorded executable before using source or build tools.
If needed, it checks the saved source archive and Cargo's registry cache before downloading.
The official source download permits one transient retry within one 20-second deadline. A failed download does not start compilation.
It saves verified source before installing the compiler or building, so a later failure keeps that source.
Missing compiler installation has a 60-second deadline. Cargo dependency downloads use a 20-second timeout and at most one retry.
Offline compilation also needs the pinned Rust compiler and its locked dependencies.
Preparation selects the native Linux, macOS or Windows target for x86_64 or ARM64.
Each target has a separate program, build directory and trust record under `target/tools/gihon/`.
The path also includes the crate version, source checksum and Rust version.
Linux programs use a static C runtime, including the program mounted into the local release container.
macOS programs use the system C runtime.
Windows preparation builds a native MSVC executable. Windows producers run without filesystem isolation.
The DX12 job disables Git line-ending conversion before checkout and uses Git Bash with the MSVC developer environment.
An isolated Linux producer also requires kernel support for `openat2`.

Hosted jobs prepare and verify their own native program, including when they receive a plan from another host.
The request pins the same public source and compiler across hosts; it does not select a foreign executable.
Artifacts carry the plan and product bundles. Gihon checks them against the independent pins from job outputs.
Preparation does not change runner, release, attestation or approval policy.
Gihon's normal run checks the assigned graph, declared tools, capabilities and transferred evidence before starting producers.
The adapter does not run a second plan or preflight that would repeat tool probes.
Gihon also prepares all assigned isolated input trees before starting any producer, including products without tool probes.

To use another trusted program, set `TE_GIHON` to its path and `TE_GIHON_SHA256` to your recorded digest.
You can also use `--gihon` and `--gihon-sha256`. Build commands check those exact bytes and never download a program.
An executable pin selects exact bytes. It does not approve a release or establish support for another host.
Selecting another executable does not change the seven-package graph's Linux x86_64 glibc target.

Build from a Git checkout with the [offline native inputs](#source-bundles-and-offline-consumers).
Programs come from your `PATH`. The engine needs Rust, Zig, a C compiler, GNU binutils, tar and `tic`. All packages need Bash and Python 3.11+.
Each package also needs its own tools:

| Package | Tools |
|---|---|
| `c` | C compiler, GNU binutils, tar, gzip |
| `csharp` | .NET 10 SDK |
| `go` | `gofmt` |
| `kotlin` | JDK, `kotlinc`, and `JNA_JAR` set to the path of JNA 5.18.1 |
| `python` | `python3` with `build`, `setuptools`, `wheel` and `packaging` |
| `swift` | Swift, `readelf` |
| `typescript` | Node.js with its development headers, npm, C++ compiler, GNU binutils |

The first Node.js build needs network access or an npm cache for its pinned compiler. The graph then keeps these npm archives.

```sh
python3 scripts/gihon_packages.py build --output target/packages-1
```

This command compiles the engine if necessary and makes all seven packages. It does not run the client checks.
Its packages are not approved for a release.
The complete `check --full --output DIR` gate saves the private baseline that release export requires.
Use `--product NAME` to select one package, and repeat the option for more. The names are the ones in the table.
A selected package needs only its own tools and those of the engine and the C package.

The graph separates the checked content from provenance:

- `compiled` contains the canonical library, schema and build record. Compatibility libraries and test fixtures are separate products.
- `payload_c`, `payload_go` and the other payloads are complete packages. Their build record names no commit.
- The clients and all behavior, compatibility and replay checks use the payloads.
- `c`, `go` and the other release packages are copies of the payloads with the exact commit and the state of the checkout.
- `verify_c`, `verify_go` and the others compare each release package with its payload, install it and use it.

Package production starts after the canonical library finishes.
It does not wait for compatibility libraries, remote/device fixtures or decoder test compilation.
Installed-client, replacement and decoder checks still require their own complete dependencies.

The comparison covers the complete archive content, byte for byte: all files, metadata, links, their order and unused space.
Only the build record and the checksum file that covers it, `SHA256SUMS` or the wheel's `RECORD`, can differ.
In the record, only the commit fields can differ, and they must name the commit of this build.
Each check then installs the exact release package and runs the client that was compiled with the payload.
This is the same code and library, so the client is not compiled again. The C# check restores the package with NuGet.
The saved Kotlin and Node.js clients contain the release package, not the payload.

Thus, a new commit without source changes repeats only the release packages, their comparison, the upgrade record and the saved baseline.
It does not repeat a compilation, a client or a behavior check.
Payloads are private build products. Never distribute them, because they do not name their source.
A checkout with uncommitted changes can build packages. Their record contains `"dirty": true`, and the release checks refuse them.

Gihon runs a product again when its sources, command, tools, settings or dependencies change.
It identifies each tool by its program bytes and by the output of its version command. It checks the tools again after each producer.
Tools that a declared program starts, and shared libraries, are not checked separately.
Each producer runs in a private tree with only the inputs that `scripts/gihon_native_inputs.py` declares.
If a producer needs a new file, tool or setting, declare it there. An undeclared file is missing in the private tree, but an undeclared tool is not detected.
The private tree is not a sandbox. Declared source files must be regular files, not symbolic links.
Producers receive only the settings that `scripts/gihon_packages.py` names. Other compiler flags, such as `RUSTFLAGS`, do not reach them.
In one checkout, only one of these commands runs at a time. Another command waits.

Use `plan` without `--output` to see which products would be built and why. It does not run a producer.
For `plan`, `--product` accepts every product of the graph, for example `check_go`. Use `baseline` for the complete check.
To also name the changed files, save the input records of a build with `--inventory FILE`. Then compare them:

```sh
python3 scripts/gihon_packages.py plan --base "$pin" --prior-inventory "$inventory"
```

A build prints its `manifest` pin and `diagnostics`: the action and reasons for each product, and the elapsed time of its producer in nanoseconds.
`producer_ns` is `null` for a reused product. Producers can run at the same time, so do not add their times.

The store is `target/gihon-native/store`. Use `--store` or `TE_SDK_GIHON_STORE` to select another directory.
The file `pins.json` beside the store contains the pins of this store's own builds. Later commands reuse their matching products.
Add `--base PIN` to also reuse another trusted manifest or checkpoint in the store.
Nothing removes old products automatically. When no build runs, you can delete the directory `target/gihon-native`. The next build then compiles everything.

#### Continue a stopped build

If a producer or check fails, the others continue when they do not depend on it. The command then reports the failure.
Correct the problem and run the same command again. It reuses all finished products that still match, also after an interruption.
A finished check counts only for the exact packages, tools and inputs that it used.
A failed or interrupted check never counts as finished.

#### Recover or move packages

If a later step fails, recover the exact packages by their manifest pin. Recovery needs no packaging tools:

```sh
python3 scripts/gihon_packages.py recover --manifest "$pin" --output target/recovered
```

Add `--product` to recover only some packages. If the manifest contains fewer than seven packages, select them.
Recovery checks all selected packages before the output directory appears. If one package is damaged or missing, there is no output.
If a stored file is damaged, the command stops and does not replace it.
To repair it, delete that file from `objects/` in the store and build again.
Pins of packages that earlier revisions built with `scripts/gihon_packages.py` belong to another project. Recover these with that revision.

To move checked packages to another store, export them and send the printed `transfer` pin separately from the file:

```sh
python3 scripts/gihon_packages.py export --manifest "$pin" --output packages.gihon
python3 scripts/gihon_packages.py receive --transfer "$transfer" --input packages.gihon --output target/received
```

`export --completed` moves only allowlisted package and compiler products for reusable build state.
It excludes clients, check receipts, private baselines and their dependent products.
`export --completed --private` and `receive --completed --private` move exact private checkpoints.
Keep these transfers in trusted private storage. Never attach them to a release.
Send the transfer pin separately from the file.
A pin identifies exact bytes. It does not approve a release or replace the [release checks](#native-sdk-release-checks).

## Precompiled full Linux C SDK

Use a release that includes the native SDK archive. Installation needs no source checkout, Rust, Cargo, Zig or Python.
The supported binary target is Linux x86_64 with glibc, tested on Ubuntu 24.04.
The archive includes local, remote, device and directory features, headers, a shared library, pkg-config metadata, examples and license notices.
Other architectures, musl, macOS and Windows are not supported by this archive.
The glibc symbol floor in `BUILD.json` is necessary, but does not certify all newer Linux systems.
Read the signed `runtime.json` for the tested host and other shared-library requirements.

Install GitHub CLI, `curl`, `jq` and GNU tools. Authenticate GitHub CLI for attestation verification.
Set `version` to the release version and `commit` to its trusted full source commit.
Use the existing download directory and a new installation directory:

```sh
gh release download "v$version" --repo reyamira/terminal-engine \
  --pattern 'terminal-engine-c-*-directory.tar.gz*' --dir native-downloads
curl --fail --location --proto '=https' --tlsv1.2 \
  "https://raw.githubusercontent.com/reyamira/terminal-engine/$commit/scripts/install-native-sdk.sh" \
  --output native-downloads/install-native-sdk.sh
archive=$(printf '%s\n' native-downloads/terminal-engine-c-*-directory.tar.gz)
sdk="$PWD/terminal-engine-sdk"
# Hosted release:
bash native-downloads/install-native-sdk.sh "$commit" "$archive" native-downloads/attestation.jsonl "$sdk"
"$sdk/bin/c-proof"
```

For a [local-origin release](#release-origin-and-verification), such as `2.0.0`, replace the installer command with this one:

```sh
bash native-downloads/install-native-sdk.sh --allow-local-origin \
  "$commit" "$archive" native-downloads/attestation.jsonl "$sdk"
```

The `--allow-local-origin` option records your decision to trust the local build host.

The installer verifies the attestation for the selected origin, the exact source commit, archive contents, full features, library digest and host glibc.
It refuses to replace an existing installation. Do not bypass a failed verification.
The bundled proof starts local PTYs under your account. It requires `/bin/sh` and `stty`.

For application builds, install a C compiler and `pkg-config`, then compile the bundled example:

```sh
export PKG_CONFIG_PATH="$sdk/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
cc -std=c11 -pthread "$sdk/examples/c-proof.c" "$sdk/examples/scenario.c" \
  $(pkg-config --cflags --libs terminal-engine) -Wl,-rpath,"$sdk/lib" -o native-client
./native-client
```

The SDK uses a relocatable library path for bundled executables. Rebuild your application's runtime path after moving its SDK.
Keep the notices with redistributed libraries.

Version `1.6.0` and earlier SDK archives remain previews. Release candidates also retain preview archive names.
Version `1.7.0` starts the stable C contract and removes `-preview` from its archive name.
No previous preview receives a retroactive stability guarantee. See the [compatibility policy](compatibility.md).

## Native SDK release checks

Before distributing a native SDK, run the [seven installed client checks](client-interfaces.md#check-all-seven-sdks).
Keep the first accepted stable baseline and the latest stable baseline for each supported target.
For upgrades, replay both unchanged against the candidate. The first stable release requires an explicit bootstrap.
Keep the baseline archives and trusted digests in private offline storage outside expiring GitHub Actions artifacts.
Never replace a failing baseline with the current candidate. Never attach client baselines to a public release.

For the Linux x86-64 archive, glibc 2.39 is the maximum permitted build requirement.
Read `BUILD.json` for the actual library requirement, enabled features, toolchains, input hashes and source information.
New native build records keep only known safe values in `source.settings`.
The `source.compiler_flags` list identifies supplied compiler-flag variables, not their values.
Public records omit raw compiler flags and hashes of private root paths.
A missing source record means that the packager could not establish the origin of a supplied library.
Do not use that record as proof of origin. Verify each `.sha256` sidecar against a trusted digest before installation.
After extraction, run `sha256sum -c SHA256SUMS` in the C SDK directory.
Review the bundled dependency inventory and license texts before redistribution.
To compare archives, keep the source revision, working tree state, toolchains, build inputs and `SOURCE_DATE_EPOCH` fixed.

For Linux x86-64 with glibc, extract the candidate SDK into an empty directory and set `sdk` to its absolute path.
Run the lifecycle checks with the installed library:

```sh
bash crates/c/stress.sh "$sdk" 10000
TE_STRESS_SANITIZE=1 bash crates/c/stress.sh "$sdk" 32
bash crates/c/decoder/run.sh --library "$sdk/lib/libterminal_engine_interop.so.1" --sanitize --rounds 32
```

The sanitizer build instruments the C client. It does not instrument Rust or Zig code in a prebuilt library.
Run the resource checks without sanitizer overhead. Keep the results with the platform and package records.
Do not infer support for another architecture, C library or operating system from a successful Linux run.

To build and check the native C SDK and its installed Python wheel on one machine, run:

```sh
python3 scripts/gihon.py --prepare-crate
python3 scripts/native_platforms.py check native --output native-check
```

The command uses the same Gihon products as CI. It needs Rust, Zig, a C compiler, Vim, Python 3.11 or newer and the wheel tools below.
The new output directory contains the tested library, its schema, `runtime.json` and the wheel.
If a stage fails, correct the cause and run the command again. Gihon then repeats only the unfinished stages.
The standard CI matrix runs C and installed Python checks on Linux ARM64 and Apple Silicon macOS.
Intel macOS is opt-in only. Set `intel_macos: true` for an additional native C and Python check.
Add `--musl` on x86-64 Linux with Docker and network access for the Alpine check.
The Linux gate checks the C ABI, selected wrappers, ownership and decoder behavior.
Full and release validation also require every language, lifecycle stress and unchanged first/latest stable clients.
Automatic runs do not allocate Macs, Linux ARM64 or Alpine hosts.
For an explicit native matrix, use the shared entry point:

```sh
gh workflow run ci.yml --ref main -f mode=native -f native_scope=full
```

Apple Silicon uses Blacksmith upstream and GitHub runners on forks.
If Blacksmith has no capacity, add `-f apple_runner=github` before starting the check.
Intel macOS remains opt-in with `-f intel_macos=true`.
For a pinned Apple Silicon source check, select `native_scope=platforms` and supply the full `release_sha`.
That commit must contain `scripts/native_platforms.py`. Older releases require their matching workflow.
Rerun failed jobs to reuse finished stages. A pinned historical source job starts again from its first stage.
Do not change providers to dismiss a failed test.
Inspect `runtime.json` for linked dependencies and macOS deployment targets.
These jobs do not certify all seven SDKs on those hosts.

For Node checks, select `native_scope=node-macos` for Apple Silicon or `node-macos-intel` for Intel only.
`node-platforms` selects Apple Silicon and three Linux hosts; it excludes Intel.
The Linux scopes are `node-linux`, `node-linux-arm64`, `node-musl-x64` and `node-musl-arm64`.
`node-macos-arm64` remains an alias for the Apple Silicon scope.
Native Apple checks also retain `namespace-6x14`, `namespace-12x28` and `blacksmith-12vcpu` provider options.
Node Apple checks accept only `github` or `blacksmith`.

## Python wheels

The native release export includes the exact tested full-directory Python wheel from the same C library.
It does not rebuild the wheel during release handoff. See the [Python guide](python.md) for installation and usage.
Download the matching full-directory wheel from the same release. Verify its attestation against the trusted release commit before installation.
First, set `commit` and `trust` for the [release origin](#release-origin-and-verification):

```sh
gh release download "v$version" --repo reyamira/terminal-engine \
  --pattern 'terminal_engine_bindings-*+directory-py3-none-linux_x86_64.whl*' --dir native-downloads
wheel=$(printf '%s\n' native-downloads/*+directory-py3-none-linux_x86_64.whl)
gh attestation verify "$wheel" --bundle native-downloads/attestation.jsonl \
  --repo reyamira/terminal-engine --source-digest "$commit" --source-ref refs/heads/main \
  "${trust[@]}" --deny-self-hosted-runners
python3 -m venv terminal-engine-python
terminal-engine-python/bin/python -m pip install --no-index "$wheel"
terminal-engine-python/bin/python -m terminal_engine_bindings.example features
```

Use a matching Linux x86_64 glibc host. The wheel needs no C SDK installation, compiler, Rust or Zig.
Wheel filenames retain their PEP 440 version and feature suffix. Their embedded build record identifies preview or stable distribution status.

To build a wheel from source:

For a Python wheel, install `packaging`, `build`, `setuptools>=77` and `wheel>=0.45`
in a Python 3.11+ virtual environment. Run `bash crates/bindings/package-python.sh --directory` for local, remote, device and directory clients.
For local sessions only, omit `--directory`.
The packager tests an installed wheel in an isolated environment.
The wheel version identifies the build: `+local`, `+remote`, `+device` or `+directory`.
Select one exact build per environment. The variants install the same module.
After installation, run `python -m terminal_engine_bindings.example features` to inspect its capabilities.
Run `python -m terminal_engine_bindings.example local` for a local PTY.
The platform tag describes this build host. It does not certify portability.
Review native dependencies and their redistribution terms before sharing a binary.

## Registry archives

Run `python3 scripts/registry_packages.py assemble` to package the crates offline.
It creates a local registry and an independent consumer project below `target/registry`.
To build that project with the native inputs above, run:

```sh
python3 scripts/registry_packages.py consumer target/registry/contents target/registry
```

Neither command uploads crates. Packaging rejects mixed workspace versions and non-exact local dependencies.
The consumer check runs a real replay session from packaged crates. It checks device,
discovery, relay, tailnet, directory, blob transfer, history, GPU and interop APIs
together. The workspace feature matrix checks individual features separately.
It does not verify registry ownership or publish permissions.
These crates have no commit record. Use only the crates of a release check for publication.

Run `python3 scripts/check-licenses.py` with Python 3.11+ and cached Cargo
sources. Review changes with `--inventory`. A matching inventory detects
drift, not license compatibility. See `resources/ghostty/NOTICE-dependencies.txt`
before redistributing binaries.

The reviewed inventory covers the primary Cargo workspace. For a source distribution, also inspect the independent consumers:

```sh
python3 scripts/check-licenses.py --distribution --inventory > target/distribution-inventory.json
```

Fetch the locked crates for each workspace first. The report combines external Cargo packages by name, version and source.
It rejects conflicting checksums or license declarations. Do not replace the primary inventory with this larger report.
It does not inventory historical fixture generators, system packages, Python packages or npm dependencies.
Review the terms and required notices of the components you actually distribute.

For a dependency review, use `cargo-deny` with every workspace member and feature.
The default package selection misses optional remote and binding dependencies.
The standalone workspaces have independent lockfiles.

```sh
(
  set -e
  for dir in . crates/wasm crates/wasm/host crates/c scripts/iroh-lab scripts/patchbay fuzz examples/gpu-terminal; do
    cargo deny --manifest-path "$dir/Cargo.toml" --workspace --all-features --locked check advisories sources
  done
)
```

Review each result. RustSec covers known Rust advisories, not native Zig sources or host libraries.

## Verification and release

During development, run checks for the changed behavior and its callers.
**Terminal Engine CI** uses `ci.yml` for PRs, merge queues, pushes to `main` and manual validation.
Documentation-only changes need no compilation or Gihon setup.
Workflow changes run pinned workflow lint and repository-policy checks.
Remote changes select remote and binding contracts.
Wrapper-only changes select their installed language clients; shared C ABI changes select all seven.
Lifecycle changes select native stress. Full and release validation retain every required check.
The run summary lists selection, reused receipts and work that remains.

### Integration proof and trust

The required status is **CI integration**.
PR and merge-queue runs test their exact integrated tree, including the current base.
Only verified GitHub metadata for that successful integration can suppress duplicate validation after merge.
The proof requires protected `main`, strict required checks, unchanged CI policy and the same integrated source tree.
It does not import PR caches, receipts, artifacts or declarations of success.
Merge, squash and rebase integrations need the same proof.

Without proof, a push runs checks selected from its actual changed paths.
The planner fetches a missing base once, with a deadline.
If the base remains unavailable, it selects all Linux checks.
A proven push can still run a separate write-side task for changed VT inputs.
It does not repeat the checks that already covered the integrated tree.
A new PR revision cancels its superseded run. Other pushes do not cancel a release.

### Gihon execution and recovery

One capability policy routes every validation request through the same product declarations.
Products declare sources, tools, settings, dependencies and the host capabilities they need.
Hosted workers compare their checkout with the pinned plan before running on the required real host.
The final integration job combines receipts and rejects a missing selected result.
Build-free failures stop the run before other workers start.
Signing separately requires the exact named evidence jobs.
A receipt never approves, signs or publishes a release.

Gihon preparation checks the pinned public crate and the recorded executable bytes.
Each native host prepares its own program; a transferred plan cannot select a foreign executable.
The bootstrap cache key covers source, compiler, host and bootstrap build code.
Other adapter edits do not invalidate that executable.
Private input trees limit declared files but are not a security sandbox.

The graph chooses reusable work from the requested dependency closure before unrelated receipts.
It restores the selected base and VT results together.
The shared Linux VT archive needs an independent link-and-run example before another product can use it.
Native Metal and DX12 products build VT for their own hosts.
WASM builds VT for its target.
CI may sign a changed `main` VT build for `ghcr.io/reyamira/terminal-engine-ci-vt`.
This dependency publication is separate from release publication.
The old `prebuild-vt` and `prebuild-browser` dispatch modes no longer exist.

Matching receipts require unchanged source, commands, tools, settings and dependencies.
Hosted reuse also requires the same runner image identity.
Failed, skipped or cancelled checks never supply success receipts.
A PR can reuse trusted `main` results and its own results.
`main` never restores PR caches or artifacts. Fork PRs save no reusable record.
Manual branches keep separate dependency caches.
Compiler caches can save compilation; they cannot replace verification.
Use `fresh=true` to ignore reusable check receipts while keeping dependency caches.

After a failure, rerun failed jobs in the same run.
Completed independent products remain usable while their exact inputs match.
Public SDK recovery contains only allowlisted package and compiler products.
It excludes private client baselines, captured clients and check results.
Full/release private checkpoint recovery requires `NATIVE_CHECKPOINT_KEY` on trusted, non-fork `main`.
The key is a base64-encoded random 32-byte value.
The workflow encrypts checkpoints for the exact repository, run, plan and worker.
Producers never receive the key. Without it, private recovery is disabled, not weakened.
The cached ciphertext is `target/native-sdk-ci/private/checkpoint.enc`.
The adapter removes its temporary decrypted transfer after import.
The imported private products remain in the runner's native Gihon store, not the public reusable record.
Local `--completed --private` transfers remain plaintext private state and require trusted private storage.
Retention differs by artifact and worker. Keep signed evidence and private release records outside expiring Actions storage.

Routine SDK checks use Go 1.23+ within 1.x and Swift 6.2+ within 6.x.
Full/release checks use Go 1.24.0 and Swift 6.2.
They use Node.js 22 and Rust 1.96.0.
Routine Swift checks disable optimization without removing installed-client, API parity or replacement checks.
Full and release checks retain optimized Swift, lifecycle stress and private stable-client replay.
Routine checks save no private baseline.
New commits reassemble and verify commit-bearing packages without repeating unchanged compilation.

### Ship and resume

Use one clean Linux x86_64 checkout for a release.
`main` must track the correct `origin/main` and match the current upstream tip.
Use the [local release tools and private baselines](#local-first-build-and-resume).
Authenticate GitHub CLI as the configured `LOCAL_RELEASE_APPROVER`.
Provide crates.io credentials through `cargo login` or `CARGO_REGISTRIES_CRATES_IO_TOKEN`.
Complete the [one-time npm activation](#activate-npm-publication) before the next stable publication.

Set `version` to the candidate version, then run:

```sh
python3 scripts/release.py ship "$version"
```

If versions differ, `ship` prepares version files and stops for review, commit and push.
It never commits or pushes the release candidate for you.
Once the candidate is committed, run the same command again.
The previous registry baseline defaults to the accepted latest native baseline version.
Use `--baseline VERSION` when the registry baseline differs.
Choose `--apple-runner github` to avoid Blacksmith, or `--intel-macos` for optional Intel coverage.
Hosted runner charges can apply.

The command starts or reuses exact-source platform evidence while local checks and packaging run.
It freezes the exact crates, native packages, browser packages and public bundle.
Before signing or publication, it requires approval of that frozen bundle's full SHA-256.
Interactive use asks for that digest.
Noninteractive use stops with the digest and a `resume --approve-sha256` command.

For explicit unattended release intent, approve the exact current pushed commit on the first invocation:

```sh
python3 scripts/release.py ship "$version" --approve-commit "$commit"
```

This authorizes only the frozen candidate produced from that full commit.
The driver records the resulting digest approval after required evidence succeeds.
An existing attempt cannot add or change commit authorization.

After approval, the command stages and signs the public-only bundle without rebuilding it.
It verifies signed bytes and creates a final draft before publishing registry crates.
Official Cargo prepares archives from a private exact-commit checkout without compiling.
Every generated archive must match the approved frozen digest before upload.
`cargo publish` uses that same private checkout and target directory.
Cargo retains control of credential providers, registry settings and dependency order.
The driver checks archive digests again after publication and verifies the public downloads independently.
It then publishes the complete GitHub release and dispatches npm publication for stable versions.
It checks public archive bytes, source identity, npm SHA-512 integrity and `latest`.
After all destinations verify, it retains the private baseline and advances only the latest stable baseline.
The first stable baseline remains unchanged.
RC releases skip npm and do not advance the latest stable baseline.
After saving complete public and private receipts, `ship` removes only its verified signing transit draft.
It preserves published assets, tags and durable evidence.

After a stable release and its cleanup are verified, `ship` prepares the next patch version:

- It commits `X.Y.(Z+1)` on `release/X.Y.(Z+1)` from the current `main`, in a temporary worktree.
- It opens a pull request and enables squash auto-merge for that exact commit.
- It then stops. GitHub merges the pull request when the required checks pass.

Your checkout stays on its clean `main`. After the merge, update it before the next release.
Public registry examples and README release links move only to the version that was just published.
The prepared version changes only checkout package versions, exact sibling pins and their lockfiles.

The repository must permit auto-merge. Protection rules still apply; the driver never bypasses them.
If this step fails, `ship` prints a warning. The published release stays complete.
If the pull request falls behind a moved `main`, GitHub does not merge it.
In both cases, run `resume` with the published version. It continues or refreshes the same pull request.
The driver never replaces commits of other authors on that branch, and never reopens a closed pull request.
If `main` already has another version, no pull request is necessary. RC releases skip this step.

After an interruption or a corrected failure, continue the same transaction:

```sh
python3 scripts/release.py resume "$version"
python3 scripts/release.py resume "$version" --read-only
```

Read-only mode reconciles existing public state without external changes.
If `main` moves before completion, resume automatically becomes read-only.
For a completed release, resume inspects public state and continues only the next version preparation.
Every external mutation rechecks the current tip, authenticated actor, frozen files and saved approval.
Existing remote assets must match actual downloaded bytes; matching names are insufficient.
Conflicting immutable bytes, ambiguous dispatches or uncertain crate uploads stop recovery.
Never delete transaction state to force another upload.

If an unpublished candidate is obsolete, explicitly abandon its exact old commit:

```sh
python3 scripts/release.py abandon "$version" --commit "$old_commit"
```

Only the saved candidate owner can abandon it.
Any final publication intent, remote release, tag, crate or npm version blocks abandonment.
Ambiguous uploads or active signing also block it.
Abandonment reconciles every signing request before deleting its exact owned transit draft.
It retrieves and verifies any signed output first.
It can remove an unsigned transit only when authoritative run, job and artifact records establish that signing did not occur.
Ambiguous requests, missing signing evidence or changed transit bytes block abandonment.
Evidence stays in place. `active.json` selects a new private attempt under `attempts/UUID`.
Then `ship` can qualify the same version against the new current `main`.
Abandonment never authorizes publication or deletes published assets.

Private state defaults to `~/.local/state/terminal-engine/release-records/ship/VERSION`.
Set `TE_SHIP_STATE_ROOT` before the first attempt to choose another private root.
Keep its mode `0700`, frozen packages, signed evidence, private baselines and receipts together.
State remains outside disposable compiler caches.
Request identities recover lost dispatch responses without starting duplicate builds or signing runs.
Explicit `resume` retries each saved failed hosted attempt once.
It reruns only failed platform jobs.
For local-origin signing, it reruns retrieval, verification and signing together without rebuilding.
Saved request and attempt identities prevent duplicate dispatch after a lost response.

### Repository protection setup

The checked-in policy describes intended settings; it does not prove live activation.
`.github/repository-policy.json` defines protection.
`.github/action-pins.json` records the allowed full-SHA action references.
Install `PyYAML==6.0.3`, then inspect:

```sh
python3 -B scripts/repository_policy.py check
python3 -B scripts/repository_policy.py plan
python3 -B scripts/repository_policy.py audit
```

`check` is offline. `plan` and `audit` use GET requests only.
`audit` fails on drift.
The plan shows observed settings, exact proposed changes and two approval digests.
After explicit approval, apply those exact values:

```sh
python3 -B scripts/repository_policy.py apply \
  --approve-policy-sha256 "$policy_sha256" --approve-state-sha256 "$state_sha256"
```

Apply requires the exact policy and workflows already deployed on current `main`.
It also requires a successful current-main push with GitHub Actions' **CI integration** check.
Changed state or conflicting existing rulesets stop the operation.
The intended policy requires strict PR integration without recurring review for the solo maintainer.
It blocks `main` force pushes/deletion and `v*` tag updates/deletion.
Direct action references must match the checked-in full-SHA pins.
Live settings require SHA pinning, read-only defaults and no PR approval permission.
Apply preserves the existing allowed-action scope and patterns so reviewed pin updates remain testable.
New published releases become immutable. Historical releases do not change retroactively.

A status name binds the GitHub Actions app, not one workflow file.
A public personal repository cannot restrict policy-file edits to selected maintainers.
Repository write access remains a trust boundary.
Protection does not authorize release-tag creation, package publication or changes to approved bytes.

### Local-first build and resume

This build-only diagnostic runs the same local preparation that `ship` uses. It never uploads, dispatches or publishes.
One release needs two sets of evidence for the same commit:

- The local command runs the Linux x86_64 glibc checks and builds the packages.
- A hosted platform run checks ARM Linux, Alpine, Apple Silicon macOS, and Metal compilation.

The signing workflow refuses a release when either set is missing or incomplete.
The hosted `mode=release` path remains available and covers both sets in one run.

The local path requires a clean, committed Linux x86_64 checkout. Local builds can use any branch.
Install Python 3.11+, `packaging`, Docker with a local engine, `rustup`, `curl`, GNU tar, gzip and binutils.
Use the same Python interpreter for the driver and `packaging`.
The driver checks this dependency before local release checks, builds, or receipt validation.
If `packaging` is missing, install it in a release virtual environment:

```sh
python3 -m venv "$HOME/.local/share/terminal-engine/release-tools"
. "$HOME/.local/share/terminal-engine/release-tools/bin/activate"
python -m pip install packaging
```

Before starting, configure the pinned native Zig and source inputs for the host Rust release checks.
Those checks also require the API tools listed below and access to the previous registry version.
The browser launcher uses an installed Zig 0.17.1, or installs the verified official build below `target/zig`.
It also downloads missing pinned Ghostty source inputs.

The local release requires the public Gihon crate and registry checksum that `scripts/gihon.py` pins.
Prepare the static Linux x86_64 program once:

```sh
python3 scripts/gihon.py --prepare-crate
```

Preparation checks the downloaded crate against its registry checksum before unpacking it.
It uses `Cargo.lock` and Rust 1.96.0, installing that compiler only if missing.
The executable and its separate SHA-256 record stay in ignored `target/tools/`.
A valid prepared program needs no network, Cargo or `rustup` to reuse.
To select another trusted program, set `TE_GIHON` to its path and `TE_GIHON_SHA256` to its SHA-256.

The native launcher provisions its Ubuntu 24.04 tool image and download cache automatically.
To provision them before the release build, run:

```sh
bash scripts/local-native-container.sh --prepare
```

The native gate uses an isolated container and a 16 GiB memory limit by default.
During a local release, `TE_LOCAL_JOBS` defaults to half the detected CPUs, with a minimum of one and maximum of eight.
Set `TE_LOCAL_JOBS` to control the host checks and both build stages.
Up to three products run together. The native build starts beside the first host checks. The browser build has the lowest priority.
The native build uses the full job limit. Each host check and the browser build use half of it.
Thus, at most two full job limits are active together. Zig compilation does not follow this Cargo limit.
Set `TE_LOCAL_NATIVE_CPUS` and `TE_LOCAL_NATIVE_MEMORY` to change the native limits separately.
Standalone provisioning uses two CPUs when neither CPU setting exists.
The browser build provisions Rust 1.96.0, Node.js 24.12.0, wasm-bindgen 0.2.130 and cargo-zigbuild 0.25.0 when needed.
It does not change the default Rust toolchain.
Native and browser builds keep separate persistent compilation caches.
The native cache also keeps an isolated mirror of the candidate source. Each run compares file contents and modes, then replaces only changed files.
Unchanged files keep their modification times, so Cargo can reuse earlier results. Commit times never set file times in the mirror.
Native compilation uses the fixed `SOURCE_DATE_EPOCH` value `315532800`. A new commit time alone does not cause recompilation.
Archive timestamps are also fixed. `BUILD.json` still records the exact commit.
The native launcher repeats its download step only when dependency inputs, pinned source inputs or the download script change.
A changed launcher keeps the tool image and the native cache. A changed tool image starts a new cache, so the next native build is a full build.
Browser host binaries target glibc 2.28. Native SDK binaries retain the Ubuntu 24.04 gate and their recorded glibc requirements.

Keep the accepted first and latest private baselines outside the checkout.
The default trusted index is `~/.local/state/terminal-engine/release-records/stable-baselines.json`.
Set `TE_STABLE_BASELINE_INDEX` to use another accepted index.
For `targets.linux-x86_64-glibc`, its `first` and `latest` records identify each archive, sidecar, SHA256, version and source commit.
Archive and sidecar paths must stay inside the index directory, use relative paths and contain no symbolic links.
Read the trusted hashes from accepted release records, not from the candidate or its sidecars.
The local path requires these baselines. It does not bootstrap a new stable baseline or replace the accepted index.

Set `baseline` to the previous published Rust version, then run:

```sh
commit=$(git rev-parse HEAD)
candidate="$PWD/target/local-release/$commit"
python3 scripts/release.py local "$baseline" --commit "$commit" --output "$candidate"
python3 scripts/release.py receipt "$candidate" --commit "$commit"
```

The output path defaults to `target/local-release/<HEAD>`.
The local command runs these checks and builds:

- the registry release checks;
- all behavior contract groups, with `scripts/behavior-producer.sh`;
- the independent source consumer, with `scripts/check-source-consumer.sh`;
- the Vulkan compile and link check, with `scripts/gpu-portability-producer.sh`;
- the full Linux seven-client gate, with lifecycle and decoder checks;
- the browser packages.

The contract, source and Vulkan checks use the hosted commands with Rust 1.96.0. The driver installs that toolchain if it is missing.
These three checks run on your host, not in an Ubuntu 24.04 image. They build Ghostty VT from the pinned source.
The command keeps the exact tested native and browser packages. It does not publish, upload or dispatch a workflow.
It does not check ARM Linux, Alpine, macOS or physical GPU hardware.

One Gihon graph schedules all of these checks and builds.
Each host check depends only on its declared source files, tools, settings and baseline. A new commit repeats only the checks whose inputs changed.
The registry archives and the native and browser packages record the commit, so each new commit creates them again.
The native build runs the hosted seven-SDK graph. The browser build runs the browser products of the shared CI graph. Both reuse unchanged compilation results.
They run as separate stages because Gihon gives one environment to all products of a run.
The native build needs its container, and the browser build needs other tools than the host checks.

Rerun the same command after a failure or an interruption.
The first failed product stops the unfinished ones, including the native container. An interruption does the same.
If the driver itself is killed, the next local release in the same checkout removes a remaining container.
Every product that finished is kept and reused while its inputs still match.
If only the validation of the packages failed, the same command validates them again without a rebuild.

The store and its trusted pins are in `target/release-driver/`. The store can contain private client baselines.
Do not copy it to shared or public storage. It grows with each release.
To free the space, delete `target/release-driver/store`. The next release then runs every check and build again.

The driver creates the output directory and its receipt in one step, after all checks pass and all package bytes are valid.
A stored result does not approve a release. The receipt still requires the exact source, baseline and artifact validation.
Changed or damaged output fails validation. Do not edit a receipt to make it pass. Delete that output and rerun the command.
The `receipt` command revalidates source and artifact identities without rebuilding.
Keep `private/`, retained baselines and receipts out of public release files.

### Artifact privacy

New release builds reject private build paths, sensitive metadata and credentials before public handoff.
The gate checks the final package bytes, not only build flags or source files.
It covers native SDK packages, Python wheels, browser host archives, npm archives and prepared registry crates.
Hosted native sealing and local-origin import must pass before their separate signing jobs can run.
The browser workflow uses the same package gate before uploading its npm and host archives.
Any finding or inspection error stops the release path. The gate never executes candidate programs or loads candidate libraries.
The scanner uses only Python's standard library. It does not run `ldd`, package scripts or payload code.
It scans nested tar, gzip, ZIP and ar containers, including wheels, JARs and NuGet packages.
It checks ELF loader paths and compressed debug sections, WASM bytes, and raw PE and Mach-O strings.
It also checks UTF-16 strings, known credential forms and context-specific private path prefixes.
Path checks respect boundaries. A private `/work` prefix does not reject `/worker`.
Generic path inference applies to binaries and generated metadata.
Authored source and documentation can contain illustrative paths, but exact private prefixes and sensitive content still fail.
Inspection limits are 512 MiB per file, 4 GiB expanded data, 50,000 archive members and eight container levels.
Repeated identical library bytes receive one scan per package set.

Compiler remapping uses stable virtual source paths. Explicit compiler flags remain intact.
External target-specific Cargo flags can override the default remapping.
If those flags expose private paths, the final package gate rejects the result.
Correct the build inputs and rebuild the affected package. Do not remove findings from receipts or change signed packages.

The gate does not prove source-to-binary correspondence, reproducibility, platform support or the absence of every possible secret.
Review dependency notices, public metadata and the exact files before publication.
Private compatibility baselines and local validation records remain outside the public payload.
Existing signed releases retain their original verification meaning. They do not gain a retroactive privacy guarantee.
New local-origin attestations bind the privacy policy identifier in their signed predicate.
Verification preserves older predicates that did not claim that policy.

To inspect final files before a separate manual publication, run:

```sh
python3 -I scripts/artifact_privacy.py "$archive" --forbid-prefix "$PWD" --json
```

Use the unchanged inspected archives for publication. Inspection does not authorize publication.

### Hosted platform checks for a local release

Push the exact candidate commit to `main`. Then start the platform checks:

```sh
gh workflow run ci.yml --ref main -f mode=platform
```

`ship` starts or reuses this evidence automatically while local checks run.
The direct dispatch is diagnostic. Third-party runner charges may apply.
To discover or start the exact platform request through the diagnostic adapter, use:

```sh
python3 scripts/release.py handoff platform "$candidate" --ensure
```

It accepts `--apple-runner`, `--intel-macos` and `--retry-failed`.
Retry resumes a known failed attempt. It never repeats an uncertain request.
It runs ARM Linux, Alpine, Apple Silicon macOS, Metal compilation, and the release tool tests.
It does not repeat the Linux x86_64 glibc jobs or build release packages.
To use GitHub's Apple Silicon runner, add `-f apple_runner=github`.
Intel macOS is not selected or required by default. Add `-f intel_macos=true` to include its native C and Python check.

After the run succeeds and the local candidate is complete, check the evidence without changing anything:

```sh
python3 scripts/release.py handoff platform "$candidate" --run "$platform_run"
```

The check requires a successful manual run of `ci.yml` on `main` at the candidate commit.
It requires a successful result from every mandatory platform job, including Apple Silicon macOS.
A skipped or missing mandatory job fails the check, even when the run succeeded.
When a run includes Intel, the check requires its successful result and records that coverage.
Historical runs still require the same upstream workflow, exact commit, successful jobs, and valid run identity.
Intel results cannot replace Apple Silicon results.
If a job fails, you can rerun the failed jobs in the same run. The latest attempt of each job counts.
A successful `full` or `release` run at the same commit is also accepted, so do not repeat it.

### Manual local-origin signing

Create the public-only handoff bundle locally:

```sh
python3 scripts/release.py handoff bundle "$candidate"
```

This command includes only validated native and browser release files and their public manifest.
The manifest lists the local checks that passed. It excludes private baselines, compiled test clients and local receipts.
Keep the local build and bundle when signing is not yet approved.

For staging or signing, clean `HEAD` must equal the current upstream `main` tip.
Use an authenticated GitHub CLI session with access to draft releases and workflow dispatch.
The repository owner must set `LOCAL_RELEASE_APPROVER` to the approved GitHub login before signing.
The signing workflow refuses an unset or different approver.
After reviewing the candidate and public bundle, explicitly stage the bundle:

```sh
python3 scripts/release.py handoff stage "$candidate"
```

This uploads to the separate draft `local-signing/<full commit>`, visible to repository collaborators.
It does not publish a versioned release. Never publish this transit draft.
For diagnostic signing, use the independently reviewed bundle SHA256 and platform run:
Add `--retry-failed` to resume a known failed signing attempt with fresh same-attempt approval verification.

```sh
python3 scripts/release.py handoff sign "$candidate" \
  --platform-run "$platform_run" --approve-sha256 "$bundle_sha256"
```

This command records dispatch intent and recovers the same request after a lost response.

The workflow requires its source commit to match the candidate.
Its first job reads the draft and checks the approved SHA256. GitHub shows drafts only to a token with write access.
Thus, only this job has `contents: write`. It does not check out the repository or run repository or package code.
The verification job receives the public bundle without signing rights.
It passes only checked digests and approval metadata to the isolated signing job.
The signer receives no package bytes and performs no checkout, build, extraction or candidate execution.
Neither verification nor signing can write repository contents.
The verification job reads the platform results from GitHub again and requires the full list of local checks in the public manifest.
The workflow performs static hosted checks and signs the approved local bytes. It does not rebuild or repeat the native gate.
Its predicate, `https://terminal-engine.dev/attestations/local-release/v1`, states that the artifacts came from a local build.
The predicate's `release_evidence` records the local check claims and the hosted run, attempt and job IDs.
The Linux x86_64 results are claims from the approved maintainer. GitHub did not repeat them.
The hosted platform jobs tested the same source commit, not the signed package bytes.
This approval does not establish that GitHub built or independently tested the binaries.
Existing `ci.yml` attestations retain their hosted-build meaning.

If an attempt fails before it uploads the signed output, use **Re-run all jobs**. Signing requires verification in the same attempt.
**Re-run failed jobs** cannot recover a failed signing job here. The job refuses to sign without a new approval check.
Do not rerun a successful signing run. The workflow refuses to sign again in a run that already has a signed output.

After the exact-source signing run succeeds, download and verify its unchanged output:

```sh
python3 scripts/release.py handoff fetch "$candidate" --run "$run_id" --output target/signed-local-release
```

Fetch downloads attestation and verification metadata, not another copy of every package.
It combines that metadata with the unchanged frozen local public files.
It uses hardlinks, or copies only across filesystems. It never rebuilds or repackages.
It then verifies the run, provenance, signatures, complete subject digests and exact bundle bytes.
Keep the complete signed output and its offline verification evidence.
Repeated bundle, stage and fetch commands validate existing output instead of replacing conflicting files.
If a stage upload stops early, run `handoff stage` again with the same candidate directory and GitHub login.
It removes only the incomplete asset of its own recorded upload. It never replaces a completed upload.
If another person or directory started the incomplete upload, the command stops and prints the asset ID.

You can accept this release as the latest private baseline before you fetch or clean up.
The `fetch` and `cleanup` commands then require the index to name this exact version, commit and saved baseline digest, with the same first baseline.
They still validate every saved file, the earlier upgrade evidence and the signed output.
After any other index change, all handoff commands stop. The other commands require the original index.
Signing and staging do not authorize later publication.

The signed output keeps packages under `native/` and `browser/`, with the attestation bundle and verification records at its root.
These local-origin packages need explicit trust approval. Verify them as described in [release origin and verification](#release-origin-and-verification).
The normal `ship` path creates and publishes the complete release after exact-byte checks.
Manual publication must attach unchanged packages and `attestation.jsonl` to the signed commit.
State the local origin in the release notes.
A manually created release needs the explicit [npm diagnostic dispatch](#publish-the-browser-package-to-npm).
To install the C SDK from the signed fetch output, use the installer opt-in:

```sh
archive=$(printf '%s\n' target/signed-local-release/native/terminal-engine-c-*-directory.tar.gz)
bash scripts/install-native-sdk.sh --allow-local-origin "$commit" "$archive" \
  target/signed-local-release/attestation.jsonl "$PWD/terminal-engine-sdk"
```

### Publish the browser package to npm

`ship` dispatches `publish-npm.yml` once after the stable GitHub release is public.
The workflow has no release-event trigger, so different GitHub credential types cannot create duplicate publication runs.
After [first activation](#activate-npm-publication), publication needs no recurring npm login or approval.
PRs, pushes and prereleases cannot start this publication path.

The verification job runs trusted `main` code and requires the exact signed local-origin tarball.
It checks the release tag, source commit, package name, version, npm settings and repository.
The full approved `commit`, release tag and dispatch SHA must all equal the current upstream `main` tip.
The publication job checks live `main` again immediately before publishing or repairing `latest`.
Hosted browser archives remain ineligible because they have no package attestation.
The separate OIDC publication job has no checkout, build, package scripts or permanent npm credential.
It uploads the unchanged tarball through the official pinned npm CLI.
The job uses empty npm configuration files and a fixed anonymous publication directory.
Npm's `_from` and `_resolved` metadata therefore contain no workstation or runner identity.
Npm provenance stays disabled because this workflow did not build the package.
Verify the [release signature](#release-origin-and-verification) instead.

Use `resume` after a failed coordinated publication.
For a manually published release, or an isolated publication diagnostic, run:

```sh
gh workflow run publish-npm.yml --ref main -f tag="v$version" -f commit="$commit"
```

An existing version must have the same archive bytes and SHA-512 integrity.
If only `latest` is stale, explicit recovery can repair it:

```sh
gh workflow run publish-npm.yml --ref main -f tag="v$version" -f commit="$commit" -f recover_latest=true
```

Set `commit` to the full approved candidate SHA, not an older ancestor of `main`.

Recovery never republishes an existing version, replaces conflicting bytes, backdates a release or supersedes a newer `latest`.
The workflow confirms public bytes, integrity and `latest` before success.
Tag repair uses npm OIDC. If npm denies that grant, the workflow stops without a permanent-token fallback.
`resume` retries a failed npm run only if mutation was skipped, or exact published bytes need `latest` repair.
A missing version after an attempted upload remains ambiguous and is not uploaded again automatically.

#### Activate npm publication

The GitHub environment `npm-production` must exist and allow deployments only from the branch `main`.
Do not add required reviewers, because they stop the automatic publication.

The publication workflow and trusted publisher must be available on `main`.
Add the npm trusted publisher immediately before the first eligible publication.
A new trusted publisher expires if its first publication does not succeed within 2 days.
Use npm 12.2.3 or later and an npm account with write access to the package. npm asks for two-factor authentication:

```sh
npm trust github @reyamira/terminal-engine --repo reyamira/terminal-engine \
  --file publish-npm.yml --env npm-production --allow-publish
```

Then run `ship` or resume the approved candidate. Later releases need no npm action.
If the trusted publisher expires, delete it in the npm package settings and add it again.

### Local cleanup

After a verified fetch, explicitly delete only the signing transit draft:

```sh
python3 scripts/release.py handoff cleanup "$candidate"
```

Cleanup revalidates the signed output before deleting the matching draft. It leaves public releases and tags unchanged.
If `main` moved, a verified old transit draft has one explicit cleanup path:

```sh
python3 scripts/release.py handoff cleanup "$candidate" --allow-moved
```

This requires the saved signed evidence and the authorized actor on clean current `main`.
It permits only deletion of that exact verified signing transit draft.
It cannot publish a release, replace bytes or delete public assets.

For an unpublished unsigned transit after `main` moves, use the separate abandonment diagnostic:

```sh
python3 scripts/release.py handoff abandon-transit "$candidate" --allow-moved
```

It reconciles exact ownership, bundle bytes, signing runs, jobs and artifacts.
Active or ambiguous signing blocks deletion.
If signing started, it retrieves and independently verifies the signed output before deleting the transit.
No earlier signed fetch is required.
The coordinator's `abandon` command invokes this check automatically after excluding remote publication.

To retrieve an old candidate without publication, use:

```sh
python3 scripts/release.py handoff fetch "$candidate" --run "$run_id" \
  --output target/signed-old-candidate --allow-moved
```

This requires the current authorized actor and verifies the old candidate's exact signed identity.
Keep private baselines, trusted hashes and accepted release records in offline storage.
The native cache defaults to `${XDG_CACHE_HOME:-$HOME/.cache}/terminal-engine/local-native/<tool-image-content-sha256>`.
Its matching image is `terminal-engine-local-native:<dockerfile-sha256>`. These two values differ.
Set `TE_LOCAL_NATIVE_CACHE_ROOT` to change the cache parent. The provision command prints the exact cache path and image tag.
To recover disk space, remove only the selected cache version and matching image after preserving release records.
When no browser build or Alpine check runs, these separate caches can also be removed:
`target/local-browser-tools`, `target/local-browser-tool-build`, `target/gihon-ci/browser-build`, `target/local-browser-zig-cache` and `target/zig`.
The pinned wasm-bindgen installation is `target/wasm-bindgen-0.2.130`. Keep it for reuse, or remove it to force reinstallation.
There is no automatic cleanup of local candidate output.

### Hosted validation and export diagnostics

Use these commands to diagnose hosted validation or recover an existing hosted-origin release.
Use `ship` and `resume` for the normal local-origin release path.
The workflow rejects first-stable bootstrap after a stable native archive exists.
Do not bootstrap again to replace missing compatibility evidence.
For a later stable hosted build, retain first/latest baseline archives and trusted digests in private durable storage.
Set `NATIVE_BASELINE_FIRST_URL` and `NATIVE_BASELINE_LATEST_URL` to private HTTPS download URLs in repository secrets.
Do not put signed URLs in workflow inputs or release files.
Supply the independently recorded digests:

```sh
gh workflow run ci.yml --ref main -f mode=release \
  -f native_baseline_first_sha256="$first_sha256" \
  -f native_baseline_latest_sha256="$latest_sha256"
```

The trusted `main` job checks each digest before extraction.
It does not create storage or expose baseline secrets to PRs or nonrelease jobs.
Baseline artifact-ID inputs no longer exist. New runs never publish private client baselines.
Retain the first baseline permanently. Accept a new latest baseline only after successful stable release validation.
For local diagnostic gates, set `TE_SDK_FULL=1`, `TE_SDK_REQUIRE_BASELINES=1` and both trusted baseline archive variables.

`release` runs all contract groups, the independent source consumer, all native SDK platforms,
Vulkan and Metal compilation, and the browser package build. It does not publish.
Use `mode=full` for the same validation without building distribution archives for the browser.
A `full` run checks the WASM modules and the browser host directly instead.
All manual validation now starts through `ci.yml`.
Reusable worker workflows are not separate dispatch entry points.

| Diagnostic | Dispatch inputs |
|---|---|
| All Linux checks | `mode=linux` |
| Full native matrix | `mode=native native_scope=full` |
| Selected behavior groups | `mode=behavior groups=remote,bindings` |
| Routine WASM and host checks | `mode=browser scope=all` |
| Browser release archives | `mode=browser-artifacts archive_release=true glibc=2.28` |
| Vulkan and Metal compilation | `mode=gpu gpu_scope=portable` |
| Vulkan compilation only | `mode=gpu gpu_scope=linux` |
| Windows DX12 compilation only | `mode=gpu gpu_scope=dx12` |
| Portable compilation plus DX12 | `mode=gpu gpu_scope=portable windows=true` |
| Physical Metal and portable compilation | `mode=gpu gpu_scope=portable hardware=true` |

Pass each input with its own `-f` option.
For example:

```sh
gh workflow run ci.yml --ref main -f mode=gpu -f gpu_scope=dx12
```

`hardware=true` requires trusted upstream `main` and rejects software adapters.
DX12-only mode skips source, Vulkan, Metal and physical hardware checks.
Compilation proves neither hardware execution nor rendering behavior.
Local `scripts/check-gpu-portability.sh` retains preparation, offline source overrides, compilation and explicit hardware checks.
Windows DX12 runs without filesystem isolation. Metal and DX12 use their own native VT builds.
Use `fresh=true` only when you need fresh check receipts.

#### Recover a failed release run

Use **Re-run failed jobs** in the same run. GitHub keeps the successful jobs and their artifacts from earlier attempts.
A failed platform, GPU or contract job repeats without a new SDK build.
If only signing failed, only the signing job repeats. It signs the same tested package.
Before signing, CI requires a successful latest result from each required job. A skipped or missing job blocks signing.
CI then selects the package by the artifact ID that the successful SDK job uploaded.

Artifact names end with the attempt that uploaded them, so the package and its attestation can have different numbers.
The export commands below select the correct attempts. Do not select artifacts by the newest name.
A new attempt keeps the earlier packages and attestations. **Re-run all jobs** builds and signs new packages.
GitHub permits reruns for 30 days. Recovery also requires every selected package and evidence artifact to remain available.

#### Export the release artifacts

Every job of the release run must succeed before you export any artifact. This includes the browser archives and signing.
If a job failed, rerun the failed jobs first.

Do not rebuild the browser archives. Export them from the successful release run and the matching source checkout:

```sh
python3 scripts/release.py browser-artifacts "$run_id" --output target/browser-release
```

The driver checks the recorded artifact digest, archive checksums, source commit, target and privacy policy.
Hosted browser archives have no signed attestation.
Keep the native SDK validation baselines separate from public packages.
Install Python 3.11 or newer and the Python `packaging` package for the export driver.
For a successful `release` run on `main`, fetch its exact tested native packages from the matching source checkout:

```sh
python3 scripts/release.py native-artifacts "$run_id" --output target/native-release
```

The driver requires a successful exact-source release run and verifies the signed manifest, payload digests and attestations.
Before extraction, it checks each artifact's source run, size and recorded digest. An expired or changed artifact stops the export.
A failed export leaves no output. Run the same command again.
It exports the seven exact tested SDK artifacts, their sidecars, `runtime.json` and `release-manifest.json`.
It preserves the source, target and build provenance and does not rebuild packages during export.
The output includes the original attestation bundle as `attestation.jsonl`.
The driver does not build, publish, dispatch CI or create a release.
After approval, attach the unchanged exported files to the matching release.
Keep a separate copy of the attestation bundle and private client baseline in the release records.
Never publish the client baseline or compiled test clients. Preserve the baseline archive and trusted digest in private offline storage.

Before release, review package names, licenses and native source notices.
Install `tomlkit` for `prepare`. Use a major version bump for incompatible changes.
Prepare the next major candidate against the published `1.7.0` baseline:

```sh
python3 scripts/release.py prepare 2.0.1
```

The driver accepts canonical `MAJOR.MINOR.PATCH` and `MAJOR.MINOR.PATCH-rc.N` versions, with a positive RC number.
It rejects leading zeroes, other prerelease names, build metadata and whitespace.
For a release candidate, use `prepare 1.0.0-rc.1`, then `prepare 1.0.0-rc.2` for the next candidate.
Use `prepare 1.0.0` for the stable release.
Each command updates exact sibling pins, the browser npm version, lockfiles and current documentation references.
The Node package producer reads its version from the matching C SDK.
Historical API baselines, signed 1.7.0 artifacts and accepted release records stay unchanged.
Preparation does not publish a release or change the stable C ABI family.

Review the version changes, exact sibling pins, lockfiles and license inventory.
Commit the candidate before running the release checks:

```sh
python3 scripts/release.py check 1.7.0
```

The argument to `check` is the **previous** registry version. The command
checks formatting, licenses, API compatibility and individual features. It
also packages the crates, builds an independent consumer and checks publication without an upload.
Neither `prepare` nor `check` uploads crates.
Use a Linux native-offscreen build host with the pinned native inputs above.
By default, the command reads these inputs from `target/sources`.

The checks require a prepared Gihon program. Gihon runs two checks at a time and stops at the first failure.
Rerun the same command after a failure or an interruption. Finished checks stay valid until one of their own inputs changes.
These inputs are the source files that the check uses, its tools, build settings, native inputs and registry baseline.
For example, a documentation change does not repeat the API check.

| Check | Repeats after a change to |
|---|---|
| `fmt` | Rust sources, manifests or the default toolchain |
| `licenses` | Sources and notices below `crates` and `resources`, the lockfile or the reviewed inventory |
| `api` | Library sources, the API tools, the nightly toolchain or the baseline version |
| `features` | Library sources, the compilers, native inputs or the baseline version |
| `registry_contents` | Any packaged file |
| `registry_consumer` | The packaged contents, compilers or native inputs |
| `registry` and `registry_preflight` | Any packaged file or the commit |

Only the final crates contain the commit. The driver accepts them only if all other contents equal the checked ones.
A [local release](#local-first-build-and-resume) uses the same results and adds the Linux checks and artifacts.
If a check needs a new source file, declare it in `scripts/release_checks.py`.
Before an upload, `publish` compares every check with the current inputs again. It builds nothing.

For just the compatibility and feature checks, run
`bash scripts/check-release.sh 1.7.0`. Append `--api-only` or `--features-only`
to select one stage. Do not set `DOCS_RS` in your shell.
Published RC versions can also serve as API baselines, for example `check 1.0.0-rc.1`.
Use the full version, including the RC suffix, for `publish` and `verify`.
An RC check does not authorize publication or replace the stable release check.

Upgrade native dependencies together. Review the [compatibility policy](compatibility.md)
for remote protocols, generated bindings, native checkpoints, and upgrade notes.

The gate uses `cargo-hack`, `cargo-semver-checks` and `cargo-public-api`
with a nightly Rust toolchain. Compare against a published version, not a Git ref.
Review each package's additions, removals and signature changes under
`$CARGO_TARGET_DIR/api-diff/1.7.0/` (default `target/graphics/api-diff/1.7.0/`).
The reports include full, default and no-default-feature surfaces for each published library.
Version-aware semver checks enforce release policy. Breaking releases also retain a compatible-release diagnostic.
Review the [Rust API gate](development.md#rust-api-review-and-release-checks) for report formats, experimental boundaries and limits.
The API tools share an isolated Cargo dependency build without linking Ghostty.
Public diffs exclude private and hidden items. Semver checks need both.
The gate caches the two published views separately and regenerates the candidate.
Native checks still use real libraries.


Registry preflight requires network access but no publication credentials.
After reviewing the reports, push the checked commit to `origin/main`.
For a registry-only diagnostic, `publish` requires the approved checked crates and their saved verification evidence.
It requires registry credentials and the candidate and baseline versions, in that order:

```sh
python3 scripts/release.py publish 2.0.1 1.7.0
```

To check published archive checksums and source revision without uploading,
run `python3 scripts/release.py verify 2.0.1` from the released revision.
After an interrupted upload, rerun `publish` only to reconcile registry state.
An uncertain prior upload that remains invisible stops recovery; the driver never blindly retries it.
Conflicting bytes, a yanked version or another source revision stop publication.
