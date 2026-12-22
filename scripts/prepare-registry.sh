#!/usr/bin/env bash
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
usage() {
  printf '%s\n' 'Usage: scripts/prepare-registry.sh [--package-only | --dry-run] [OUTPUT_DIRECTORY]' \
    'Packages publishable workspace crates offline, in Cargo dependency order.' \
    'Creates a local registry and checks an independent registry-only consumer.' \
    '--package-only skips the consumer and needs no native inputs.' \
    '--dry-run runs the consumer and checks publication with read-only registry access, without uploading or rebuilding.' \
    'The consumer needs pinned Zig, GHOSTTY_SOURCE_ARCHIVE and GHOSTTY_ZIG_SYSTEM_DIR.' \
    'Packaging and consumer checks stay offline. No credentials are needed.'
}
consumer=true
dry_run=false
output=$root/target/registry
output_set=false
while (($#)); do
  case "$1" in
    --package-only) consumer=false ;;
    --dry-run) dry_run=true ;;
    -h|--help) usage; exit 0 ;;
    -*) usage >&2; exit 2 ;;
    *)
      [[ $output_set == false ]] || { usage >&2; exit 2; }
      output=$1
      output_set=true
      ;;
  esac
  shift
done
[[ $consumer == true || $dry_run == false ]] || { printf '%s\n' '--package-only and --dry-run cannot be combined.' >&2; exit 2; }
mkdir -p -- "$output"
output=$(cd -- "$output" && pwd)
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$root/target/graphics"}
mkdir -p -- "$CARGO_TARGET_DIR"
CARGO_TARGET_DIR=$(cd -- "$CARGO_TARGET_DIR" && pwd)
export CARGO_TARGET_DIR
# An offline Cargo command cannot invoke a credential provider or fetch Rust inputs.
export CARGO_NET_OFFLINE=true
cd "$root"
if [[ $consumer == true ]]; then
  : "${GHOSTTY_SOURCE_ARCHIVE:?Set GHOSTTY_SOURCE_ARCHIVE to the pinned archive}"
  : "${GHOSTTY_ZIG_SYSTEM_DIR:?Set GHOSTTY_ZIG_SYSTEM_DIR to the populated Zig package store}"
  [[ -z ${GHOSTTY_SOURCE_DIR:-} ]] || { printf 'Unset GHOSTTY_SOURCE_DIR for the archive check.\n' >&2; exit 2; }
  GHOSTTY_SOURCE_ARCHIVE=$(realpath -- "$GHOSTTY_SOURCE_ARCHIVE")
  GHOSTTY_ZIG_SYSTEM_DIR=$(realpath -- "$GHOSTTY_ZIG_SYSTEM_DIR")
  export GHOSTTY_SOURCE_ARCHIVE GHOSTTY_ZIG_SYSTEM_DIR
  [[ -f $GHOSTTY_SOURCE_ARCHIVE && -d $GHOSTTY_ZIG_SYSTEM_DIR ]] || { printf 'Native inputs do not exist.\n' >&2; exit 2; }
  pins=crates/native/libghostty-vt-sys/native/inputs.rs
  expected=$(sed -n 's/^pub const ARCHIVE_SHA256: &str = "\([^"]*\)";.*/\1/p' "$pins")
  actual=$(sha256sum "$GHOSTTY_SOURCE_ARCHIVE")
  [[ -n $expected && ${actual%% *} == "$expected" ]] || { printf 'Ghostty archive checksum mismatch.\n' >&2; exit 2; }
  expected=$(sed -n 's/^pub const ZIG_VERSION: &str = "\([^"]*\)";.*/\1/p' "$pins")
  [[ $("${ZIG:-zig}" version) == "$expected" ]] || { printf 'Select pinned Zig %s with ZIG.\n' "$expected" >&2; exit 2; }
  # Reuse Zig's content-addressed compiler cache, not native build outputs.
  source scripts/native-build-env.sh
  te_native_build_env "$root"
