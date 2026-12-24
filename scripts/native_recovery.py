#!/usr/bin/env python3
"""Keep exact SDK checkpoints in authenticated ciphertext, outside all producer environments."""

import argparse
import base64
import contextlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile

MAGIC = b"TE-NATIVE-CHECKPOINT\x01"
CHUNK = 1024 * 1024
KEY = "NATIVE_CHECKPOINT_KEY"


def context():
    """Bind recovery to this exact trusted main job, plan, source and run."""
    if (os.environ.get("GITHUB_REPOSITORY") != "reyamira/terminal-engine" or
            os.environ.get("GITHUB_REF") != "refs/heads/main" or
            os.environ.get("TRUSTED_MAIN") != "true"):
        raise ValueError("Private checkpoints require the trusted main workflow")
    names = ("GITHUB_REPOSITORY", "GITHUB_RUN_ID", "GITHUB_SHA", "REQUEST", "SLOT")
    values = {name: os.environ.get(name, "") for name in names}
    if not all(values.values()):
        raise ValueError("Private checkpoint context is incomplete")
    return json.dumps(values, sort_keys=True, separators=(",", ":")).encode()


def key():
    value = base64.b64decode(os.environ[KEY], validate=True)
    if len(value) != 32:
        raise ValueError("NATIVE_CHECKPOINT_KEY must encode exactly 32 random bytes")
    return value


def seal(source, output, secret, aad):
    from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
    nonce = os.urandom(12)
    encryptor = Cipher(algorithms.AES(secret), modes.GCM(nonce)).encryptor()
    encryptor.authenticate_additional_data(aad)
    with source.open("rb") as reader, output.open("xb") as writer:
        os.chmod(output, 0o600)
        writer.write(MAGIC + nonce)
        while block := reader.read(CHUNK):
            writer.write(encryptor.update(block))
        writer.write(encryptor.finalize())
        writer.write(encryptor.tag)


def unseal(source, output, secret, aad):
    from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
    with source.open("rb") as reader:
        if reader.read(len(MAGIC)) != MAGIC:
            raise ValueError("Unknown private checkpoint format")
        nonce = reader.read(12)
        size = source.stat().st_size - len(MAGIC) - 12 - 16
        if len(nonce) != 12 or size < 0:
            raise ValueError("Truncated private checkpoint")
        reader.seek(-16, 2)
        tag = reader.read(16)
        reader.seek(len(MAGIC) + 12)
        decryptor = Cipher(algorithms.AES(secret), modes.GCM(nonce, tag)).decryptor()
        decryptor.authenticate_additional_data(aad)
        try:
            with output.open("xb") as writer:
                os.chmod(output, 0o600)
                while size:
                    block = reader.read(min(CHUNK, size))
                    if not block:
                        raise ValueError("Truncated private checkpoint")
                    writer.write(decryptor.update(block))
                    size -= len(block)
                writer.write(decryptor.finalize())
        except BaseException:
            output.unlink(missing_ok=True)
            raise


def sdk(*args):
    # Store-only commands still get no checkpoint key or runner credentials.
    environment = {name: value for name, value in os.environ.items()
                   if name != KEY and not name.endswith("_TOKEN") and "SECRET" not in name}
    result = subprocess.run([sys.executable, "-B", str(Path(__file__).with_name("gihon_packages.py")), *args],
                            env=environment, check=True, stdout=subprocess.PIPE, text=True)
    return json.loads(result.stdout)


def save(output, temporary, secret, aad):
    bundle, record, archive = (temporary / name for name in ("gihon.bundle", "products.json", "checkpoint.tar"))
    result = sdk("export", "--completed", "--private", "--output", str(bundle))
    if not result["products"]:
        return
    record.write_text(json.dumps(result))
    with tarfile.open(archive, "w") as tar:
        for path in (bundle, record):
            tar.add(path, arcname=path.name, recursive=False)
    output.parent.mkdir(parents=True, exist_ok=True)
    # A restored checkpoint of an earlier attempt can be there. Replace it only with a complete one.
    sealed = temporary / "checkpoint.enc"
    seal(archive, sealed, secret, aad)
    shutil.move(sealed, output)


def load(source, temporary, secret, aad):
    archive = temporary / "checkpoint.tar"
    unseal(source, archive, secret, aad)
    with tarfile.open(archive) as tar:
        members = tar.getmembers()
        if {member.name for member in members} != {"gihon.bundle", "products.json"} or len(members) != 2:
            raise ValueError("Unexpected private checkpoint entries")
        if any(not member.isfile() for member in members):
            raise ValueError("Private checkpoint entries must be regular files")
        tar.extractall(temporary, filter="data")
    record = json.loads((temporary / "products.json").read_text())
    if (not re.fullmatch(r"[0-9a-f]{64}", record["transfer"]) or not record["products"] or
            any(not re.fullmatch(r"[a-zA-Z0-9_]+", name) for name in record["products"])):
        raise ValueError("Invalid private checkpoint record")
    products = [argument for name in record["products"] for argument in ("--product", name)]
    sdk("receive", "--completed", "--private", "--transfer", record["transfer"],
        "--input", str(temporary / "gihon.bundle"), *products)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("save", "load"))
    parser.add_argument("path", type=Path)
    args = parser.parse_args()
    try:
        aad, secret = context(), key()
        with tempfile.TemporaryDirectory(prefix="te-private-checkpoint-") as directory:
            (save if args.command == "save" else load)(args.path, Path(directory), secret, aad)
    except Exception as error:
        # Never print untrusted manifest content, paths from the record, or key material.
        parser.exit(1, f"Private checkpoint {args.command} failed ({type(error).__name__})\n")


if __name__ == "__main__":
    main()
