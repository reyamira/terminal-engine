#!/usr/bin/env python3
"""Local, private relay deployment with immutable TLS/configuration releases."""

import argparse
from contextlib import contextmanager
import fcntl
import hashlib
import http.client
import json
import os
from pathlib import Path
import selectors
import signal
import socket
import ssl
import stat
import subprocess
import sys
import time
from urllib.parse import urlsplit
import uuid

LIMIT = 1024 * 1024
DEADLINE = 15


def read_file(path, private=False):
    with Path(path).open("rb") as source:
        metadata = os.fstat(source.fileno())
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > LIMIT:
            raise ValueError("Expected a regular file of at most 1 MiB")
        if private and metadata.st_mode & 0o077:
            raise ValueError("Private key permits group or other access")
        data = source.read(LIMIT + 1)
    if len(data) > LIMIT:
        raise ValueError("File exceeds 1 MiB")
    return data


def read_json(path):
    return json.loads(read_file(path))


def atomic_file(path, data):
    temporary = path.with_name(f".{path.name}-{uuid.uuid4().hex}")
    try:
        with temporary.open("xb") as output:
            os.chmod(temporary, 0o600)
            output.write(data)
            output.flush()
            os.fsync(output.fileno())
        temporary.replace(path)
        sync_directory(path.parent)
    finally:
        temporary.unlink(missing_ok=True)


