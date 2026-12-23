#!/usr/bin/env bash
set -euo pipefail
usage() {
    echo 'Usage: bash crates/bindings/python/check.sh SDK_PREFIX EMPTY_OUTPUT_DIR REPLACEMENT_SDK_PREFIX [WHEEL]' >&2
    echo 'All paths must be absolute. WHEEL must be a regular file, not a symlink.' >&2
    echo 'Requires PYTHON, REMOTE_FIXTURE and DEVICE_BIN absolute executables.' >&2
}
[[ $# == 3 || $# == 4 ]] || { usage; exit 2; }
for path in "${@:1:3}"; do
    [[ $path == /* && -d $path ]] || { usage; exit 2; }
done
prebuilt=${4-}
if (($# == 4)); then
    [[ $prebuilt == /* && -f $prebuilt && ! -L $prebuilt ]] || { usage; exit 2; }
fi
bindings=$(cd -P "$(dirname "$0")/.." && pwd)
root=$(cd "$bindings/../.." && pwd)
sdk=$1 replacement=$3
out=$(cd "$2" && pwd -P)
[[ $out/ != "$root"/* ]] || { echo 'Output must be outside the checkout.' >&2; exit 2; }
[[ -z $(ls -A "$out") ]] || { echo 'Output must be an empty directory.' >&2; exit 2; }
: "${PYTHON:?Set PYTHON to an absolute Python executable with packaging (and build for direct packaging)}"
: "${REMOTE_FIXTURE:?Set REMOTE_FIXTURE to the absolute remote_python executable}"
: "${DEVICE_BIN:?Set DEVICE_BIN to the absolute terminal-engine-device executable}"
unset PYTHONPATH PYTHONHOME LD_LIBRARY_PATH LD_PRELOAD

# Build or retain the wheel, then install it in a new environment and check it there.
build=$out/build
mkdir -p "$build/tmp" "$out/wheels"
proofs=(--remote-proof "$REMOTE_FIXTURE" --device-proof "$DEVICE_BIN")
build_wheel() {
    local wheels
    TMPDIR=$build/tmp PIP_CACHE_DIR=$build/pip-cache PYTHONDONTWRITEBYTECODE=1 \
        "$bindings/package-python.sh" --directory \
        --library "$sdk/lib/libterminal_engine_interop.so.1" --out-dir "$build/generated" "${proofs[@]}"
    wheels=("$build/generated/wheels/"*.whl)
    [[ ${#wheels[@]} == 1 && -f ${wheels[0]} ]] || { echo 'Expected exactly one wheel.' >&2; exit 1; }
    # Keep the exact installed and tested wheel; sealing removes the build tree.
    cp "${wheels[0]}" "${wheels[0]}.sha256" "$out/wheels/"
}
if [[ -n $prebuilt ]]; then
    wheel=$("$PYTHON" -I "$root/scripts/native_distributions.py" retain python "$prebuilt" "$sdk" "$out/wheels")
    "$PYTHON" -I - "$wheel" "$build/generated/schema.json" <<'PY'
from pathlib import Path
import sys
import zipfile
with zipfile.ZipFile(sys.argv[1]) as archive:
    data = archive.read("terminal_engine_bindings/_schema.json")
schema = Path(sys.argv[2])
schema.parent.mkdir(parents=True)
schema.write_bytes(data)
PY
    # The wheel loader pins its library digest. Generate the standalone replay
    # module from its validated schema so replacement can use another library.
    "$PYTHON" -I "$bindings/python/generate.py" "$build/generated/schema.json" "$build/generated/python"
    LC_ALL=C TZ=UTC PYTHONHASHSEED=0 TMPDIR=$build/tmp PIP_CACHE_DIR=$build/pip-cache PYTHONDONTWRITEBYTECODE=1 \
        "$PYTHON" "$bindings/python/verify-wheel.py" "$wheel" "${proofs[@]}"
else
    # The wheel records its commit, so only the same commit can reuse it.
    # shellcheck source=scripts/native-client-cache.sh
    source "$root/scripts/native-client-cache.sh"
    te_client_cached --exact --label python/wheel --base "$out" --neutral "$build" \
        --output wheels --output build/generated/python/terminal_engine_bindings.py --input "$sdk" \
        --tool "$PYTHON --version" --tool "$PYTHON -m pip freeze --all" \
        -- build_wheel
    if ((TE_CLIENT_CACHE_HIT)); then
        # Reuse skips the package build, never the proofs of the installed wheel.
        wheel=("$out/wheels/"*.whl)
        LC_ALL=C TZ=UTC PYTHONHASHSEED=0 TMPDIR=$build/tmp PIP_CACHE_DIR=$build/pip-cache PYTHONDONTWRITEBYTECODE=1 \
            "$PYTHON" "$bindings/python/verify-wheel.py" "${wheel[0]}" "${proofs[@]}"
    fi
fi

# Standalone modules allow native replacement without the wheel loader's digest pin.
client=$build/client
mkdir -p "$client/module" "$client/proofs" "$client/conformance"
cp "$build/generated/python/terminal_engine_bindings.py" "$client/module/"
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
bash "$root/scripts/replay-native-client.sh" "$out/client" "$sdk" "$replacement"
echo 'Python wheel, API parity, local, remote and device proofs, and unchanged-client replacement: passed'
