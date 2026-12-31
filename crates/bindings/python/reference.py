r"""Terminal Engine Python bindings

Download the wheel and SHA256SUMS from the same Terminal Engine GitHub release.
Verify the checksum before installation. Releases ship the +directory wheel.
Install it with: python -m pip install --no-index --no-deps /path/to/WHEEL.whl
Distributed wheels require Python 3.10 or later on Linux x86_64 with glibc. No Python runtime
dependencies or build tools are needed to install the wheel. Each wheel contains
the generated Python API and its native C library. The linux_x86_64 platform tag
does not promise manylinux or musllinux compatibility.
The bundled _build.json records the minimum glibc version.

Run the local PTY reference: python -m terminal_engine_bindings.example local
Show installed features: python -m terminal_engine_bindings.example features
Run a program and print its final screen:
python -m terminal_engine_bindings.example run /usr/bin/printf 'hello\n'
The terminal-engine-example command provides the same interface.

Source builds can produce +local, +remote, +device, or +directory wheels. Every variant
supports local PTYs. Remote adds RemoteClient. Device adds DeviceClient. Directory
adds authenticated directory lookup. Variants replace each other; they cannot be
installed together. Python extras do not enable native Cargo features. Select the
wheel with the required suffix. The bundled _build.json records its actual API.

Build from the checkout with crates/bindings/package-python.sh --out-dir target/python-local.
Add --remote, --device, or --directory and use a separate output directory for each
variant. The selected PYTHON environment needs Python 3.11 or later, venv with
ensurepip, packaging, build, setuptools>=77, and wheel>=0.45. The script uses
locked Cargo sources and publishes nothing.
It installs the wheel offline into a temporary environment without Python build tools.
Run python crates/bindings/python/verify-wheel.py WHEEL to check an installed wheel
in a temporary environment outside the source tree. Add --remote-proof EXECUTABLE
to run the real direct-host remote_python fixture with the installed remote API.
Add --device-proof EXECUTABLE to verify installed device and directory contracts
against terminal-engine-device built with the matching device or directory feature.

For an approved remote host, save private connection options in a protected JSON
file, then run: python -m terminal_engine_bindings.example remote OPTIONS.json
Use --session SESSION_ID to select a session. This example only reads a snapshot;
it never claims the writer lease or sends terminal input. Output can contain secrets.
The host must authorize the client's public key and session access in advance.
No relay, discovery, or permission is enabled implicitly. An options file contains:
{"secret_key": [32 byte values], "host_id": "HOST_ENDPOINT_ID",
 "direct_addresses": ["127.0.0.1:PORT"], "relay_url": null}
Store the key privately. Use terminal_engine_bindings.remote_generate_secret_key()
to generate a key. Do not place connection secrets in command-line arguments.

Applications import terminal_engine_bindings directly. Session.spawn creates a real
PTY; always call shutdown in a finally block. wait_text returns a cancellable wait;
call result() to wait for completion. RemoteClient.connect uses RemoteOptions;
attach does not grant writer access. Always shut down the remote client as well.
"""

import argparse
import json
from importlib.resources import files
from pathlib import Path

import terminal_engine_bindings as te


def features():
    """Read the native feature manifest shipped in this wheel."""
    return json.loads(files(te).joinpath("_build.json").read_text())


def local():
    """Exchange input with a real local shell without timed polling."""
    session = te.Session.spawn(
        "/bin/sh",
        [
            "-c",
            "stty -echo; printf 'ready\\n'; IFS= read -r line; "
            "printf 'reply:%s\\n' \"$line\"; IFS= read -r quit",
        ],
        80,
        24,
        None,
    )
    try:
        session.wait_text("ready", 3000).result()
        session.send(b"python-wheel\n", None)
        session.wait_text("reply:python-wheel", 3000).result()
        print(session.read("viewport", "plain").rstrip())
    finally:
        session.shutdown()


def run_program(program, arguments, timeout_ms):
    """Run a literal program with a bounded wait and retain its final screen."""
    session = te.Session.spawn(program, arguments, 80, 24, None)
    try:
        final = session.wait_exit(timeout_ms).result()
        print(final.text.rstrip())
        return final.exit_code
    finally:
        session.shutdown()


def remote(options, session_id=None):
    """Read an approved remote session, without taking writer control."""
    options = {**options, "secret_key": bytes(options["secret_key"])}
    client = te.RemoteClient.connect(te.RemoteOptions(**options))
    try:
        if session_id is None:
            sessions = client.list_sessions()
            if not sessions:
                raise RuntimeError("The host exposes no sessions to this client")
            session_id = sessions[0]
        client.attach(session_id)
        snapshot = client.observe()
        print(snapshot.observation.text.rstrip())
        return snapshot
    finally:
        client.shutdown()


def main():
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("features", help="Show installed version and native features")
    commands.add_parser("local", help="Exchange input with a local PTY")
    run_parser = commands.add_parser("run", help="Run a program and print its final terminal screen")
    run_parser.add_argument("--timeout-ms", type=int, default=30000)
    run_parser.add_argument("program")
    run_parser.add_argument("arguments", nargs=argparse.REMAINDER)
    remote_parser = commands.add_parser(
        "remote", help="Read an approved remote session"
    )
    remote_parser.add_argument(
        "options",
        type=Path,
        help="Private RemoteOptions JSON file",
    )
    remote_parser.add_argument(
        "--session",
        help="Session ID; defaults to the first authorized session",
    )
    args = parser.parse_args()
    if args.command == "features":
        print(json.dumps(features(), indent=2))
    elif args.command == "local":
        local()
    elif args.command == "run":
        if not 0 <= args.timeout_ms <= 0xFFFFFFFF:
            parser.error("--timeout-ms must be between 0 and 4294967295")
        raise SystemExit(run_program(args.program, args.arguments, args.timeout_ms))
    else:
        if "remote" not in features()["features"]:
            parser.error(
                "Install a +remote, +device, or +directory wheel for remote access"
            )
        remote(json.loads(args.options.read_text()), args.session)


if __name__ == "__main__":
    main()
