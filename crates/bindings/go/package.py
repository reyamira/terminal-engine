#!/usr/bin/env python3
"""Package a complete, relocatable Go module from an installed Linux native SDK."""
import argparse
import gzip
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile


def normalize(info):
    info.uid = info.gid = info.mtime = 0
    info.uname = info.gname = ""
    info.mode = 0o755 if info.isdir() else 0o644
    return info


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("sdk", type=Path, help="Installed native SDK prefix")
    parser.add_argument("output", type=Path, help="Directory for the module archive")
    args = parser.parse_args()
    sdk, output = args.sdk.resolve(), args.output.resolve()
    identity = json.loads((sdk / "BUILD.json").read_text())
    target = identity["target"]
    if target["os"] != "linux" or target["architecture"] != "x86_64" or not target.get("minimum_glibc"):
        parser.error("The Go module archive requires a Linux x86_64 glibc SDK")
    version = identity["version"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?", version):
        parser.error("The SDK version is not a semantic version")
    output.mkdir(parents=True, exist_ok=True)
    archive = output / f"terminal-engine-go-{version}-x86_64-unknown-linux-gnu.tar.gz"
    with tempfile.TemporaryDirectory(prefix="terminal-engine-go-package-") as temporary:
        module = Path(temporary) / "terminal-engine-go"
        subprocess.run([sys.executable, "-I", str(Path(__file__).with_name("generate.py")),
                        str(sdk / "schema.json"), str(module)], check=True)
        shutil.copytree(sdk / "include", module / "include")
        shutil.copytree(sdk / "notices", module / "notices")
        for name in ("BUILD.json", "LICENSE-MIT", "LICENSE-APACHE"):
            shutil.copyfile(sdk / name, module / name)
        (module / "lib").mkdir()
        library = "libterminal_engine_interop.so.1"
        shutil.copyfile(sdk / "lib" / library, module / "lib" / library)
        (module / "lib/libterminal_engine_interop.so").symlink_to(library)
        # Normalize metadata without recording the staging path or gzip timestamp.
        with archive.open("xb") as stream:
            with gzip.GzipFile(filename="", mode="wb", fileobj=stream, mtime=0) as compressed:
                with tarfile.open(fileobj=compressed, mode="w") as package:
                    package.add(module, arcname=module.name, filter=normalize)
    print(archive)


if __name__ == "__main__":
    main()
