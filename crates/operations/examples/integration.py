#!/usr/bin/env python3
"""Real CLI JSON-lines or MCP stdio exchange using only Python's standard library."""
import argparse
import asyncio
import json
from pathlib import Path


class Connection:
    def __init__(self, binary, surface, grants):
        self.command = [binary]
        for grant in grants:
            self.command.extend(["--allow", grant])
        self.command.append("batch" if surface == "cli" else "mcp")
        self.surface = surface
        self.request_id = 0

    async def __aenter__(self):
        self.process = await asyncio.create_subprocess_exec(
            *self.command, stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE, limit=1024 * 1024,
        )
        try:
            if self.surface == "mcp":
                await self.rpc("initialize", {
                    "protocolVersion": "2024-11-05", "capabilities": {},
                    "clientInfo": {"name": "terminal-engine-example", "version": "1"},
                })
                await self.write({"jsonrpc": "2.0", "method": "notifications/initialized"})
                tools = await self.rpc("tools/list", {})
                names = {tool["name"] for tool in tools["tools"]}
                if not {"spawn", "send", "wait", "observe"} <= names:
                    raise RuntimeError("required MCP tools are absent")
            return self
        except BaseException:
            await self.__aexit__(None, None, None)
            raise

    async def __aexit__(self, *_):
        self.process.stdin.close()
        try:
            await asyncio.wait_for(self.process.wait(), 3)
        except (asyncio.TimeoutError, asyncio.CancelledError):
            self.process.kill()
            await self.process.wait()
            raise
        if self.process.returncode:
            raise RuntimeError(f"host exited with {self.process.returncode}")

    async def write(self, value):
        self.process.stdin.write((json.dumps(value) + "\n").encode())
        await asyncio.wait_for(self.process.stdin.drain(), 5)

    async def read(self):
        line = await asyncio.wait_for(self.process.stdout.readline(), 5)
        if not line:
            raise RuntimeError("host closed before replying")
        return json.loads(line)

    async def rpc(self, method, params):
        self.request_id += 1
        request_id = self.request_id
        await self.write({"jsonrpc": "2.0", "id": request_id,
                          "method": method, "params": params})
        # Notifications need no reply. One deadline bounds all response traffic.
        async with asyncio.timeout(5):
            while True:
                response = await self.read()
                if "id" not in response:
                    continue
                if response["id"] != request_id:
                    raise RuntimeError(f"unexpected response ID: {response}")
                if "error" in response:
                    raise RuntimeError(f"JSON-RPC error: {response['error']}")
                return response["result"]

    async def call(self, tool, arguments, *, denied=False):
        if self.surface == "cli":
            await self.write({"tool": tool, "arguments": arguments})
            response = await self.read()
            failed = not response["ok"]
            result = response["error" if failed else "result"]
        else:
            response = await self.rpc("tools/call", {"name": tool, "arguments": arguments})
            failed = response.get("isError", False)
            result = response["structuredContent"]
        if denied:
            if not failed or result.get("code") != "permission_denied":
                raise RuntimeError(f"expected permission denial: {result}")
        elif failed:
            raise RuntimeError(f"operation failed; do not retry uncertain input: {result}")
        return result


async def run(binary, surface):
    program_field = "executable" if surface == "cli" else "program"
    session_field = "session" if surface == "cli" else "id"
    # A separate unprivileged host proves that discovery grants no spawn authority.
    async with Connection(binary, surface, []) as connection:
        await connection.call("spawn", {program_field: "/bin/echo", "args": ["denied"]}, denied=True)
    # Only the fixed example needs these two grants. No all-control grant is used.
    async with Connection(binary, surface, ["spawn", "send"]) as connection:
        spawned = await connection.call("spawn", {
            program_field: "/bin/sh",
            "args": ["-c", "IFS= read -r value; printf 'EXAMPLE:%s\\n' \"$value\""],
        })
        session = {session_field: spawned["session"]["id"]}
        await connection.call("resize", dict(session, columns=90, rows=30), denied=True)
        await connection.call("send", dict(session, text="ready\n"))
        finished = await connection.call("wait", dict(session, condition="exited", timeout_ms=3000))
        if (finished["session"]["alive"] or finished["session"]["exit_code"] != 0
                or not finished["output_drained"]
                or "EXAMPLE:ready" not in finished["visible_text"].splitlines()):
            raise RuntimeError(f"missing output or drained zero exit: {finished}")
        print(f"PASS {surface}: permission denial, spawn, send, output, drained exit")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path,
                        help="trusted locally built terminal-engine-operations executable")
    parser.add_argument("--surface", required=True, choices=["cli", "mcp"])
    options = parser.parse_args()
    asyncio.run(run(str(options.binary.resolve()), options.surface))


if __name__ == "__main__":
    main()
