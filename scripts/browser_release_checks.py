"""Bounded consumer checks of the exact unpacked browser release artifacts."""

import base64
import contextlib
import hashlib
import http.client
import json
import os
from pathlib import Path
import selectors
import shutil
import signal
import socket
import struct
import subprocess
import tarfile
import tempfile
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
SDK_CHECKS = ("replay.mjs", "input.mjs", "local.mjs", "delta.mjs", "packed.mjs")


def check_sdk(archive):
    """Use existing contracts with imports rooted only in the unpacked npm payload."""
    with tempfile.TemporaryDirectory(prefix="terminal-engine-sdk-check-") as temporary:
        root = Path(temporary)
        with tarfile.open(archive, "r:gz") as package:
            package.extractall(root, filter="data")
        checks = root / "package/checks"
        checks.mkdir()
        for name in SDK_CHECKS:
            shutil.copyfile(ROOT / "crates/wasm/checks" / name, checks / name)
            subprocess.run(["node", str(checks / name)], cwd=root / "package", check=True, timeout=20)


def _require(condition, message):
    if not condition:
        raise ValueError(message)


class Peer:
    """A bounded RFC 6455 test client; it never accepts remote endpoints."""

    def __init__(self, address, origin, deadline):
        self.deadline = deadline
        self.last_frame = None
        self.socket = socket.create_connection(address, timeout=self.remaining())
        self.reader = self.socket.makefile("rb")
        try:
            key = base64.b64encode(os.urandom(16)).decode()
            host = f"{address[0]}:{address[1]}"
            self.socket.sendall((f"GET /attach HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\n"
                                 f"Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n"
                                 "Sec-WebSocket-Version: 13\r\n\r\n").encode())
            response = self.reader.readline(4096)
            self.status = int(response.split()[1])
            headers = {}
            for _ in range(64):
                line = self.reader.readline(4096)
                if line == b"\r\n":
                    break
                _require(line.endswith(b"\r\n") and b":" in line, "Invalid host HTTP response")
                name, value = line.split(b":", 1)
                headers[name.lower()] = value.strip()
            else:
                raise ValueError("Host HTTP response exceeds header bound")
            if self.status == 101:
                expected = base64.b64encode(hashlib.sha1(
                    (key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest())
                _require(headers.get(b"sec-websocket-accept") == expected, "Invalid host WebSocket upgrade")
        except BaseException:
            self.close()
            raise

    def remaining(self):
        remaining = self.deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("Browser host protocol deadline exceeded")
        return remaining

    def close(self):
        self.reader.close()
        self.socket.close()

    def send(self, value, opcode=1):
        payload = json.dumps(value).encode() if opcode == 1 else value
        mask = os.urandom(4)
        size = len(payload)
        header = bytes([0x80 | opcode, 0x80 | size]) if size < 126 else bytes([0x80 | opcode, 0xfe]) + struct.pack("!H", size)
        self.socket.settimeout(self.remaining())
        self.socket.sendall(header + mask + bytes(byte ^ mask[index % 4] for index, byte in enumerate(payload)))

    def read(self, size):
        self.socket.settimeout(self.remaining())
        value = self.reader.read(size)
        if len(value) != size:
            raise EOFError("Browser host closed its connection")
        return value

    def next(self):
        while True:
            first, second = self.read(2)
            _require(first & 0x80 and not first & 0x70 and not second & 0x80, "Invalid host WebSocket frame")
            size = second & 127
            if size == 126:
                size = struct.unpack("!H", self.read(2))[0]
            elif size == 127:
                size = struct.unpack("!Q", self.read(8))[0]
            _require(size <= 1024 * 1024, "Host frame exceeds consumer check bound")
            payload = self.read(size)
            opcode = first & 15
            if opcode == 9:
                self.send(payload, 10)
                continue
            if opcode == 8:
                raise EOFError("Browser host closed its connection")
            _require(opcode == 1, "Host sent a non-text message")
            value = json.loads(payload)
            if value.get("type") == "frame":
                self.last_frame = value
                self.send({"type": "ack"})
            return value

    def until(self, predicate):
        if self.last_frame is not None and predicate(self.last_frame):
            return self.last_frame
        while True:
            value = self.next()
            if predicate(value):
                return value


def check_host(binary):
    """Exercise the shipped bundled binary, without Cargo, a browser, or internet access."""
    binary = Path(binary).resolve()
    deadline = time.monotonic() + 10
    with tempfile.TemporaryDirectory(prefix="terminal-engine-host-check-") as temporary:
        root = Path(temporary)
        token = os.urandom(32).hex()
        token_file = root / "token"
        token_file.write_text(token)
        token_file.chmod(0o600)
        command = [str(binary), "--token-file", str(token_file), "--max-message-bytes", "1024",
                   "--max-input-bytes", "64", "--max-pending-inputs", "4", "--max-receipts", "8",
                   "--max-columns", "100", "--max-rows", "50", "--max-frame-bytes", "1048576",
                   "--", "/bin/sh", "-c",
                   "stty -echo; printf READY; while IFS= read -r line; do printf 'RECEIVED:%s\\n' \"$line\"; done"]
        with (root / "stderr").open("wb") as errors:
            process = subprocess.Popen(command, cwd=root, stdout=subprocess.PIPE, stderr=errors,
                                       start_new_session=True)
            try:
                with selectors.DefaultSelector() as selector:
                    selector.register(process.stdout, selectors.EVENT_READ)
                    _require(selector.select(max(0, deadline - time.monotonic())), "Browser host did not start")
                    # Read a bounded line directly; readiness alone must not permit an unbounded readline.
                    line = bytearray()
                    while not line.endswith(b"\n"):
                        _require(selector.select(max(0, deadline - time.monotonic())), "Browser host startup timed out")
                        byte = os.read(process.stdout.fileno(), 1)
                        _require(byte and len(line) < 256, "Invalid browser host startup output")
                        line.extend(byte)
                import urllib.parse
                url = urllib.parse.urlsplit(line.decode().strip())
                _require(url.scheme == "http" and url.hostname == "127.0.0.1" and url.port,
                         "Browser host did not bind a loopback endpoint")
                address = (url.hostname, url.port)
                origin = f"http://127.0.0.1:{url.port}"
                connection = http.client.HTTPConnection(*address, timeout=max(.001, deadline - time.monotonic()))
                try:
                    for path, signature in (("/live.html", b"<"), ("/pkg/terminal_engine_wasm.js", b"export"),
                                            ("/pkg/terminal_engine_wasm_bg.wasm", b"\0asm")):
                        connection.request("GET", path)
                        response = connection.getresponse()
                        payload = response.read(16 * 1024 * 1024 + 1)
                        _require(response.status == 200 and len(payload) <= 16 * 1024 * 1024
                                 and signature in payload, f"Bundled host asset is missing: {path}")
                        _require(response.getheader("X-Content-Type-Options") == "nosniff"
                                 and response.getheader("Referrer-Policy") == "no-referrer",
                                 "Bundled host lost its privacy headers")
                    connection.request("GET", "/token")
                    response = connection.getresponse()
                    _require(response.status == 404, "Bundled host exposed its token file")
                    response.read(1024)
                finally:
                    connection.close()
                with contextlib.closing(Peer(address, "http://invalid.example", deadline)) as denied:
                    _require(denied.status == 403, "Host accepted a foreign origin")
                with contextlib.closing(Peer(address, origin, deadline)) as denied:
                    _require(denied.status == 101, "Host rejected its own origin")
                    denied.send({"type": "attach", "token": "invalid"})
                    _require(denied.next().get("message") == "authentication failed", "Host accepted an invalid token")
                with contextlib.closing(Peer(address, origin, deadline)) as peer:
                    peer.send({"type": "attach", "token": token})
                    limits = peer.until(lambda value: value.get("type") == "attached")["limits"]
                    _require(limits["maxInputBytes"] == 64 and limits["maxColumns"] == 100,
                             "Host did not apply its public protocol limits")
                    peer.until(lambda value: value.get("type") == "frame" and "READY" in value.get("ansi", ""))
                    peer.send({"type": "claim"})
                    peer.until(lambda value: value.get("type") == "writer" and value.get("active"))
                    peer.send({"type": "resize", "columns": 101, "rows": 24})
                    peer.until(lambda value: value.get("message") == "resize limit exceeded")
                    identifier = str(uuid.uuid4())
                    peer.send({"type": "input", "id": identifier, "seq": 1, "kind": "text", "text": "x" * 65})
                    rejected = peer.until(lambda value: value.get("type") == "receipt" and value.get("id") == identifier)
                    _require(rejected["status"] == "rejected", "Host accepted input beyond its byte limit")
                    for sequence, value in ((2, {"kind": "text", "text": "release-check"}),
                                            (3, {"kind": "key", "code": "Enter", "key": "Enter", "action": "press"})):
                        identifier = str(uuid.uuid4())
                        peer.send({"type": "input", "id": identifier, "seq": sequence, **value})
                        receipt = peer.until(lambda value: value.get("type") == "receipt"
                                             and value.get("id") == identifier and value.get("status") != "queued")
                        _require(receipt["status"] == "written", "Host failed to deliver PTY input")
                    peer.until(lambda value: value.get("type") == "frame"
                               and "RECEIVED:release-check" in value.get("ansi", ""))
                    token_file.unlink()
                    peer.until(lambda value: value.get("message") == "token revoked")
            finally:
                if process.poll() is None:
                    process.terminate()
                try:
                    process.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    os.killpg(process.pid, signal.SIGKILL)
                    process.wait(timeout=2)
                process.stdout.close()
            _require(process.returncode == 0, "Bundled browser host did not shut down cleanly")