def sync_directory(path):
    descriptor = os.open(path, os.O_DIRECTORY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def write_json(path, value):
    atomic_file(path, (json.dumps(value, sort_keys=True) + "\n").encode())


def state_directory(value):
    path = Path(value).absolute()
    path.mkdir(mode=0o700, parents=True, exist_ok=True)
    metadata = path.stat()
    if metadata.st_uid != os.geteuid() or metadata.st_mode & 0o077:
        raise ValueError("State directory must belong to this user and have mode 0700")
    (path / "releases").mkdir(mode=0o700, exist_ok=True)
    return path.resolve()


@contextmanager
def exclusive(path):
    with (path / "lock").open("a") as lock:
        os.chmod(path / "lock", 0o600)
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise ValueError("Relay state is in use") from None
        yield


def release_path(state, release):
    if not isinstance(release, str) or len(release) != 32:
        raise ValueError("Invalid release ID")
    try:
        if uuid.UUID(hex=release).hex != release:
            raise ValueError("Invalid release ID")
    except (ValueError, AttributeError):
        raise ValueError("Invalid release ID") from None
    path = state / "releases" / release
    if path.is_symlink() or not path.is_dir():
        raise ValueError("Release does not exist")
    return path


def current(state):
    target = os.readlink(state / "current")
    release = Path(target).name
    if target != f"releases/{release}":
        raise ValueError("Invalid current release pointer")
    release_path(state, release)
    return release


def activate(state, release):
    release_path(state, release)
    temporary = state / f".current-{uuid.uuid4().hex}"
    try:
        temporary.symlink_to(f"releases/{release}")
        temporary.replace(state / "current")
        sync_directory(state)
    finally:
        temporary.unlink(missing_ok=True)


def validate_url(url):
    parsed = urlsplit(url)
    if (parsed.scheme != "https" or not parsed.hostname or parsed.username is not None
            or parsed.password is not None or parsed.path != "/healthz"
            or parsed.query or parsed.fragment):
        raise ValueError("Probe URL must be https://HOST[:PORT]/healthz without credentials")
    if parsed.port == 0:
        raise ValueError("Probe port must not be zero")
    return parsed


def preflight(binary, directory):
    # Do not echo stderr: upstream diagnostics may include private paths.
    result = subprocess.run([binary, "relay", "check", str(directory / "relay.json")],
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            timeout=DEADLINE, check=False)
    if result.returncode:
        raise ValueError("Relay preflight rejected the release")
    report = json.loads(result.stdout)
    if not report["enabled"] or any(
            int(report[field].rsplit(":", 1)[1]) == 0
            for field in ("http_bind", "https_bind")):
        raise ValueError("Deployment requires an enabled relay with fixed ports")


def stage(state, binary, config_path, probe_url, ca_file=None,
          certificate=None, private_key=None):
    validate_url(probe_url)
    config_path = Path(config_path).absolute()
    config = read_json(config_path)
    cert = read_file(certificate or config_path.parent / config["certificate"])
    key = read_file(private_key or config_path.parent / config["private_key"], private=True)
    # Store the exact leaf served by this release; never accept an old certificate
    # or another relay behind a load balancer as proof of this deployment.
    end = cert.find(b"-----END CERTIFICATE-----")
    if end < 0:
        raise ValueError("Certificate is missing")
    leaf = ssl.PEM_cert_to_DER_cert(cert[:end + len(b"-----END CERTIFICATE-----")].decode("ascii"))
    release = uuid.uuid4().hex
    directory = state / "releases" / release
    directory.mkdir(mode=0o700)
    try:
        atomic_file(directory / "relay.crt", cert)
        atomic_file(directory / "relay.key", key)
        config.update(certificate="relay.crt", private_key="relay.key")
        write_json(directory / "relay.json", config)
        if ca_file:
            atomic_file(directory / "ca.crt", read_file(ca_file))
        write_json(directory / "deployment.json", {
            "probe_url": probe_url,
            "certificate_sha256": hashlib.sha256(leaf).hexdigest(),
            "custom_ca": bool(ca_file),
        })
        preflight(binary, directory)
        sync_directory(directory)
        sync_directory(directory.parent)
    except BaseException:
        # Only this newly allocated directory belongs to this failed staging call.
        for path in directory.iterdir():
            path.unlink()
        directory.rmdir()
        raise
    return release


def validate_tls(directory):
    """Authenticate the staged TLS identity without opening a listener."""
    record = read_json(directory / "deployment.json")
    target = validate_url(record["probe_url"])
    client_context = ssl.create_default_context(
        cafile=str(directory / "ca.crt") if record["custom_ca"] else None)
    server_context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    server_context.load_cert_chain(
        str(directory / "relay.crt"), str(directory / "relay.key"), password=lambda: "")
    client_input, client_output = ssl.MemoryBIO(), ssl.MemoryBIO()
    server_input, server_output = ssl.MemoryBIO(), ssl.MemoryBIO()
    client = client_context.wrap_bio(
        client_input, client_output, server_hostname=target.hostname)
    server = server_context.wrap_bio(server_input, server_output, server_side=True)
    completed = set()
    while len(completed) != 2:
        for endpoint in (client, server):
            if endpoint not in completed:
                try:
                    endpoint.do_handshake()
                    completed.add(endpoint)
                except ssl.SSLWantReadError:
                    pass
        transferred = False
        for output, incoming in ((client_output, server_input), (server_output, client_input)):
            data = output.read()
            if data:
                incoming.write(data)
                transferred = True
        if not transferred and len(completed) != 2:
            raise ValueError("Offline TLS validation could not complete")


def renewal_release(state, binary, certificate, private_key):
    if (state / "pending.json").exists():
        raise ValueError("Unfinished deployment requires offline recovery before renewal")
    old = current(state)
    directory = release_path(state, old)
    record = read_json(directory / "deployment.json")
    target = stage(state, binary, directory / "relay.json", record["probe_url"],
                   directory / "ca.crt" if record["custom_ca"] else None,
                   certificate, private_key)
    validate_tls(release_path(state, target))
    return old, target


def renew(state, binary, certificate, private_key, offline=False):
    if not offline:
        old, target = renewal_release(state, binary, certificate, private_key)
        return control(state, {"op": "apply", "release": target, "expected": old})
    # The supervisor holds this same lock throughout its lifetime. Do not infer
    # that it stopped from a missing, stale, or temporarily unavailable socket.
    with exclusive(state):
        old, target = renewal_release(state, binary, certificate, private_key)
        pending(state, old, target)
        activate(state, target)
        write_json(state / "previous.json", {"release": old})
        clear_pending(state)
        return {"release": target, "offline": True}


def probe(directory, timeout=DEADLINE):
    record = read_json(directory / "deployment.json")
    target = validate_url(record["probe_url"])
    context = ssl.create_default_context(
        cafile=str(directory / "ca.crt") if record["custom_ca"] else None)
    connection = http.client.HTTPSConnection(target.hostname, target.port or 443,
                                              timeout=timeout, context=context)
    try:
        connection.connect()
        fingerprint = hashlib.sha256(connection.sock.getpeercert(binary_form=True)).hexdigest()
        if fingerprint != record["certificate_sha256"]:
            raise ValueError("Health probe reached a different certificate")
        connection.request("GET", "/healthz", headers={"Connection": "close"})
        response = connection.getresponse()
        body = response.read(4097)
        if response.status != 200 or len(body) > 4096 or json.loads(body).get("status") != "ok":
            raise ValueError("Relay network health probe failed")
    finally:
        connection.close()
    return {"healthy": True}


def approved(state, release):
    return set(read_json(release_path(state, release) / "relay.json")["approved"])


def check_rollback(state, old, target):
    if not approved(state, target).issubset(approved(state, old)):
        raise ValueError("Rollback would restore admission; stage an explicit policy change instead")


def pending(state, old, new):
    write_json(state / "pending.json", {"old": old, "new": new})


def clear_pending(state):
    (state / "pending.json").unlink(missing_ok=True)
    sync_directory(state)


class Child:
    """Read acknowledged generations from the existing relay signal/report API."""

    def __init__(self, binary, state):
        self.process = subprocess.Popen(
            [binary, "relay", "serve", str(state / "current" / "relay.json")],
            stdout=subprocess.PIPE, bufsize=0)
        self.selector = selectors.DefaultSelector()
        self.selector.register(self.process.stdout, selectors.EVENT_READ)
        self.buffer = b""

    def health(self, notify=True):
        if notify:
            self.process.send_signal(signal.SIGUSR1)
        end = time.monotonic() + DEADLINE
        while True:
            while b"\n" in self.buffer:
                line, self.buffer = self.buffer.split(b"\n", 1)
                report = json.loads(line)
                print(json.dumps(report), flush=True)
                if "running" in report:
                    if not report["running"]:
                        raise ValueError("Relay is not running")
                    return report
            remaining = end - time.monotonic()
            if remaining <= 0 or not self.selector.select(remaining):
                raise TimeoutError("Relay did not acknowledge health before the deadline")
            data = os.read(self.process.stdout.fileno(), 65536)
            if not data:
                raise ValueError("Relay stopped before acknowledging health")
            self.buffer += data
            if len(self.buffer) > LIMIT:
                raise ValueError("Relay report exceeds size limit")

    def reload(self, generation):
        self.process.send_signal(signal.SIGHUP)
        report = self.health(notify=False)
        if report["generation"] != generation + 1:
            raise ValueError("Relay rejected the deployment")
        return report

    def stop(self):
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=DEADLINE)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()
        self.selector.close()
        self.process.stdout.close()


