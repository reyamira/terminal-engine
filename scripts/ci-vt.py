#!/usr/bin/env python3
"""Build or check the static VT installation shared by Ubuntu 24.04 x86_64 CI jobs."""

from pathlib import Path
import runpy
import sys

# The packaged crate owns the identity and verifier used by producers and consumers.
sys.dont_write_bytecode = True
runpy.run_path(str(Path(__file__).resolve().parents[1]
                   / "crates/native/libghostty-vt-sys/native/ci_vt.py"), run_name="__main__")
