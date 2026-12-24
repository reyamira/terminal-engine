#!/usr/bin/env bash
set -euo pipefail
usage() {
    echo 'Usage: bash crates/bindings/python/client.sh SDK_PREFIX EMPTY_OUTPUT_DIR WHEEL' >&2
    echo 'Prepare the standalone client of one wheel in EMPTY_OUTPUT_DIR/client.' >&2
    echo 'All paths must be absolute. WHEEL must be a regular file, not a symlink. PYTHON defaults to python3.' >&2
    echo 'python/verify-wheel.py installs and checks the wheel itself.' >&2
}
[[ $# == 3 ]] || { usage; exit 2; }
for path in "$1" "$2"; do
    [[ $path == /* && -d $path ]] || { usage; exit 2; }
done
bindings=$(cd -P "$(dirname "$0")/.." && pwd)
root=$(cd "$bindings/../.." && pwd)
sdk=$1
out=$(cd "$2" && pwd -P)
[[ $out/ != "$root"/* ]] || { echo 'Output must be outside the checkout.' >&2; exit 2; }
[[ -z $(ls -A "$out") ]] || { echo 'Output must be an empty directory.' >&2; exit 2; }
PYTHON=${PYTHON:-python3}
unset PYTHONPATH PYTHONHOME LD_LIBRARY_PATH LD_PRELOAD

build=$out/build
client=$build/client
mkdir -p "$client/module" "$client/proofs" "$client/conformance"
wheel=$("$PYTHON" -I "$root/scripts/native_distributions.py" retain python "$3" "$sdk" "$build/wheels")
"$PYTHON" -I - "$wheel" "$build/schema.json" <<'PY'
from pathlib import Path
import sys
import zipfile
with zipfile.ZipFile(sys.argv[1]) as archive:
    Path(sys.argv[2]).write_bytes(archive.read("terminal_engine_bindings/_schema.json"))
PY
# The wheel loader pins its library digest. A standalone module from the wheel's own
# schema allows native replacement.
"$PYTHON" -I "$bindings/python/generate.py" "$build/schema.json" "$build/python"
cp "$build/python/terminal_engine_bindings.py" "$client/module/"
ln -s ../lib/libterminal_engine_interop.so.1 "$client/module/libterminal_engine_bindings.so"
cp "$bindings"/python/{proof,conformance,contracts,remote-proof,device-proof,parity}.py "$client/proofs/"
cp "$bindings/conformance/local-pty.tsv" "$client/conformance/"
cp "$bindings/python/replay.sh" "$sdk/schema.json" "$client/"
cat > "$client/run.py" <<'PY'
import runpy
import sys
from pathlib import Path
module, proof, *arguments = sys.argv[1:]
sys.path.insert(0, str(Path(module).resolve()))
sys.path.insert(1, str(Path(proof).resolve().parent))
sys.argv = [proof, *arguments]
runpy.run_path(proof, run_name='__main__')
PY
"$PYTHON" -I "$root/scripts/native-sdk-baseline.py" seal "$out"