def prepare_release(state, binary, target, expected):
    if current(state) != expected:
        raise ValueError("Active release changed; deployment was not applied")
    preflight(binary, release_path(state, target))
    active = read_json(release_path(state, expected) / "relay.json")
    candidate = read_json(release_path(state, target) / "relay.json")
    if any(candidate[field] != active[field] for field in ("http_bind", "https_bind")):
        raise ValueError("Listener changes require a separate relay instance")


def apply_release(state, binary, child, target, expected, rollback=False):
    old = current(state)
    if old != expected:
        raise ValueError("Active release changed; deployment was not applied")
    if (state / "pending.json").exists():
        raise ValueError("Unfinished deployment requires offline recovery")
    directory = release_path(state, target)
    prepare_release(state, binary, target, expected)
    if rollback:
        check_rollback(state, old, target)
    removed = not approved(state, old).issubset(approved(state, target))
    generation = child.health()["generation"]
    pending(state, old, target)
    try:
        activate(state, target)
        report = child.reload(generation)
        probe(directory)
    except Exception as error:
        if removed:
            # A rollback must not restore revoked admission, even when a network
            # probe fails after the new policy was applied successfully.
            child.stop()
            raise ValueError("Revocation deployment failed; relay stopped; recover the candidate offline") from error
        try:
            activate(state, old)
            generation = child.health()["generation"]
            child.reload(generation)
            probe(release_path(state, old))
            clear_pending(state)
        except Exception:
            child.stop()
            raise ValueError("Deployment and restoration failed; relay stopped; offline recovery required") from error
        raise ValueError("Deployment failed; previous configuration restored") from error
    write_json(state / "previous.json", {"release": old})
    clear_pending(state)
    return {"release": target, **report, "healthy": True}


