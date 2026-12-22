#!/usr/bin/env python3
"""Run COMMAND ARGS... against fresh local device services.

DEVICE_BIN must name the absolute terminal-engine-device executable. The child
receives TE_DEVICE_ENDPOINT, TE_DEVICE_WRITER_KEY, TE_DEVICE_READER_KEY, and
TE_DEVICE_HOST. Endpoint files contain public connection data, not owner keys.
"""

from contextlib import ExitStack
import json
import os
from pathlib import Path
import selectors
import signal
import subprocess
import sys
import tempfile


def cli(binary, *arguments, command=None):
    result = subprocess.run(
        [binary, *map(str, arguments)],
        input=None if command is None else json.dumps(command) + "\n",
        text=True, capture_output=True, check=True, timeout=8,
    )
    return result.stdout.strip()


def control(binary, directory, command):
    return json.loads(cli(binary, "control", directory, command=command))


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait(timeout=5)


def start(binary, directory, config, stack):
    config_file = directory.with_name(directory.name + "-config.json")
    config_file.write_text(json.dumps(config))
    log = stack.enter_context(directory.with_name(directory.name + "-stderr.log").open("w+"))
    process = subprocess.Popen(
        [binary, "serve", str(directory), str(config_file)],
        stdout=subprocess.PIPE, stderr=log, start_new_session=True,
    )
    stack.callback(process.stdout.close)
    stack.callback(stop, process)
    with selectors.DefaultSelector() as selector:
        selector.register(process.stdout, selectors.EVENT_READ)
        if not selector.select(timeout=8):
            raise RuntimeError("device CLI did not publish its endpoint within eight seconds")
        ready = process.stdout.readline()
    if not ready:
        log.seek(0)
        raise RuntimeError("device CLI exited before publishing its endpoint: " + log.read())
    # The readiness line follows the atomic publication of control.json.
    json.loads(ready)
    endpoint = directory / "control.json"
    if not endpoint.is_file():
        raise RuntimeError("device CLI announced readiness without its endpoint file")
    return endpoint


def identity(write):
    return {
        "name": "native-sdk-writer" if write else "native-sdk-reader",
        "grant": {
            "access": {"write": write, "history": write},
            "session": None,
            "expires": None,
        },
    }


def interrupted(signum, _frame):
    raise SystemExit(128 + signum)


def main():
    if len(sys.argv) < 2:
        raise SystemExit("Usage: DEVICE_BIN=/absolute/terminal-engine-device native-device-fixture.py COMMAND [ARGS...]")
    binary = os.environ.get("DEVICE_BIN", "")
    if not Path(binary).is_absolute() or not os.access(binary, os.X_OK):
        raise SystemExit("DEVICE_BIN must name an absolute executable terminal-engine-device path")
    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGINT, interrupted)
    with tempfile.TemporaryDirectory(prefix="terminal-native-device-") as temporary, ExitStack() as stack:
        root = Path(temporary).resolve()
        host, apps = root / "host", root / "apps"
        host_id = cli(binary, "init", host)
        cli(binary, "init", apps)
        start(binary, host, {"commands": [["/bin/cat"]], "history": True, "directory": True}, stack)
        endpoint = start(binary, apps, {"directory": True}, stack)
        ticket = control(binary, host, {
            "op": "invite", "name": "native-sdk-apps",
            "grant": identity(True)["grant"], "ttl": 90, "automatic": True,
        })
        enrolled = control(binary, apps, {
            "op": "redeem", "ticket": ticket, "name": "native-sdk-host",
        })
        if enrolled.get("approved") is not True:
            raise RuntimeError("device fixture enrollment was not approved")
        environment = os.environ.copy()
        environment["TE_DEVICE_ENDPOINT"] = str(endpoint)
        environment["TE_DEVICE_HOST"] = host_id
        for name, write in (("WRITER", True), ("READER", False)):
            key_file = root / (name.lower() + ".key")
            app_id = cli(binary, "app-key", key_file)
            key = key_file.read_bytes()
            if len(key) != 32:
                raise RuntimeError("device CLI application key must contain exactly 32 bytes")
            control(binary, apps, {"op": "set_app", "id": app_id, "identity": identity(write)})
            environment["TE_DEVICE_" + name + "_KEY"] = key.hex()
        child = subprocess.Popen(sys.argv[1:], env=environment, start_new_session=True)
        stack.callback(stop, child)
        returncode = child.wait()
        return 128 - returncode if returncode < 0 else returncode


if __name__ == "__main__":
    try:
        sys.exit(main())
    except subprocess.CalledProcessError as error:
        # Do not include command stdin: enrollment tickets contain capabilities.
        print("device fixture CLI failed: " + (error.stderr or str(error)), file=sys.stderr)
        sys.exit(1)
    except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
        print("device fixture failed: " + str(error), file=sys.stderr)
        sys.exit(1)
