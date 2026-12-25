#!/usr/bin/env python3
"""Package a complete, relocatable Go module from an installed Linux native SDK."""
import argparse
import gzip
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "c"))
from native_package import LIBRARY, TARGET, check_sdk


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
    try:
        version = check_sdk(sdk)["version"]
    except (OSError, ValueError) as error:
        parser.error(str(error))
    output.mkdir(parents=True, exist_ok=True)
    archive = output / f"terminal-engine-go-{version}-{TARGET}.tar.gz"
    with tempfile.TemporaryDirectory(prefix="terminal-engine-go-package-") as temporary:
        module = Path(temporary) / "terminal-engine-go"
        subprocess.run([sys.executable, "-I", str(Path(__file__).with_name("generate.py")),
                        str(sdk / "schema.json"), str(module)], check=True)
        shutil.copytree(sdk / "include", module / "include")
        shutil.copytree(sdk / "notices", module / "notices")
        for name in ("BUILD.json", "LICENSE-MIT", "LICENSE-APACHE"):
            shutil.copyfile(sdk / name, module / name)
        (module / "lib").mkdir()
        shutil.copyfile(sdk / "lib" / LIBRARY, module / "lib" / LIBRARY)
        (module / "lib/libterminal_engine_interop.so").symlink_to(LIBRARY)
        # Normalize metadata without recording the staging path or gzip timestamp.
        with archive.open("wb") as stream:
            with gzip.GzipFile(filename="", mode="wb", fileobj=stream, mtime=0) as compressed:
                with tarfile.open(fileobj=compressed, mode="w") as package:
                    package.add(module, arcname=module.name, filter=normalize)
    print(archive)


if __name__ == "__main__":
    main()