def control(state, request):
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(DEADLINE * 6)
        client.connect(str(state / "control.sock"))
        client.sendall(json.dumps(request).encode() + b"\n")
        with client.makefile("rb") as stream:
            response = json.loads(stream.readline(LIMIT + 1))
    if "error" in response:
        raise ValueError(response["error"])
    return response


def receive(client):
    client.settimeout(DEADLINE)
    with client.makefile("rb") as stream:
        line = stream.readline(LIMIT + 1)
    if not line.endswith(b"\n") or len(line) > LIMIT:
        raise ValueError("Invalid control request")
    return json.loads(line)


def serve(state, binary):
    def stop(_signal, _frame):
        raise KeyboardInterrupt

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    with exclusive(state):
        if (state / "pending.json").exists():
            raise ValueError("Unfinished deployment; use recover before starting the relay")
        preflight(binary, release_path(state, current(state)))
        path = state / "control.sock"
        path.unlink(missing_ok=True)
        child = Child(binary, state)
        try:
            child.health(notify=False)
            probe(release_path(state, current(state)))
            with socket.socket(socket.AF_UNIX) as server, selectors.DefaultSelector() as events:
                server.bind(str(path))
                os.chmod(path, 0o600)
                server.listen(8)
                events.register(server, selectors.EVENT_READ)
                events.register(child.process.stdout, selectors.EVENT_READ)
                print(json.dumps({"ready": True, "release": current(state)}), flush=True)
                while child.process.poll() is None:
                    for key, _ in events.select():
                        if key.fileobj is child.process.stdout:
                            raise ValueError("Relay stopped or produced an unsolicited report")
                        client, _ = server.accept()
                        with client:
                            try:
                                request = receive(client)
                                operation = request["op"]
                                if operation == "status":
                                    report = child.health()
                                    probe(release_path(state, current(state)))
                                    result = {"release": current(state), **report, "healthy": True}
                                elif operation == "prepare":
                                    prepare_release(state, binary, request["release"], request["expected"])
                                    result = {"prepared": True}
                                elif operation in ("apply", "rollback"):
                                    result = apply_release(state, binary, child, request["release"],
                                                           request["expected"], operation == "rollback")
                                elif operation == "quarantine":
                                    old = current(state)
                                    if old != request["expected"]:
                                        raise ValueError("Active release changed; quarantine not applied")
                                    preflight(binary, release_path(state, request["release"]))
                                    pending(state, old, request["release"])
                                    activate(state, request["release"])
                                    child.stop()
                                    result = {"stopped": True, "recovery_required": True}
                                else:
                                    raise ValueError("Unknown control operation")
                            except (ValueError, OSError, KeyError, TypeError, subprocess.SubprocessError) as error:
                                result = {"error": str(error)}
                                if (state / "pending.json").exists():
                                    child.stop()
                            try:
                                client.sendall(json.dumps(result).encode() + b"\n")
                            except OSError:
                                pass  # A disconnected operator does not undo an applied policy.
        finally:
            child.stop()
            path.unlink(missing_ok=True)


