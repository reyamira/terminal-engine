#!/usr/bin/env bash
set -euo pipefail
binding_root="$(cd -P "$(dirname "$0")" && pwd)"
if [[ "${1:-}" == --help || "${1:-}" == -h ]]; then
    cat <<'HELP'
Usage: package-python.sh [VERIFICATION_OPTIONS] [GENERATOR_OPTIONS...]
Generate bindings, build a platform wheel, and verify its installed native API
in a temporary environment without build tools outside the checkout. No publishing occurs.
Generator options include --remote, --device, --directory, --features, --profile,
--out-dir, and --library. Requires Python 3.11+, build, setuptools>=77, wheel>=0.45,
venv with ensurepip, and packaging. Use PYTHON to select a build environment.
--remote-proof runs the real direct-host remote_python fixture with the installed
remote wheel. Pass its release executable, built with the remote feature.
--device-proof runs installed device contracts against real local CLI processes.
Pass terminal-engine-device built with device or directory to match the wheel.
--skip-verification only builds the wheel. Use it when another step installs and checks
the same wheel with python/verify-wheel.py.
No tool is downloaded. Builds use --no-isolation; verification uses --no-index.
The package directory supports `python -m pip install --no-build-isolation PATH`.
Wheels embed the library, not a checkout-relative symlink.
Wheel versions include +local, +remote, +device, or +directory, derived from the
actual generated API. Variants replace each other; Python extras cannot enable
native features. Use separate --out-dir directories for distinct variants.
--wheel-dir selects another directory for the wheel (default: OUT_DIR/wheels).
SOURCE_DATE_EPOCH defaults to the ZIP epoch for stable archive timestamps.
Distributed wheels support Linux x86_64 glibc only. Other native hosts can build
source verification wheels. Host tags do not claim manylinux or musllinux compatibility.
Reproducibility requires the same Rust/Python toolchains, native dependencies,
build profile, features, and shared library. Set SOURCE_DATE_EPOCH as needed.
The wheel includes native notices and SDK schema. It has a .sha256 file.
Read notices/REDISTRIBUTION.txt in its license directory before redistribution.
With --library, only a library inside an extracted native SDK keeps its source record.
SDK input SHA256SUMS, schema, native identity and library digest must match.
Host tags do not certify system-library compatibility or a complete license review.
HELP
    exit 0
fi
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-315532800}"
export LC_ALL=C TZ=UTC PYTHONHASHSEED=0
umask 022
python="${PYTHON:-python3}"
command -v "$python" >/dev/null || { echo 'Missing Python interpreter.' >&2; exit 2; }
"$python" -c 'import build, setuptools, wheel' >/dev/null
"$python" -c 'import os; epoch = int(os.environ["SOURCE_DATE_EPOCH"]); assert 315532800 <= epoch <= 4354819198, "SOURCE_DATE_EPOCH must fit ZIP timestamps (1980 through 2107)"'
generator_options=()
verification_options=()
package_options=()
wheel_dir=''
verify=1
while (($#)); do
    if [[ "$1" == --remote-proof || "$1" == --device-proof ]]; then
        (($# >= 2)) || { echo "Missing $1 executable." >&2; exit 2; }
        fixture="$2"
        [[ "$fixture" == /* ]] || fixture="$PWD/$fixture"
        verification_options+=("$1" "$fixture")
        shift 2
    elif [[ "$1" == --library || "$1" == --profile ]]; then
        (($# >= 2)) || { echo "Missing $1 value." >&2; exit 2; }
        if [[ "$1" == --library ]]; then package_options+=(--from "$2"); else package_options+=(--profile "$2"); fi
        generator_options+=("$1" "$2")
        shift 2
    elif [[ "$1" == --skip-verification ]]; then
        verify=0
        shift
    elif [[ "$1" == --wheel-dir ]]; then
        wheel_dir="${2:?missing wheel directory}"
        shift 2
    else
        generator_options+=("$1")
        shift
    fi
done
output="$("$binding_root/generate-bindings.sh" python ${generator_options[@]+"${generator_options[@]}"})"
package="$output/python-package"
"$python" "$binding_root/python/prepare-package.py" "$output/python" "$package" \
    ${package_options[@]+"${package_options[@]}"} >&2
wheels="${wheel_dir:-$output/wheels}"
"$python" -m build --wheel --no-isolation --outdir "$wheels" "$package" >&2
wheel="$("$python" -c '
import json, pathlib, sys
package, wheels = map(pathlib.Path, sys.argv[1:])
version = json.loads((package / "terminal_engine_bindings/_build.json").read_text())["version"]
found = list(wheels.glob(f"terminal_engine_bindings-{version}-py3-none-*.whl"))
if len(found) != 1:
    raise SystemExit("Expected one wheel for this version and feature set; use a clean output directory")
print(found[0])
' "$package" "$wheels")"
if ((verify)); then
    "$python" "$binding_root/python/verify-wheel.py" "$wheel" ${verification_options[@]+"${verification_options[@]}"} >&2
fi
"$python" "$binding_root/../../scripts/native_package.py" checksum "$wheel"
printf '%s\n' "$wheels"
