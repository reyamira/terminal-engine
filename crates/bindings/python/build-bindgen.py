"""Build the locked UniFFI generator with our Python bulk-copy template patch.

Only generator source is changed. Native scaffolding and other language templates
keep their locked upstream versions. Never modify Cargo's shared registry source.
"""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tomllib


def run(command, **options):
    subprocess.run(command, check=True, stdout=sys.stderr, **options)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, required=True)
    args = parser.parse_args()
    if not hasattr(tarfile, "data_filter"):
        parser.error("Use an updated Python 3.11+ with tarfile extraction-filter support")
    root = Path(__file__).resolve().parents[3]
    lock = (root / "Cargo.lock").read_bytes()
    package = next(
        package
        for package in tomllib.loads(lock.decode())["package"]
        if package["name"] == "uniffi_bindgen"
    )
    version = package["version"]
    checksum = package["checksum"]
    if version != "0.33.0":
        parser.error("Review the Python template patch before changing UniFFI versions")
    patch = Path(__file__).with_name("uniffi-bulk.patch")
    digest = hashlib.sha256(
        lock + patch.read_bytes() + Path(__file__).read_bytes()
    ).hexdigest()
    target = args.target_dir.resolve()
    stage = target / "uniffi-python-bindgen" / digest
    stage.mkdir(parents=True, exist_ok=True)
    binary = stage / "terminal-engine-python-bindgen"
    with (stage.parent / "build.lock").open("w") as guard:
        fcntl.flock(guard, fcntl.LOCK_EX)
        if binary.is_file():
            print(binary)
            return
        # Cargo discovers and fetches locked sources even in a fresh Cargo home.
        # The patched generator build below then uses only that cached resolution.
        metadata = json.loads(
            subprocess.check_output(
                [
                    "cargo",
                    "metadata",
                    "--manifest-path",
                    str(root / "crates/bindings/Cargo.toml"),
                    "--features",
                    "terminal-engine-bindings/bindgen",
                    "--locked",
                    "--format-version=1",
                ],
                cwd=root,
            )
        )
        upstream = next(
            Path(p["manifest_path"]).parent
            for p in metadata["packages"]
            if p["name"] == "uniffi_bindgen" and p["version"] == version
        )
        archive = (
            upstream.parents[2]
            / "cache"
            / upstream.parent.name
            / f"uniffi_bindgen-{version}.crate"
        )
        if hashlib.sha256(archive.read_bytes()).hexdigest() != checksum:
            parser.error("UniFFI source archive does not match Cargo.lock")
        shutil.copyfile(archive, stage / "upstream.crate")
        source = stage / f"uniffi_bindgen-{version}"
        if source.exists():
            shutil.rmtree(source)

        def source_filter(member, destination):
            path = Path(member.name)
            if (
                path.parts[0] != source.name
                or ".." in path.parts
                or not (member.isdir() or member.isfile())
            ):
                raise tarfile.FilterError("Unexpected UniFFI source archive member")
            return tarfile.data_filter(member, destination)

        with tarfile.open(archive) as stream:
            stream.extractall(stage, filter=source_filter)
        run(["patch", "--batch", "--fuzz=0", "-p1", "-i", str(patch)], cwd=source)
        # This isolated build has its own lock. Start with the workspace resolution,
        # then replace only the generator source with the patched archive copy.
        (stage / "Cargo.toml").write_text(
            '[package]\nname = "terminal-engine-python-bindgen"\n'
            'version = "0.0.0"\nedition = "2021"\n\n[workspace]\n\n'
            f'[dependencies]\nuniffi = {{version = "={version}", default-features = false, '
            'features = ["cli", "cargo-metadata"]}\n\n'
            "[patch.crates-io]\nuniffi_bindgen = {path = "
            + json.dumps(str(source))
            + "}\n"
        )
        (stage / "src").mkdir(exist_ok=True)
        (stage / "src/main.rs").write_text(
            "fn main() { uniffi::uniffi_bindgen_main(); }\n"
        )
        (stage / "Cargo.lock").write_bytes(lock)
        run(
            ["cargo", "update", "--quiet", "--offline", "-p", "uniffi_bindgen"],
            cwd=stage,
        )
        environment = os.environ.copy()
        environment["CARGO_TARGET_DIR"] = str(stage / "build")
        run(
            ["cargo", "build", "--release", "--locked", "--offline"],
            cwd=stage,
            env=environment,
        )
        shutil.copyfile(stage / "build/release/terminal-engine-python-bindgen", binary)
        binary.chmod(0o755)
    print(binary)


if __name__ == "__main__":
    main()
