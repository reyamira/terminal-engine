#!/usr/bin/env bash
# Check the current SDK and all its clients. Then replay the clients of a saved
# baseline, unchanged, against the current library.
#
# TE_SDK_OUTPUT=DIR             Required new directory. After all checks pass, it holds packages/,
#                               the private baseline.tar.gz with its .sha256, and the runtime and
#                               decoder reports.
# TE_SDK_BASELINE=ARCHIVE       Replay this trusted baseline. ARCHIVE.sha256 must be next to it.
#
# TE_SDK_BASELINE_FIRST/LATEST=ARCHIVE  Preserved first/latest stable SDK clients.
# TE_SDK_REQUIRE_BASELINES=1            Require release upgrade evidence.
# TE_SDK_BASELINE_BOOTSTRAP=1           Explicit first stable distribution only.
#
# TE_SDK_GIHON_STORE=DIR        Local store (default: target/gihon-native/store). Finished work of
#                               earlier runs is reused while its inputs, tools and commit still match.
# TE_GIHON, TE_GIHON_SHA256     Select another trusted Gihon program. See scripts/gihon.py.
#
# To run single checks, use: python3 scripts/gihon_packages.py check --product check_go
set -euo pipefail
(($# == 0)) || { echo 'Usage: TE_SDK_OUTPUT=NEW_DIR bash scripts/check-native-sdks.sh' >&2; exit 2; }
: "${TE_SDK_OUTPUT:?Set TE_SDK_OUTPUT to a new directory for the packages and the baseline}"
root=$(cd -P "$(dirname "$0")/.." && pwd)
if [[ -z ${PYTHON:-} && -x $root/target/python-tools/bin/python ]]; then
    PYTHON=$root/target/python-tools/bin/python
fi
unset PYTHONOPTIMIZE LD_PRELOAD LD_LIBRARY_PATH
exec "${PYTHON:-python3}" -B "$root/scripts/gihon_packages.py" check --output "$TE_SDK_OUTPUT"