def fleet(manifest):
    entries = read_json(manifest)
    if not isinstance(entries, list) or not entries:
        raise ValueError("Fleet manifest must contain at least one relay")
    nodes = []
    for entry in entries:
        state = state_directory(entry["state"])
        target = entry["release"]
        release_path(state, target)
        if any(node["state"] == state for node in nodes):
            raise ValueError("Fleet manifest contains duplicate state directories")
        status = control(state, {"op": "status"})
        nodes.append({"state": state, "target": target, "old": status["release"]})
    policies = [approved(node["state"], node["target"]) for node in nodes]
    if any(policy != policies[0] for policy in policies[1:]):
        raise ValueError("Fleet candidates must have the same approved endpoints")
    revocation = any(not approved(node["state"], node["old"]).issubset(policies[0]) for node in nodes)
    for node in nodes:
        control(node["state"], {"op": "prepare", "release": node["target"], "expected": node["old"]})
    applied = []
    attempted = []
    try:
        for node in nodes:
            attempted.append(node)
            control(node["state"], {"op": "apply", "release": node["target"], "expected": node["old"]})
            applied.append(node)
    except Exception as error:
        failures = 0
        if revocation:
            # Never roll back a revocation. Fence stale/unconfirmed nodes instead.
            for node in nodes:
                if node in applied:
                    continue
                try:
                    control(node["state"], {"op": "quarantine", "release": node["target"],
                                             "expected": node["old"]})
                except Exception:
                    failures += 1
            message = "Fleet revocation failed; confirmed nodes retain the new policy; remaining nodes were quarantined"
        else:
            # An apply may finish before its reply is lost. Include that node,
            # and use the expected release to avoid undoing a different change.
            for node in reversed(attempted):
                try:
                    control(node["state"], {"op": "rollback", "release": node["old"],
                                             "expected": node["target"]})
                except Exception:
                    try:
                        status = control(node["state"], {"op": "status"})
                        if status["release"] != node["old"]:
                            failures += 1
                    except Exception:
                        failures += 1
            message = "Fleet deployment failed; restoration was requested for changed nodes"
        if failures:
            message += f"; {failures} nodes could not be confirmed: isolate them before allowing traffic"
        raise ValueError(message) from error
    return {"healthy": True, "relays": len(nodes)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="terminal-engine-device")
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("stage", "renew", "serve", "bootstrap", "recover", "apply", "rollback", "health"):
        command = commands.add_parser(name)
        command.add_argument("state")
        if name == "stage":
            command.add_argument("config")
            command.add_argument("--probe-url", required=True)
            command.add_argument("--ca-file")
        if name == "renew":
            command.add_argument("--certificate", required=True)
            command.add_argument("--private-key", required=True)
            command.add_argument("--offline", action="store_true",
                                 help="Replace TLS while stopped; validate without opening listeners")
        if name in ("bootstrap", "recover", "apply", "rollback"):
            command.add_argument("release", nargs="?" if name == "rollback" else None)
    commands.add_parser("fleet").add_argument("manifest")
    args = parser.parse_args()
    os.umask(0o077)
    if args.command == "fleet":
        result = fleet(args.manifest)
    else:
        state = state_directory(args.state)
        if args.command == "stage":
            result = {"release": stage(state, args.binary, args.config, args.probe_url, args.ca_file)}
        elif args.command == "serve":
            serve(state, args.binary)
            return
        elif args.command == "health":
            result = control(state, {"op": "status"})
        elif args.command in ("bootstrap", "recover"):
            with exclusive(state):
                preflight(args.binary, release_path(state, args.release))
                if args.command == "bootstrap":
                    if (state / "current").exists() or (state / "pending.json").exists():
                        raise ValueError("Bootstrap requires an unused state directory")
                else:
                    if not (state / "pending.json").exists():
                        raise ValueError("No unfinished deployment to recover")
                    transaction = read_json(state / "pending.json")
                    check_rollback(state, transaction["new"], args.release)
                activate(state, args.release)
                clear_pending(state)
                result = {"release": args.release, "offline": True}
        elif args.command == "renew":
            result = renew(state, args.binary, args.certificate, args.private_key, args.offline)
        else:
            target = args.release or read_json(state / "previous.json")["release"]
            result = control(state, {"op": args.command, "release": target,
                                     "expected": current(state)})
    print(json.dumps(result), flush=True)


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        pass
    except (ValueError, OSError, KeyError, TypeError, subprocess.SubprocessError) as error:
        print(f"relay deployment: {error}", file=sys.stderr)
        sys.exit(1)
