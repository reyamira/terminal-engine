#!/usr/bin/env bash
set -euo pipefail
binding_root="$(cd -P "$(dirname "$0")" && pwd)"
if [[ "${1:-}" == --help || "${1:-}" == -h ]]; then
    cat <<'HELP'
Usage: package-python.sh [GENERATOR_OPTIONS...]
Generate bindings, prepare a local Python package, and build a platform wheel.
Options match generate-bindings.sh, including --device, --directory, --profile,
--out-dir, and --library. Requires Python 3.10+, build, setuptools>=77, wheel>=0.45.
Install those build tools in a virtual environment before running this script.
No tool is downloaded by this script. Builds use --no-isolation.
The package directory supports `python -m pip install --no-build-isolation PATH`.
Wheels embed the library, not a checkout-relative symlink. No publishing occurs.
SOURCE_DATE_EPOCH defaults to the ZIP epoch for stable archive timestamps.
The platform tag is local, not a claim of manylinux or universal macOS support.
Reproducibility requires the same Rust/Python toolchains, native dependencies,
build profile, features, and shared library. Set SOURCE_DATE_EPOCH as needed.
HELP
    exit 0
fi
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-315532800}"
python="${PYTHON:-python3}"
command -v "$python" >/dev/null || { echo 'Missing Python interpreter.' >&2; exit 2; }
"$python" -c 'import build, setuptools, wheel' >/dev/null
output="$("$binding_root/generate-bindings.sh" python "$@")"
package="$output/python-package"
"$python" "$binding_root/python/prepare-package.py" "$output/python" "$package" >&2
"$python" -m build --wheel --no-isolation --outdir "$output/wheels" "$package" >&2
printf '%s\n' "$output/wheels"
