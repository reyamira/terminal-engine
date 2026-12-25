#!/usr/bin/env bash
set -euo pipefail
binding_root=$(cd -P "$(dirname "$0")" && pwd)
usage() {
    cat <<'HELP'
Usage: package-python.sh [OPTIONS] [GENERATOR_OPTIONS...]
Build a Linux x86-64 wheel, check it in a temporary environment and print the wheel directory.
Generator options are --remote, --device, --directory, --features, --profile, --out-dir and
--library. See generate-bindings.sh.
  --library FILE         Package the library of an extracted C SDK instead of a new build.
                         The wheel then has the build record and notices of that SDK.
  --wheel-dir DIR        Write the wheel to DIR (default: OUT_DIR/wheels).
  --skip-verification    Only build the wheel. python/verify-wheel.py can check it later.
  --remote-proof FILE    Also run remote contracts. FILE is the remote_python example of
                         terminal-engine-bindings, built with the remote feature.
  --device-proof FILE    Also run device contracts. FILE is terminal-engine-device, built with
                         the device or directory feature to match the wheel.
Requires Python 3.11+ with build, setuptools>=77, wheel>=0.45, packaging and venv.
PYTHON selects the interpreter. No Python package is downloaded.
Wheel versions end in +local, +remote, +device or +directory for the features of the library.
These variants replace each other. Use a separate --out-dir for each one.
The platform tag is linux_x86_64. _build.json records the minimum glibc version.
SOURCE_DATE_EPOCH sets the timestamps in the wheel. The default is 1980-01-01.
HELP
}
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-315532800}
export LC_ALL=C TZ=UTC PYTHONHASHSEED=0
umask 022
python=${PYTHON:-python3}
generator_options=() verification_options=() package_options=()
wheel_dir='' verify=1
while (($#)); do
    case $1 in
        --help|-h) usage; exit 0 ;;
        --remote-proof|--device-proof) verification_options+=("$1" "${2:?missing executable}"); shift 2 ;;
        --library) package_options+=(--from "${2:?missing library}"); generator_options+=("$1" "$2"); shift 2 ;;
        --profile) package_options+=(--profile "${2:?missing profile}"); generator_options+=("$1" "$2"); shift 2 ;;
        --wheel-dir) wheel_dir=${2:?missing wheel directory}; shift 2 ;;
        --skip-verification) verify=0; shift ;;
        *) generator_options+=("$1"); shift ;;
    esac
done
"$python" -c 'import build, packaging, setuptools, wheel' >/dev/null
output=$("$binding_root/generate-bindings.sh" "${generator_options[@]}" python)
package=$output/python-package
"$python" "$binding_root/python/prepare-package.py" "$output/python" "$package" "${package_options[@]}" >&2
wheels=${wheel_dir:-$output/wheels}
"$python" -m build --wheel --no-isolation --outdir "$wheels" "$package" >&2
if ((verify)); then
    version=$("$python" -c 'import json, sys; print(json.load(open(sys.argv[1]))["version"])' \
        "$package/terminal_engine_bindings/_build.json")
    "$python" "$binding_root/python/verify-wheel.py" \
        "$wheels/terminal_engine_bindings-$version-py3-none-linux_x86_64.whl" "${verification_options[@]}" >&2
fi
printf '%s\n' "$wheels"
