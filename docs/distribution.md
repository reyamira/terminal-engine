# Source distribution and registry releases

Use this guide for source bundles, Python wheels, registry archives, and release preparation.
For application setup, return to the [capability index](../README.md).
Read the [compatibility policy](compatibility.md) before upgrading.

## Browser SDK and standalone host

For an [embedded terminal](client-interfaces.md#embed-the-browser-client), use the npm tarball.
For a standalone session on GNU/Linux, extract the host archive and run the binaries under `bin/`.
Check `PLATFORM.txt` for the target architecture, required shared libraries and glibc version.
The archive includes the browser assets inside the host. The Iroh companion is optional.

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
Before publishing `@reyamira/terminal-engine`, confirm that the npm account has publish access to the `@reyamira` scope.

### Reuse browser packages with Gihon

This path is optional and local. By default, packaging does not use Gihon, and the hosted workflows never do.
Use it to repeat browser packaging without compiling unchanged parts again. It makes the same two archives and checksum file.
Compiled bytes depend on the source directory, so they can differ from the bytes of a default build. The checks are the same.

Prepare the trusted private program and its digest as for the [SDK packages](#reuse-local-sdk-packages-with-gihon). Then add both to the normal command:

```sh
python3 scripts/package-browser.py artifacts --output target/browser-1 \
  --gihon "$gihon" --gihon-sha256 "$gihon_sha256"
```

The build prints a JSON report with a `manifest` pin. Save the pin outside the store, for example in your build record.
To reuse unchanged outputs, supply the pin of a trusted build:

```sh
python3 scripts/package-browser.py artifacts --output target/browser-2 --gihon-base "$pin" \
  --gihon "$gihon" --gihon-sha256 "$gihon_sha256"
```

The build has five outputs. Each one is built again only when its own inputs change:

| Output | Contents | Uses |
|---|---|---|
| `wasm_base` | Default WASM module | Sources and `crates/wasm/Cargo.lock` |
| `wasm_webgpu` | WebGPU WASM module | Sources and `crates/wasm/Cargo.lock` |
| `sdk` | npm package | Both modules, JavaScript files, notices |
| `host_binaries` | Host and Iroh programs | `wasm_base`, page files, sources, `crates/wasm/host/Cargo.lock` |
| `host` | Host archive | `host_binaries`, notices, source commit |

Only `host` records the source commit. A new commit without other changes repeats that archive, but compiles nothing.
The key of each output also includes its tools, the glibc baseline, Cargo configuration, and native dependency files.
The npm package and host archive also include the license files that they copy from the Cargo registry.
Compiled registry sources have the same trust as in a normal Cargo build. If you do not trust the Cargo cache, do not reuse a pin.
Cargo configuration that replaces sources with local files, such as `paths` or a path patch, stops the command.

With `--gihon`, the output directory must be new or empty. All files appear there in one step.
Relative paths in environment variables, such as `CARGO_HOME`, start at the repository root.

Gihon runs each producer in a private copy that contains only the declared files of its output.
These copies stay in the store, below `trees`. Do not put your own files there. Store cleanup does not remove the copies.
The copies limit the inputs, but they are not a sandbox. Run only producers that you trust.
If a producer needs a new file, declare it in `scripts/browser_inputs.py`. New files must be in the Git index.
Each compiled output has its own Cargo cache below `target/gihon-browser/build`, so the first build compiles everything once.
Another store or checkout directory changes the compiler paths, so the first build there also compiles everything.
Producers do not receive your other environment settings, such as `RUSTFLAGS` or `CARGO_PROFILE_*`.
Only one build runs at a time. After a killed command, the next build waits until the old producers stop.
Do not edit declared files during a build. The build stops if its inputs change.
When no build runs, you can delete `target/gihon-browser/build` to save space.

Every request ends with the normal archive, privacy and checksum steps, even if nothing was built.

| Option | Use |
|---|---|
| `--gihon-plan` | Explain which outputs would be built and why. Combine it with `--gihon-base`. |
| `--gihon-inventory FILE` | Save the input records of a build. Later, `--gihon-prior-inventory FILE` names the changed files in a plan. |
| `--gihon-checkpoint-log FILE` | Write a pin to a new file after each output. |
| `--gihon-resume CHECKPOINT` | Continue your own stopped build from the last pin in that log. Changed inputs stop it. |
| `--gihon-recover PIN` | Extract the archives of a trusted build without building. If one archive is missing or damaged, you get neither. |
| `--gihon-store DIR` | Select another store. The default is `target/gihon-browser/store`. |

If a version manager selects Node or Python by directory, use the default store. Then the checks and the producers use the same program.

Recovery accepts only a host archive that records the current commit, version, target and glibc baseline.
With `--release-version`, the archive must also record a clean source, and the checkout must be clean.
Recovery does not compare tools or files outside Git. To compare them, use `--gihon-base` instead.

For the [local release build](#local-first-build-and-resume), set these variables before you run `scripts/local-browser.sh`.
The clean source, toolchain, glibc 2.28 and archive checks do not change:

| Variable | Option |
|---|---|
| `TE_BROWSER_GIHON` | `--gihon` |
| `TE_BROWSER_GIHON_SHA256` | `--gihon-sha256` |
| `TE_BROWSER_GIHON_STORE` | `--gihon-store` |
| `TE_BROWSER_GIHON_BASE` | `--gihon-base` |
| `TE_BROWSER_GIHON_RESUME` | `--gihon-resume` |
| `TE_BROWSER_GIHON_RECOVER` | `--gihon-recover` |
| `TE_BROWSER_GIHON_CHECKPOINT_LOG` | `--gihon-checkpoint-log` |

A pin identifies exact bytes. It does not approve a release.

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

This command builds a separate locked consumer with CPU, GPU, automation and
Linux interop support. It does not use root patches or run GPU hardware.
Use `--features ""` for pure Rust or `--features pty` for dedicated PTYs.
Use `--features shared-io` to check shared PTY transport.
Cargo must already have the required Rust dependencies.

Run `bash scripts/check-external-consumer.sh --source "$PWD" --acceptance all`
from the extracted workspace for independent Gizmo-style, Terma-style and
remote client checks. Use `--acceptance remote` for only the direct QUIC and
PTY exercise. They test engine contracts, not the applications themselves.
The checks require `/bin/sh` and `stty`. By default they need no display.
Use `--acceptance gizmo --gpu required` to require GPU coverage.

All eight workspace packages target `2.0.0`, with exact local dependency versions.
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
The archive under `target/packages/` contains the operations, remote, device and supervisor binaries.
It includes TypeScript clients and manifests generated by that operations binary.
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
Before using any package, verify its GitHub attestation against that commit and the trusted `ci.yml` workflow:

```sh
gh attestation verify "$artifact" --bundle native-downloads/attestation.jsonl \
  --repo reyamira/terminal-engine --source-digest "$commit" --source-ref refs/heads/main \
  --signer-workflow reyamira/terminal-engine/.github/workflows/ci.yml --deny-self-hosted-runners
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

The unreleased checkout produces one C-backed `@terminal-engine/node` package for JavaScript and TypeScript.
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
Do not rename or rebuild that historical payload to apply the checkout migration.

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

### Reuse local SDK packages with Gihon

This path is optional and local. By default, the normal producers, CI and releases do not use Gihon.
Use it to repeat packaging without rebuilding unchanged packages. It covers the C archive, Python wheel, Swift, Kotlin, Node.js, Go and C# packages.
It runs the normal producers with an installed native SDK. It never compiles the engine.

Gihon is a private tool. This repository supports revision `8839e704ca2ed524db41cb5c3728f38765a8a456`.
Build that revision yourself with `cargo build --locked --release`, then record the SHA-256 of the program.
Set `gihon` to its path and `gihon_sha256` to your recorded digest. The command refuses any other program and does not download it.
`plan` and `build` also refuse a program that cannot track tools or isolate producers, before a producer runs.
To check a program without an SDK, run `python3 scripts/gihon.py --gihon "$gihon" --gihon-sha256 "$gihon_sha256"`.
Set `sdk` to an installed native SDK for Linux x86_64 glibc with all features, at the same version as this source.
Use an SDK that you trust. The command checks its library, schema and notices against its own records, but not its origin.

Use a complete SDK, such as an extracted C SDK archive. The Python package requires its `SHA256SUMS`.

Programs come from your `PATH`. All packages need Bash and Python 3.11+. Each package also needs its own tools:

| Package | Tools |
|---|---|
| `c` | C compiler, GNU binutils, tar, gzip |
| `csharp` | .NET 10 SDK |
| `go` | `gofmt` |
| `kotlin` | JDK, `kotlinc`, and `JNA_JAR` set to the path of JNA 5.18.1 |
| `python` | `python3` with `build`, `setuptools`, `wheel` and `packaging` |
| `swift` | Swift, `readelf` |
| `typescript` | Node.js with its development headers, npm, C++ compiler, GNU binutils, and `TE_NODE_DEPENDENCIES` |

`TE_NODE_DEPENDENCIES` is a directory with the npm archives of the build dependencies. Create it once, with network access or an npm cache:

```sh
npm pack --prefer-offline --pack-destination "$TE_NODE_DEPENDENCIES" \
  typescript@5.7.3 @types/node@22.10.5 undici-types@6.20.0
```

After this step, packaging does not use the network.

```sh
python3 scripts/gihon_packages.py build --sdk "$sdk" \
  --gihon "$gihon" --gihon-sha256 "$gihon_sha256" --output target/packages-1
```

Without `--product`, each command handles all seven packages.
Use `--product NAME` to select one package, and repeat the option for more. The names are `c`, `csharp`, `go`, `kotlin`, `python`, `swift` and `typescript`.
A selected package needs only its own tools. The new manifest contains only the selected packages.

A successful build prints a `manifest` pin. Save the pin outside the package store, for example in your build record.
The command never selects a pin for you. To reuse unchanged packages, supply the pin of a trusted build:

```sh
python3 scripts/gihon_packages.py build --sdk "$sdk" --base "$pin" \
  --gihon "$gihon" --gihon-sha256 "$gihon_sha256" --output target/packages-2
```

The build also prints `diagnostics`: the action and reasons for each package, and the elapsed time of its producer in nanoseconds.
`producer_ns` is `null` for a reused package. Producers can run at the same time, so do not add their times.

Use `plan` with the same options, but without `--output`, to see the reasons and guidance without building.
To also name the changed files, save the input records of the original build with `--inventory FILE`. Then compare them:

```sh
python3 scripts/gihon_packages.py plan --sdk "$sdk" --base "$pin" --prior-inventory "$inventory" \
  --gihon "$gihon" --gihon-sha256 "$gihon_sha256"
```

A package is built again when its sources, producer command, SDK files or tools change.
Gihon identifies each tool by its program bytes and by the output of its version command. It checks the tools again after each producer.
A manifest contains only one digest of all tools for each package. Thus, `toolchain_changed` does not name the changed tool.
Tools that a declared program starts, and shared libraries, are not checked separately.
A new SDK commit changes `BUILD.json`, so all packages are built again.
Gihon runs each producer in a private tree with only the inputs that `PACKAGES` in `scripts/gihon_native_inputs.py` declares.
If a producer needs a new file or tool, declare it there. An undeclared file is missing in the private tree, but an undeclared tool is not detected.
The private tree is not a sandbox. Declared source files must be regular files, not symbolic links.
`plan` and `build` copy the SDK, JNA and npm archives to `target/gihon-native`, check the SDK copy, and delete the directory at the end.
In one checkout, only one of these commands runs at a time. Another command waits.
Producers do not receive your other environment settings, such as `SOURCE_DATE_EPOCH`.
Every build checks the exported packages again, including reused packages.
The commands also work from an extracted source archive without Git.

If a later step fails, recover the exact packages by their pin. Recovery needs no SDK or packaging tools:

```sh
python3 scripts/gihon_packages.py recover --manifest "$pin" \
  --gihon "$gihon" --gihon-sha256 "$gihon_sha256" --output target/recovered
```

Add `--product` to recover only some packages of the manifest, and repeat it for more. If the manifest contains fewer than seven packages, select them.
Recovery checks all selected packages before the output directory appears. If one package is damaged or missing, there is no output.
Pins and transfer files from revisions `cbcb27cf46088ef958f292f9e04c96358fc3f9e5` and `536b7e483066c9151abf696d7ee34277b5ae0afe` remain valid for recovery.
As a `--base`, such a pin builds each package again once, because isolated producers have another identity.
The store is `target/gihon`. Use `--store` to select another directory. Nothing removes old packages automatically.
The store also keeps one private tree for each checkout and package under `trees/`. Each tree contains a copy of the SDK library.
To save space when no build runs, delete `trees/`. Do not put your own files there.
If a stored file is damaged, the command stops and does not replace it.
To repair a damaged package, delete its file from `objects/` in the store, then build with the same `--base`.
If the manifest is damaged, build without `--base` into a new store.
A pin identifies exact bytes. It does not approve a release or replace the [release checks](#native-sdk-release-checks).

#### Continue a stopped build

A failed build prints no manifest pin, even if some packages were complete. Use checkpoints to keep the complete packages:

- `--jobs 4` lets four producers run at the same time.
- `--checkpoint-log FILE` writes a pin to a new file after each producer finishes.
- `--resume CHECKPOINT` continues a stopped build and runs only the unfinished producers.

```sh
python3 scripts/gihon_packages.py build --sdk "$sdk" --jobs 4 --checkpoint-log target/checkpoints.jsonl \
  --gihon "$gihon" --gihon-sha256 "$gihon_sha256" --output target/packages-3
```

If the build stops, read the log and choose the `digest` of its last line. The command never reads this log or chooses a checkpoint.
Use only a log that your own build wrote. Run the same command with `--resume "$checkpoint"`, a new log file, the same store and the same `--product` options.

A checkpoint pin is not a manifest pin. Its packages are complete, but this repository's package checks did not run on them.
`--base` and `recover` refuse a checkpoint pin. You cannot use `--resume` together with `--base`.
A resumed build stops if an input or tool of a finished package changed, or if a stored file is damaged.
When it succeeds, it checks all packages and prints a normal `manifest` pin.

#### Use Gihon in the seven-SDK check

By default, the [seven-SDK check](client-interfaces.md#check-all-seven-sdks) makes each client package in its own client check.
With the options below, Gihon makes the six packages other than C in one step, from the C SDK that the check has just built.
Each client check then validates, installs and tests its exact package. All proofs, replacement checks and baseline replays still run.

```sh
TE_SDK_GIHON="$gihon" TE_SDK_GIHON_SHA256="$gihon_sha256" TE_SDK_GIHON_STORE=target/gihon \
  bash scripts/check-native-sdks.sh
```

`TE_SDK_GIHON` requires the digest, the store and `TE_NODE_DEPENDENCIES`.
The check prints the `manifest` pin of the six packages. The other options are the same as in the commands above:

| Variable | Option |
|---|---|
| `TE_SDK_GIHON_BASE` | `--base` |
| `TE_SDK_GIHON_CHECKPOINT_LOG` | `--checkpoint-log` |
| `TE_SDK_GIHON_RESUME` | `--resume` |

For `TE_SDK_GIHON_RESUME`, use only a checkpoint of an earlier run of this check. Use the same store.
A resumed run needs the same C SDK. If its files changed, packaging stops. Then omit `TE_SDK_GIHON_RESUME`.
To test one supplied package without the complete check, add its absolute path as the fourth argument of that client's `check.sh`.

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
bash native-downloads/install-native-sdk.sh "$commit" "$archive" native-downloads/attestation.jsonl "$sdk"
"$sdk/bin/c-proof"
```

The installer verifies the `ci.yml` attestation, exact source commit, archive contents, full features, library digest and host glibc.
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

Run `bash scripts/check-native-platform.sh target/native-sdk-platform/result` on each native validation host.
The standard CI matrix runs C and installed Python checks on Linux ARM64 and Apple Silicon macOS.
Intel macOS is opt-in only. Set `intel_macos: true` for an additional native C and Python check.
Use `bash scripts/check-native-musl.sh` on x86-64 Linux with Docker and network access for the Alpine check.
The Linux seven-client job checks the C ABI, wrappers, upgrades, ownership and decoder behavior.
Automatic runs do not allocate Macs, Linux ARM64 or Alpine hosts.
Run **Native SDK validation** with `scope: full` for that matrix alone.
On the upstream repository, manual Apple Silicon jobs use Blacksmith by default. Forks use GitHub runners.
If Blacksmith has no capacity, select `apple_runner: github` before starting the manual check.
For an Apple Silicon SDK check alone, set `release_sha` to the full release commit.
Do not use a provider change to dismiss a failed test.
Inspect `runtime.json` for the linked dependencies and macOS deployment target. These jobs do not certify all seven SDKs on those hosts.
For Node packages, `scope: node-macos` checks Apple Silicon; `scope: node-macos-intel` checks Intel only.
The `node-platforms` scope checks Apple Silicon and three Linux hosts. It does not select Intel.

## Python wheels

The native release export includes the exact tested full-directory Python wheel from the same C library.
It does not rebuild the wheel during release handoff. See the [Python guide](python.md) for installation and usage.
Download the matching full-directory wheel from the same release. Verify its attestation against the trusted release commit before installation:

```sh
gh release download "v$version" --repo reyamira/terminal-engine \
  --pattern 'terminal_engine_bindings-*+directory-py3-none-linux_x86_64.whl*' --dir native-downloads
wheel=$(printf '%s\n' native-downloads/*+directory-py3-none-linux_x86_64.whl)
gh attestation verify "$wheel" --bundle native-downloads/attestation.jsonl \
  --repo reyamira/terminal-engine --source-digest "$commit" --source-ref refs/heads/main \
  --signer-workflow reyamira/terminal-engine/.github/workflows/ci.yml --deny-self-hosted-runners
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

Run `bash scripts/prepare-registry.sh --package-only` to assemble the registry
archives offline. Omit `--package-only` to build an independent consumer from
the local registry with the native inputs above. Neither command uploads crates.
The script rejects mixed workspace versions and non-exact local dependencies.
The rehearsal runs a real replay session from packaged crates. It checks device,
discovery, relay, tailnet, directory, blob transfer, history, GPU and interop APIs
together. The workspace feature matrix checks individual features separately.
It does not verify registry ownership or publish permissions.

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

During development, run the tests for the changed behavior and its callers.
**Terminal Engine CI** selects Linux checks from the changed paths on PRs and pushes to `main`.
Documentation-only changes need no compilation. A remote change runs the remote and binding contracts,
not every SDK installer. C and wrapper changes run all seven installed clients.
For rendering changes, the portable job compiles and links the Linux Vulkan consumers.
The run summary lists the selected checks.

The Linux x86_64 contract, SDK and Vulkan jobs share one optimized static Ghostty VT build.
On a cache miss, CI looks for the matching build in `ghcr.io/reyamira/terminal-engine-ci-vt`.
It verifies the archive's GitHub attestation from `ci.yml` on `main` before extraction.
It then checks the native inputs and file checksums. A failed verification stops the job.
If CI cannot find or access the package, it builds from pinned sources.

Only `main` saves the trusted VT cache and registry package.
Same-repository, nonfork PRs can also save source-built VT under a separate PR-only cache key.
Later runs of that PR try the trusted cache, signed registry package, PR cache, then pinned sources.
Native input and checksum checks still apply. Forks, `main` and release runs do not read the PR cache.
To seed the registry from an existing trusted cache, run `gh workflow run ci.yml --ref main -f mode=prebuild-vt`.
This signs and stores a CI dependency, not a release or an SDK.
GitHub creates new container packages as private. Review the notices and access settings before enabling public downloads.

Only upstream `main` saves browser compiler caches, with a separate key for each selected scope.
The browser job also restores pinned tools from the trusted release cache.
To prepare only the browser checks and caches, run `gh workflow run ci.yml --ref main -f mode=prebuild-browser`.
This runs both WASM modules and the host contracts. It does not create release archives or publish packages.

On a merge, CI reuses successful same-repository PR validation only for the same source tree and both parents.
Each affected check also needs an executed, successful job from that run or an earlier PR run with no relevant difference.
A skipped job is not enough.
CI repeats a check on `main` if its PR job used a cache that only the PR wrote.
Missing evidence, different parents or a changed tree require fresh checks.
This does not authorize publication or replace release checks. A new PR revision cancels its superseded run.

A new PR revision can also reuse single checks that passed in an earlier run of the same PR, even if that run failed elsewhere.
This covers each contract group, the source consumer, the Vulkan build and the complete SDK job.
CI compares the exact merge that the earlier job tested with the new merge, including changes from the base branch.
It reuses a check only if no difference can affect that check.
For reuse, any change to the engine sources or resources affects every check, including the SDKs.
A change to the CI rules reuses nothing.
Skipped or cancelled jobs prove nothing, and a newer failure on equivalent content blocks an older success.
CI considers the ten newest runs of the branch. The run summary links each reused result.
Forks and manual runs never reuse checks. A push reuses them only under the merge rule above.
To force fresh check results, use **Re-run all jobs**.

To populate the Linux Rust dependency caches without requesting macOS runners, use
`gh workflow run ci.yml --ref main -f mode=linux`. This runs the Linux PR checks, not ARM or Alpine.
Routine SDK checks can use installed Go 1.23 or later in the 1.x series and Swift 6.2 or later in the 6.x series.
Full and release checks use Go 1.24.0 and Swift 6.2. All three use Node.js 22 and Rust 1.96.0.
Routine installed Swift checks disable Swift optimization without reducing consumer, API parity or replay coverage.
Local, full and release checks retain optimized Swift builds.

Failed routine SDK gates can preserve successful clients' compiler outputs for three days.
Later runs or attempts of the same nonfork PR can restore them from an immutable Actions artifact.
CI validates the source workflow, PR identity, upload step, artifact identity and digest before extraction.
Content keys include the client sources, native inputs, toolchains and compiler settings.
Swift, Kotlin, Go and TypeScript can reuse compiler output across commits.
C, Python and C# reuse build output only when the same run and commit retries.
A new commit rebuilds those three clients because their build output records package provenance.
Each run builds fresh packages with the current source record and runs every proof and replay again.
A Swift-only fix can therefore reuse unchanged Go, Kotlin and TypeScript compiler outputs without accepting old check results.
Missing, expired, oversized, corrupt or mismatched data requires fresh compilation.
Green gates upload no additional compiler-cache artifact. Their existing independent-consumer baseline remains available.
Main, manual and release checks do not use this PR compiler cache.

### Local-first build and resume

Use the local path to build once, keep private validation records, and request hosted signing without a hosted rebuild.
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
The browser launcher downloads missing pinned Zig 0.17.1 and Ghostty source inputs.

The native launcher provisions its Ubuntu 24.04 tool image and download cache automatically.
To provision them before the release build, run:

```sh
bash scripts/local-native-container.sh --prepare
```

The native gate uses an isolated container and a 16 GiB memory limit by default.
During a local release, `TE_LOCAL_JOBS` defaults to half the detected CPUs, with a minimum of one and maximum of eight.
Set `TE_LOCAL_JOBS` to control the host checks and both build stages.
The native build runs at the same time as the host checks. The browser build starts after those checks pass.
After the registry checks, the contract checks overlap the source and Vulkan checks. Each side gets half of the host job limit.
Thus, at most two full job limits are active together. Zig compilation does not follow this Cargo limit.
Set `TE_LOCAL_NATIVE_CPUS` and `TE_LOCAL_NATIVE_MEMORY` to change the native limits separately.
Standalone provisioning uses two CPUs when neither CPU setting exists.
The browser build provisions Rust 1.96.0, Node.js 24.12.0, wasm-bindgen 0.2.130 and cargo-zigbuild 0.25.0 when needed.
It does not change the default Rust toolchain.
Native and browser builds keep separate persistent compilation caches.
The native cache also keeps an isolated mirror of the candidate source. Each run compares file contents and modes, then replaces only changed files.
Unchanged files keep their modification times, so Cargo can reuse earlier results. Commit times never set file times in the mirror.
Native compilation uses the fixed `SOURCE_DATE_EPOCH` value `315532800`. A new commit time alone does not cause recompilation.
Archive timestamps still use the candidate commit time, and `BUILD.json` still records the exact commit.
The native launcher repeats its download step only when dependency inputs, pinned source inputs or the launcher change.
A changed launcher or tool image starts a new native cache, so the next native build is a full build.
Browser host binaries target glibc 2.28. Native SDK binaries retain the Ubuntu 24.04 gate and their recorded glibc requirements.

Keep the accepted first and latest private baselines outside the checkout.
The default trusted index is `~/.local/state/terminal-engine/release-records/stable-baselines.json`.
Set `TE_STABLE_BASELINE_INDEX` to use another accepted index.
For `targets.linux-x86_64-glibc`, its `first` and `latest` records identify each archive, sidecar, SHA256, version and source commit.
Resolve relative archive and sidecar paths from the index directory.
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
- all behavior contract groups, with `scripts/check-behavior.sh`;
- the independent source consumer, with `scripts/check-source-consumer.sh`;
- the Vulkan compile and link check, with `scripts/check-gpu-portability.sh`;
- the full Linux seven-client gate, with lifecycle and decoder checks;
- the browser packages.

The contract, source and Vulkan checks use the hosted commands with Rust 1.96.0. The driver installs that toolchain if it is missing.
These three checks run on your host, not in an Ubuntu 24.04 image. They build Ghostty VT from the pinned source.
The command keeps the exact tested native and browser packages. It does not publish, upload or dispatch a workflow.
It does not check ARM Linux, Alpine, macOS or physical GPU hardware.

Rerun the same command after an interruption.
An interruption or a failed host check stops the unfinished builds, including the native container.
If the interruption occurs while Docker creates the container, a container that never started can remain. The next run with the same output removes it.
A build that finished before the interruption keeps its checkpoint. The driver does not record it as complete until the host checks pass.
Each host check that passed is also kept for the same commit, tools and inputs.
The driver validates completed stages and their files before reuse, then runs only incomplete producers.
After a producer succeeds, the driver records its exact output digests before host validation.
If host validation fails, the same command retries validation without rebuilding that producer.
This checkpoint does not approve the output. Reuse still requires full source, baseline and artifact validation.
Missing, stale or damaged checkpoints cannot establish producer success.
Changed or damaged completed output fails validation. Do not edit a receipt to make it pass.
The `receipt` command revalidates source and artifact identities without rebuilding.
Keep `private/`, retained baselines and receipts out of public release files.

#### Optional portable native package recovery

The public local release path does not require Gihon.
For private package recovery, explicitly provide a trusted Gihon binary.
Use the Gihon revision that the [SDK package section](#reuse-local-sdk-packages-with-gihon) supports.
Build a Linux x86_64 binary that runs in the Ubuntu 24.04 native image.
Read its SHA-256 from your own trusted build record.
The launcher does not download or install Gihon.

For a first private build, set these variables before the normal local release command:

```sh
export TE_SDK_GIHON=/absolute/path/to/trusted/gihon
export TE_SDK_GIHON_SHA256=the_sha256_from_your_trusted_build_record
python3 scripts/release.py local "$baseline" --commit "$commit" --output "$candidate"
```

The launcher snapshots the verified binary under `private/gihon/`.
Inside the isolated container, it verifies the copied bytes again and checks that the binary runs and can track tools.
It prepares Node build dependency archives offline from the existing warmed npm cache.
This includes transitive dependencies. Missing cached dependencies stop recovery; no network fallback applies.
The existing native preparation command warms that cache.
Private recovery does not change the native tool-image or download-cache keys.

After package validation, the gate writes `private/gihon/packages.gihon`.
It prints an export record with `manifest`, `transfer` and package hashes in `private/gate.log`.
The export contains the six wrapper packages, not the C SDK or compiled compatibility clients.
It can exist even if a later client check fails. It is not release approval.
After the gate succeeds, the launcher removes its working store.
The private export, binary, request and checkpoint log remain under the receipt's normal file checks.

For recovery, obtain the `transfer` pin from your trusted producer record through a separate trusted channel.
Do not use the archive's SHA-256 or a pin supplied only with an untrusted archive.
Copy the private transfer outside the candidate output before retrying a failed native stage.
The local driver removes incomplete stage output on retry.
Then provide both the transfer and its trusted pin:

```sh
export TE_SDK_GIHON_TRANSFER=/absolute/path/to/private/packages.gihon
export TE_SDK_GIHON_TRANSFER_PIN=the_transfer_pin_from_your_trusted_producer_record
python3 scripts/release.py local "$baseline" --commit "$commit" --output "$candidate"
```

The launcher copies the transfer into the private mount and imports it into a new isolated store.
It does not mount the host store or pass host paths into the container.
The gate then plans a normal build against the current SDK, source inputs and exact tool identities.
It rebuilds changed products and reports them as `built`; it never silently accepts mismatched packages.
Every recovered package must pass validation against the current SDK build record.
A different host or tool image can therefore require fresh packaging.
A corrupt transfer or wrong pin stops the gate instead of falling back.

The normal ABI, compatibility-library, installed-client, stress and first/latest baseline checks still run.
Decoder checks, exact package export, receipt validation, approval and signing requirements remain unchanged.
Transfers contain private build evidence. Never add them to public release files or accepted baseline records.
The local path accepts only the binary, binary hash, transfer and transfer pin settings above.
It owns its store, checkpoint log and export paths; standalone gate settings are not forwarded.
Unset the four variables to return to the public default.

For standalone SDK gates, also set `TE_SDK_GIHON_STORE` and `TE_NODE_DEPENDENCIES`.
Use `TE_SDK_GIHON_TRANSFER` and `TE_SDK_GIHON_TRANSFER_PIN` for the same receive-then-build path.
They cannot be combined with `TE_SDK_GIHON_BASE` or `TE_SDK_GIHON_RESUME`.
Set `TE_SDK_GIHON_EXPORT` to a new private file to retain a portable six-wrapper transfer.
To export an existing trusted gate manifest without rebuilding:

```sh
python3 scripts/gihon_packages.py export \
  --gihon "$TE_SDK_GIHON" --gihon-sha256 "$TE_SDK_GIHON_SHA256" \
  --store "$TE_SDK_GIHON_STORE" --manifest "$manifest_pin" \
  --wrappers --output /absolute/path/to/new-private-transfer.gihon
```

Record the printed `transfer` pin separately.
For a selected subset, that pin can differ from the original manifest pin.
Use `--product NAME` instead of `--wrappers` to select individual packages.
An immutable transfer is not a checkpoint; receive it, then use its pin with `build --base`, never `--resume`.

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

Third-party runner charges may apply. No local command starts this run for you.
You can start it while the local build runs.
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

For signing, the exact candidate commit must be on `main`.
Use an authenticated GitHub CLI session with access to draft releases and workflow dispatch.
The repository owner must set `LOCAL_RELEASE_APPROVER` to the approved GitHub login before signing.
The signing workflow refuses an unset or different approver.
After reviewing the candidate and public bundle, explicitly stage the bundle:

```sh
python3 scripts/release.py handoff stage "$candidate"
```

This uploads to the separate draft `local-signing/<full commit>`, visible to repository collaborators.
It does not publish a versioned release. Never publish this transit draft.
Use the printed asset ID, the independently reviewed bundle SHA256 and the platform run ID for the manual dispatch:

```sh
gh workflow run sign-local.yml --ref main \
  -f commit="$commit" -f asset_id="$asset_id" -f bundle_sha256="$bundle_sha256" \
  -f platform_run="$platform_run" -f approve=true
```

The workflow requires its source commit to match the candidate.
Its first job reads the draft and checks the approved SHA256. GitHub shows drafts only to a token with write access.
Thus, only this job has `contents: write`. It does not check out the repository or run repository or package code.
The verification and signing jobs receive the bytes as an Actions artifact and cannot write repository contents.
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

The fetch checks the run, provenance, signatures and exact bundle bytes without rebuilding.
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
These local-origin packages need explicit trust approval. The hosted `ci.yml` verification examples above do not accept them.
For the C SDK, use the installer opt-in only after the signed fetch succeeds:

```sh
archive=$(printf '%s\n' target/signed-local-release/native/terminal-engine-c-*-directory.tar.gz)
bash scripts/install-native-sdk.sh --allow-local-origin "$commit" "$archive" \
  target/signed-local-release/attestation.jsonl "$PWD/terminal-engine-sdk"
```

### Local cleanup

After a verified fetch, explicitly delete only the signing transit draft:

```sh
python3 scripts/release.py handoff cleanup "$candidate"
```

Cleanup revalidates the signed output before deleting the matching draft. It leaves public releases and tags unchanged.
Keep private baselines, trusted hashes and accepted release records in offline storage.
The native cache defaults to `${XDG_CACHE_HOME:-$HOME/.cache}/terminal-engine/local-native/<tool-file-sha256>`.
Its matching image is `terminal-engine-local-native:<tool-file-sha256>`.
Set `TE_LOCAL_NATIVE_CACHE_ROOT` to change the cache parent. The provision command prints the exact cache path and image tag.
To recover disk space, remove only the selected cache version and matching image after preserving release records.
When no browser build runs, its separate caches can also be removed:
`target/local-browser-tools`, `target/local-browser-tool-build`, `target/local-browser-rust1.96.0-glibc2.28` and `target/local-browser-zig-cache`.
The pinned wasm-bindgen installation is `target/wasm-bindgen-0.2.130`. Keep it for reuse, or remove it to force reinstallation.
There is no automatic cleanup of local candidate output.

### Hosted release validation and export

For a hosted build, run **Terminal Engine CI** on the exact committed candidate.
For `1.7.0`, the first stable native release, use:

```sh
gh workflow run ci.yml --ref main -f mode=release -f native_bootstrap=true
```

For a preview candidate, omit `-f native_bootstrap=true`.
The workflow rejects bootstrap when GitHub already contains a stable native release archive.
For every later stable native release, supply the trusted first and latest private artifact IDs and archive digests:

```sh
gh workflow run ci.yml --ref main -f mode=release \
  -f native_baseline_first_id="$first_id" -f native_baseline_first_sha256="$first_sha256" \
  -f native_baseline_latest_id="$latest_id" -f native_baseline_latest_sha256="$latest_sha256"
```

Read these digests from the private release record, not from freshly downloaded candidates.
Retain the first baseline permanently. Update the latest baseline only after accepting a successful stable release.
Actions artifacts expire. Keep offline copies and their digests before expiration.
When Actions copies expire, restore the retained archives to private HTTPS storage.
Set repository secrets `NATIVE_BASELINE_FIRST_URL` and `NATIVE_BASELINE_LATEST_URL` to their direct download URLs.
Signed URLs can grant temporary read access. Do not put signed URLs in workflow inputs or release files.
Omit the corresponding artifact ID inputs, but keep the explicit trusted SHA256 inputs.
The trusted main release job downloads each archive and checks its digest before extraction.
It does not create storage, upload baselines or expose these secrets to PRs or nonrelease jobs.
These optional secrets are not needed for the first stable release or unexpired Actions artifacts.
For local release checks, use `TE_SDK_BASELINE_FIRST` and `TE_SDK_BASELINE_LATEST` with the retained archives and their `.sha256` files.
Set `TE_SDK_REQUIRE_BASELINES=1` when running `bash scripts/check-native-sdks.sh`.

`release` runs all contract groups, the independent source consumer, all native SDK platforms,
Vulkan and Metal compilation, and the browser package build. It does not publish.
Use `mode=full` for the same validation without building distribution archives for the browser.
A `full` run checks the WASM modules and the browser host directly instead.
Use **Portable GPU backends** separately for Windows DX12 or the trusted default-branch physical Metal check.
Compilation alone does not verify hardware.

#### Recover a failed release run

Use **Re-run failed jobs** in the same run. GitHub keeps the successful jobs and their artifacts from earlier attempts.
A failed platform, GPU or contract job repeats without a new SDK build.
If only signing failed, only the signing job repeats. It signs the same tested package.
Before signing, CI requires a successful latest result from each required job. A skipped or missing job blocks signing.
CI then selects the package by the artifact ID that the successful SDK job uploaded.

Artifact names end with the attempt that uploaded them, so the package and its attestation can have different numbers.
The export commands below select the correct attempts. Do not select artifacts by the newest name.
A new attempt keeps the earlier packages and attestations. **Re-run all jobs** builds and signs new packages.
GitHub permits reruns for 30 days, and the packages expire after 30 days. After that, start a new release run.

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
python3 scripts/release.py prepare 2.0.0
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
then runs `bash scripts/prepare-registry.sh --dry-run` once. Rerun the same
command to resume after a failure. Neither `prepare` nor `check` uploads crates.
Use a Linux native-offscreen build host with the pinned native inputs above.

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
Only the explicit `publish` command uploads crates. It requires registry
credentials and the candidate and baseline versions, in that order:

```sh
python3 scripts/release.py publish 2.0.0 1.7.0
```

To check published archive checksums and source revision without uploading,
run `python3 scripts/release.py verify 2.0.0` from the released revision.
After an interrupted upload, rerun `publish` to check which archives reached
crates.io. If any are still missing, confirm their absence before adding
`--resume`. The driver rejects any conflicting archive or source revision.