fi
cargo metadata --offline --locked --no-deps --format-version 1 > "$output/workspace.json"
mapfile -t packages < <(python3 - "$output/workspace.json" <<'PY'
import json, sys
sys.dont_write_bytecode = True
sys.path.insert(0, 'scripts')
from release_versions import parse_version
metadata = json.load(open(sys.argv[1]))
members = [p for p in metadata['packages'] if p['id'] in metadata['workspace_members']]
versions = {p['version'] for p in members}
if len(versions) != 1:
    raise SystemExit('Workspace packages must share one release version')
version = versions.pop()
parse_version(version)
names = {p['name'] for p in members}
for package in members:
    for dep in package['dependencies']:
        if dep.get('path') and (dep['name'] not in names or dep['req'] != '=' + version):
            raise SystemExit(f"{package['name']}: local dependency must be a workspace sibling pinned to ={version}: {dep['name']}")
for package in members:
    if package['publish'] != []:
        print(package['name'])
PY
)
((${#packages[@]})) || { printf 'No publishable packages.\n' >&2; exit 1; }
args=()
for package in "${packages[@]}"; do args+=(-p "$package"); done
# Cargo's multi-package staging registry resolves unpublished sibling versions.
# Verification below uses the resulting archives, not the working tree.
cargo package --offline --locked --allow-dirty --no-verify "${args[@]}"
python3 - "$output" "$CARGO_TARGET_DIR/package" <<'PY'
import hashlib, json, pathlib, shutil, sys
out, packaged = map(pathlib.Path, sys.argv[1:])
metadata = json.loads((out / 'workspace.json').read_text())
packages = [p for p in metadata['packages'] if p['id'] in metadata['workspace_members'] and p['publish'] != []]
names = {p['name'] for p in packages}
generated = packaged / 'tmp-registry' / 'index'
if not generated.is_dir():
    raise SystemExit('Unsupported Cargo package layout: expected target/package/tmp-registry/index')
# Registry versions are immutable. Changed archives need a new source identity.
artifacts = []
generation = hashlib.sha256()
for package in packages:
    name, version = package['name'], package['version']
    if not all(package.get(field) for field in ('description', 'repository', 'license', 'rust_version')):
        raise SystemExit(f'{name}: missing release metadata')
    for dep in package['dependencies']:
        if dep.get('path') and dep['kind'] != 'dev':
            if dep['name'] not in names or dep['req'] != '=' + version:
                raise SystemExit(f"{name}: expected a publishable sibling pinned to ={version}: {dep['name']}")
    filename = f'{name}-{version}.crate'
    archive = packaged / filename
    digest = hashlib.sha256()
    with archive.open('rb') as source:
        for block in iter(lambda: source.read(64 * 1024), b''):
            digest.update(block)
    checksum = digest.hexdigest()
    records = list(generated.rglob(name))
    if len(records) != 1:
        raise SystemExit(f'Unsupported Cargo registry layout: expected one index record for {name}')
    try:
        entry = json.loads(records[0].read_text())
        if (entry['name'] != name or entry['vers'] != version or entry['cksum'] != checksum
                or entry.get('v', 1) not in (1, 2) or not isinstance(entry['deps'], list)
                or not isinstance(entry['features'], dict) or entry.get('links') != package.get('links')):
            raise ValueError('index metadata does not match the packaged crate')
        for dep in entry['deps']:
            actual = dep.get('package') or dep['name']
            dep['registry'] = None if actual in names else dep.get('registry') or 'https://github.com/rust-lang/crates.io-index'
    except (OSError, ValueError, KeyError, TypeError) as error:
        raise SystemExit(f'Unsupported Cargo registry format for {name}: {error}') from error
    record = json.dumps(entry) + '\n'
    artifacts.append((archive, filename, checksum, records[0].relative_to(generated), record))
    generation.update(record.encode())
registry = out / 'local-registry' / generation.hexdigest()[:16]
registry.mkdir(parents=True, exist_ok=True)
index = registry / 'index'
index.mkdir(exist_ok=True)
(index / 'config.json').write_text(json.dumps({'dl': '', 'api': None}))
checksums = []
for archive, filename, checksum, relative, record in artifacts:
    shutil.copyfile(archive, registry / filename)
    checksums.append(f'{checksum}  {registry.relative_to(out)}/{filename}\n')
    path = index / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(record)
(out / 'SHA256SUMS').write_text(''.join(checksums))
# A source replacement supplies this registry without a network service or Git index.
uri = (index.resolve()).as_uri()
config = out / 'consumer' / '.cargo'
config.mkdir(parents=True, exist_ok=True)
(config / 'config.toml').write_text(f'''[registries.prepared]
index = {json.dumps(uri)}
[source.prepared]
registry = {json.dumps(uri)}
replace-with = "prepared-archives"
[source.prepared-archives]
local-registry = {json.dumps(str(registry.resolve()))}
[net]
offline = true
''')
versions = {p['name']: p['version'] for p in packages}
consumer = out / 'consumer'
(consumer / 'src').mkdir(exist_ok=True)
(consumer / 'Cargo.toml').write_text(f'''[package]
name = "terminal-engine-registry-consumer"
version = "0.0.0"
edition = "2024"
publish = false
[workspace]
[dependencies]
terminal-engine = {{ version = "={versions['terminal-engine']}", registry = "prepared", default-features = false, features = ["automation", "schema", "document"] }}
terminal-engine-operations = {{ version = "={versions['terminal-engine-operations']}", registry = "prepared", default-features = false }}
terminal-engine-remote = {{ version = "={versions['terminal-engine-remote']}", registry = "prepared", default-features = false }}
[features]
registry-device = ["terminal-engine-remote/device"]
registry-discovery = ["registry-device", "terminal-engine-remote/discovery"]
registry-relay = ["registry-device", "terminal-engine-remote/relay-server"]
registry-tailnet = ["registry-device", "terminal-engine-remote/tailnet"]
registry-directory = ["registry-device", "terminal-engine-remote/directory"]
registry-blobs = ["terminal-engine-remote/blobs"]
registry-history = ["terminal-engine-remote/history-store"]
registry-delivery = ["terminal-engine-remote/delivery-store"]
registry-all = ["terminal-engine/render-gpu", "terminal-engine/vulkan-interop", "terminal-engine/winit", "terminal-engine-remote/driver", "registry-directory", "registry-blobs", "registry-history", "registry-delivery"]
''')
(consumer / 'src' / 'main.rs').write_text('''use terminal_engine::{ReadFormat, ReadScope, Session, SessionOptions};
use terminal_engine_operations::{Permissions, TerminalOperations};
fn main() -> terminal_engine::Result<()> {
    // Compile app-facing calls without contacting a device or consuming private data.
    #[cfg(feature = "registry-device")]
    let _ = device_api;
    #[cfg(feature = "registry-discovery")]
    let _ = terminal_engine_remote::device::discovery::Discovery::default().mdns;
    #[cfg(feature = "registry-relay")]
    let _ = terminal_engine_remote::device::relay::Config::spawn;
    #[cfg(feature = "registry-tailnet")]
    let _ = terminal_engine_remote::device::tailnet::Tailnet::peers;
    #[cfg(feature = "registry-directory")]
    let _ = directory_api;
    #[cfg(feature = "registry-blobs")]
    let _ = blobs_api;
    #[cfg(feature = "registry-delivery")]
    let _ = terminal_engine_remote::Host::with_delivery;
    let mut scheduler = terminal_engine::Scheduler::default();
    let (_host, mut owner) = terminal_engine_remote::Host::embedded(&scheduler);
    owner.pump(&mut scheduler).expect("service existing scheduler");
    let _local = terminal_engine_remote::target::Target::local(
        std::sync::Arc::new(_host), terminal_engine_remote::Access::READ_ONLY,
    );
    let _operations = TerminalOperations::new(Permissions::read_only());
    let mut session = Session::replay(SessionOptions::default())?;
    session.start_document(Default::default())?;
    session.set_semantic_timeline_capacity(16);
    session.feed(b"\\x1b]133;C\\x07registry-ready\\x1b]133;D;0\\x07")?;
    assert_eq!(session.diagnostics().shell_phase, Some(terminal_engine::ShellPhase::CommandEnd));
    assert!(session.semantic_timeline(0).entries.iter().any(|entry|
        entry.command.as_ref().is_some_and(|command| command.completion_observed)));
    let history = session.document().unwrap();
    let hit = history.search("registry-ready").next().unwrap();
    assert_eq!(history.resolve(hit.reference), Some("registry-ready"));
    drop(history);
    assert!(session.read(ReadScope::Viewport, ReadFormat::Plain)?.contains("registry-ready"));
    Ok(())
}

#[cfg(feature = "registry-device")]
async fn device_api(
    client: &std::sync::Arc<terminal_engine_remote::device::DeviceClient>,
    host: terminal_engine_remote::EndpointId,
    session: terminal_engine_remote::SessionId,
    replica: &mut terminal_engine_remote::Replica,
    event: terminal_engine_remote::KeyInput,
) -> terminal_engine_remote::Result<()> {
    let _: std::collections::HashMap<terminal_engine_remote::EndpointId, String> = client.hosts().await?;
    let _: Vec<terminal_engine_remote::SessionId> = client.sessions(host).await?;
    let source = terminal_engine_remote::target::Target::device(client.clone(), host);
    let mut target = source.attach(session).await?;
    let _refresh = target.observe().await?;
    target.close().await?;
    client.sync(host, session, replica).await?;
    client.watch(host, session, replica).await?;
    client.claim(host, session).await?;
    let id = terminal_engine_remote::Uuid::new_v4();
    let _: terminal_engine_remote::InputStatus = client.input(host, session, id, b"app-input".to_vec()).await?;
    let _: terminal_engine_remote::InputStatus = client.receipt(host, session, id).await?;
    let _: terminal_engine_remote::InputStatus =
        client.key(host, session, terminal_engine_remote::Uuid::new_v4(), event).await?;
    client.resize(host, session, 80, 24).await?;
    client.release(host, session).await
}

#[cfg(feature = "registry-directory")]
async fn directory_api(
    client: &terminal_engine_remote::device::DeviceClient,
    host: terminal_engine_remote::EndpointId,
) -> terminal_engine_remote::Result<terminal_engine_remote::device::DirectoryEntry> {
    let entry: terminal_engine_remote::device::DirectoryEntry = client.directory(host).await?;
    client.watch_directory(&entry).await
}

#[cfg(feature = "registry-blobs")]
async fn blobs_api(
    client: &terminal_engine_remote::Client,
    file: &mut std::fs::File,
) -> terminal_engine_remote::Result<()> {
    let manifest: terminal_engine_remote::artifact::Manifest =
        client.artifact_export(terminal_engine_remote::artifact::Kind::Checkpoint).await?;
    client.download_artifact_blobs(&manifest, file).await
}
''')
# Seed dependency versions; Cargo adjusts only source identities and the consumer entry.
shutil.copyfile('Cargo.lock', consumer / 'Cargo.lock')
PY
if [[ $consumer == true ]]; then
  cd "$output/consumer"
  cargo metadata --offline --all-features --format-version 1 > "$output/consumer-metadata.json"
  cargo run --offline --locked --release
  cargo check --offline --locked --release --all-features
fi
if [[ $dry_run == true ]]; then
  cd "$root"
  CARGO_NET_OFFLINE=false cargo publish --dry-run --locked --allow-dirty --no-verify "${args[@]}"
fi
printf 'Prepared local registry: %s\n' "$output"
printf 'Archive checksums: %s/SHA256SUMS\n' "$output"
