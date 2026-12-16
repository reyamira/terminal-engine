"""Opt-in generated-language contract against two real device CLI processes.

Only fixture administration uses CLI JSON. Application calls use typed bindings.
"""
import json
from pathlib import Path
import selectors
import subprocess
import sys
import tempfile
import time

import terminal_engine_bindings as te


def run(binary, *args, command=None):
    result = subprocess.run(
        [binary, *map(str, args)],
        input=None if command is None else json.dumps(command) + "\n",
        text=True, capture_output=True, check=True, timeout=8,
    )
    return result.stdout.strip()


def control(binary, directory, command):
    return json.loads(run(binary, "control", directory, command=command))


def start(binary, directory, config, services):
    config_path = directory.parent / (directory.name + "-config.json")
    config_path.write_text(json.dumps(config))
    process = subprocess.Popen(
        [binary, "serve", str(directory), str(config_path)],
        text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    services.append(process)
    with selectors.DefaultSelector() as selector:
        selector.register(process.stdout, selectors.EVENT_READ)
        if not selector.select(timeout=8):
            raise AssertionError("device CLI did not publish its local endpoint")
        if not process.stdout.readline():
            raise AssertionError("device CLI exited before publishing its local endpoint")
    return te.device_endpoint_from_file(str(directory / "control.json"))


def approval(write, session=None):
    return {
        "name": "generated-app",
        "grant": {"access": {"write": write}, "session": session, "expires": None},
    }


def denied(operation):
    try:
        operation()
    except te.RemoteError:
        return
    raise AssertionError("operation unexpectedly authorized")


def wait_text(client, session, text):
    deadline = time.monotonic() + 4
    observation = client.sync(session)
    while text not in observation.observation.text:
        remaining = deadline - time.monotonic()
        assert remaining > 0, "missing terminal output"
        observation = client.watch(session, max(1, int(remaining * 1000)))
    return observation


def typed_key(text="", physical_key=te.PhysicalKey.UNIDENTIFIED, codepoint=None):
    return te.KeyInput(
        action=te.KeyAction.PRESS,
        physical_key=physical_key,
        modifiers=0,
        consumed_modifiers=0,
        unshifted_codepoint=codepoint,
        text=text,
        composing=False,
    )


def proof(binary):
    services = []
    clients = []
    with tempfile.TemporaryDirectory(prefix="terminal-device-bindings-") as temporary:
        root = Path(temporary)
        host_dir, app_dir = root / "host", root / "apps"
        try:
            host_id = run(binary, "init", host_dir)
            run(binary, "init", app_dir)
            directory_enabled = hasattr(te.DeviceClient, "directory")
            config = {"directory": True} if directory_enabled else {}
            start(binary, host_dir, {**config, "commands": [["/bin/cat"], ["/bin/cat"]]}, services)
            endpoint = start(binary, app_dir, config, services)
            ticket = control(binary, host_dir, {
                "op": "invite", "name": "generated-device",
                "grant": approval(True)["grant"], "ttl": 90, "automatic": True,
            })
            enrolled = control(binary, app_dir, {
                "op": "redeem", "ticket": ticket, "name": "generated-host",
            })
            assert enrolled["approved"] is True

            # Import the CLI-created application key, never a device or owner key.
            app_key_file = root / "application.key"
            app_id = run(binary, "app-key", app_key_file)
            key = te.DeviceAppKey.from_bytes(app_key_file.read_bytes())
            assert key.id() == app_id
            assert te.DeviceAppKey.from_bytes(key.to_bytes()).id() == app_id
            client = te.DeviceClient.connect(endpoint, key)
            clients.append(client)
            assert client.id() == app_id
            denied(client.hosts)
            control(binary, app_dir, {"op": "set_app", "id": app_id, "identity": approval(True)})
            hosts = client.hosts()
            assert [(host.host_id, host.name) for host in hosts] == [(host_id, "generated-host")]
            sessions = client.sessions(host_id)
            assert len(sessions) == 2
            first, second = sessions
            initial = client.watch(first, 4000)
            assert initial.cursor.session_id == first.session_id
            assert client.sync(second).cursor.session_id == second.session_id
            assert client.sync(first).cursor.session_id == first.session_id
            if directory_enabled:
                entry = client.directory(host_id)
                assert entry.host_id == host_id and entry.expires > int(time.time())
                assert sorted(s.session_id for s in entry.sessions) == sorted(s.session_id for s in sessions)

            denied(lambda: client.input(first, te.remote_input_id(), b"no-lease\n"))
            denied(lambda: client.key(first, te.remote_input_id(), typed_key("no-lease")))
            client.claim(first)
            input_id = te.remote_input_id()
            accepted = client.input(first, input_id, b"generated-device\n")
            assert isinstance(accepted, te.RemoteInputStatus.ACCEPTED)
            assert accepted.receipt.session_id() == first.session_id
            assert accepted.receipt.end() - accepted.receipt.start() == len(b"generated-device\n")
            seen = wait_text(client, first, "generated-device")
            assert seen.cursor.sequence >= initial.cursor.sequence
            assert "generated-device" not in client.sync(second).observation.text
            assert isinstance(client.receipt(first, input_id), te.RemoteInputStatus.ACCEPTED)
            key_id = te.remote_input_id()
            typed = client.key(first, key_id, typed_key("typed-é", codepoint=ord("é")))
            assert isinstance(typed, te.RemoteInputStatus.ACCEPTED)
            assert typed.receipt.session_id() == first.session_id
            assert typed.receipt.end() - typed.receipt.start() == len("typed-é".encode())
            client.key(first, te.remote_input_id(), typed_key(physical_key=te.PhysicalKey.ENTER))
            wait_text(client, first, "typed-é")
            evidence = client.receipt(first, key_id)
            assert isinstance(evidence, te.RemoteInputStatus.ACCEPTED)
            assert evidence.receipt.start() == typed.receipt.start()
            assert evidence.receipt.end() == typed.receipt.end()
            client.resize(first, 92, 30)
            resized = client.sync(first).observation
            assert (resized.columns, resized.rows) == (92, 30)
            client.release(first)
            denied(lambda: client.input(first, te.remote_input_id(), b"released\n"))

            reader = te.DeviceClient.connect(endpoint, te.DeviceAppKey.generate())
            clients.append(reader)
            control(binary, app_dir, {
                "op": "set_app", "id": reader.id(), "identity": approval(False, first.session_id),
            })
            assert [s.session_id for s in reader.sessions(host_id)] == [first.session_id]
            denied(lambda: reader.claim(first))
            denied(lambda: reader.key(first, te.remote_input_id(), typed_key("denied")))
            denied(lambda: reader.sync(second))
            assert "generated-device" in reader.sync(first).observation.text
            if directory_enabled:
                previous = reader.directory(host_id)
                assert [s.session_id for s in previous.sessions] == [first.session_id]
                control(binary, app_dir, {
                    "op": "set_app", "id": reader.id(), "identity": approval(False),
                })
                changed = reader.watch_directory(previous, 4000)
                assert sorted(s.session_id for s in changed.sessions) == sorted(s.session_id for s in sessions)
            control(binary, app_dir, {"op": "revoke_app", "id": reader.id()})
            denied(lambda: reader.sessions(host_id))
            client.close()
            denied(lambda: client.sync(first))
            client.close()
            print("generated Python device contract passed")
        finally:
            for client in clients:
                client.close()
            for service in services:
                service.terminate()
            for service in services:
                try:
                    service.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    service.kill()
                    service.wait(timeout=5)
                service.stdout.close()
                service.stderr.close()


if __name__ == "__main__":
    proof(sys.argv[1])
