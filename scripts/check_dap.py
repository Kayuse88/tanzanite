"""Test editor extensions with --extension, or the built CLI. Add --attach to debug web."""

import argparse
import asyncio
from http.client import HTTPConnection
import json
import os
import signal
import subprocess
import tempfile
import time
from contextlib import asynccontextmanager, closing, suppress
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
EXAMPLE = ROOT / "examples/hello-http"
MANIFEST = ["--manifest-path", str(EXAMPLE / "Cargo.toml")]


class Client:
    def __init__(self, process):
        self.process = process
        self.seq = 0
        self.pending = {}

    async def send(self, command, **arguments):
        self.seq += 1
        data = json.dumps(dict(seq=self.seq, type="request", command=command,
                               arguments=arguments)).encode()
        self.process.stdin.write(f"Content-Length: {len(data)}\r\n\r\n".encode() + data)
        await self.process.stdin.drain()
        return self.seq

    async def receive(self, key):
        # LLDB may emit initialized before answering launch or attach.
        stream = self.process.stdout
        while key not in self.pending:
            header = await stream.readuntil(b"\r\n\r\n")
            size = int(header.split(b":", 1)[1].splitlines()[0])
            packet = json.loads(await stream.readexactly(size))
            body = packet.get("body") or {}
            if packet["type"] == "response":
                if not packet["success"]:
                    raise RuntimeError(f"{packet['command']} failed: {packet.get('message')}")
                self.pending[packet["request_seq"]] = body
            elif packet.get("event") in ("initialized", "stopped"):
                self.pending[packet["event"]] = body
        return self.pending.pop(key)

    async def request(self, command, **arguments):
        return await self.receive(await self.send(command, **arguments))

    async def configure(self, profile, source, marker, **arguments):
        await self.request("initialize", adapterID=profile.get("adapter", profile.get("type")), pathFormat="path",
                           linesStartAt1=True, columnsStartAt1=True)
        start = await self.send(profile["request"], **profile, **arguments)
        await self.receive("initialized")
        lines = source.read_text(encoding="utf-8").splitlines()
        self.line = next(n for n, line in enumerate(lines, 1) if marker in line)
        self.source = source
        await self.request("setBreakpoints", source={"path": str(source)},
                           breakpoints=[{"line": self.line}])
        await self.request("configurationDone")
        await self.receive(start)

    async def check_breakpoint(self):
        stopped = await self.receive("stopped")
        assert stopped["reason"] == "breakpoint", stopped
        thread = stopped["threadId"]
        stack = await self.request("stackTrace", threadId=thread, levels=5)
        frame = stack["stackFrames"][0]
        assert Path(frame["source"]["path"]).samefile(self.source), frame
        assert frame["line"] == self.line, frame
        scopes = await self.request("scopes", frameId=frame["id"])
        ref = scopes["scopes"][0]["variablesReference"]
        variables = await self.request("variables", variablesReference=ref, count=5)
        assert isinstance(variables["variables"], list)
        print(f"Breakpoint and locals verified at {self.source.relative_to(ROOT)}:{self.line}")
        await self.request("continue", threadId=thread)


@asynccontextmanager
async def adapter(command, env):
    proc = await asyncio.create_subprocess_exec(
        *command, cwd=ROOT, env=env,
        stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
    )
    client = Client(proc)
    try:
        yield client
        await client.request("disconnect")
    except BaseException:
        with suppress(Exception):
            await asyncio.wait_for(client.request("disconnect"), 5)
        raise
    finally:
        proc.stdin.close()
        try:
            await asyncio.wait_for(proc.wait(), 10)
        except asyncio.TimeoutError:
            proc.kill()
            await proc.wait()
    assert proc.returncode == 0, proc.returncode


def resources(cli, env, sessions):
    if cli:
        result = subprocess.run([cli, "ps", "--json", *MANIFEST], cwd=ROOT,
                                env=env, capture_output=True, timeout=10)
        return json.loads(result.stdout) if result.returncode == 0 else []
    # Query the Host directly. The extension path must work without a built CLI.
    session = json.loads(next(sessions.glob("*.json")).read_text())
    assert session["address"].startswith("127.0.0.1:")
    with closing(HTTPConnection(session["address"], timeout=5)) as http:
        http.request("GET", "/v1/resources", headers={"Authorization": "Bearer " + session["token"]})
        response = http.getresponse()
        assert response.status == 200, response.status
        return json.loads(response.read())


async def wait_for_web(cli, env, sessions):
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        if any(sessions.glob("*.json")):
            for row in resources(cli, env, sessions):
                if row["name"] == "web" and row.get("health") == "Healthy":
                    return row
        await asyncio.sleep(0.25)
    raise TimeoutError("web did not become healthy")


def profiles(cli, editor, backend):
    if not cli:
        extension = ROOT / "extensions" / editor
        if editor == "vscode":
            adapter = extension / "dist/adapter.js"
            if not adapter.is_file():
                raise RuntimeError("Run npm ci and npm run build in extensions/vscode first")
            command = ["node", str(adapter)]
            configs = json.loads((extension / "examples/launch.json").read_text())["configurations"]
        else:
            output = subprocess.check_output([
                "cargo", "build", "--locked", "--profile=bundled", "--message-format=json-render-diagnostics",
                "--manifest-path", str(extension / "adapter/Cargo.toml"),
            ], cwd=ROOT, text=True)
            adapter = next((msg["executable"] for msg in map(json.loads, output.splitlines())
                            if msg.get("executable") and msg["target"]["name"] == "tanzanite-zed-adapter"), None)
            if not adapter:
                raise RuntimeError("Cargo did not report the Zed adapter executable")
            command = [adapter]
            configs = json.loads((extension / "examples/debug.json").read_text())
        configs[0]["runtime"] = backend
        return command, configs
    files = json.loads(subprocess.check_output([
        cli, "dap", "setup", editor, "--resource", "web", *MANIFEST,
        "--runtime", backend, "--print"
    ], cwd=ROOT))
    if editor == "vscode":
        configs = files[".vscode/launch.json"]["configurations"]
        command = [configs[0]["debugAdapterExecutable"], *configs[0]["debugAdapterArgs"]]
    else:
        settings = files[".zed/settings.json"]["dap"]["CodeLLDB"]
        command = [settings["binary"], *settings["args"]]
        configs = files[".zed/debug.json"]
    return command, configs


async def check(cli, attach, runtime, editor, backend):
    env = dict(os.environ, TANZANITE_RUNTIME_DIR=str(runtime), TANZANITE_DASHBOARD_OPEN="0")
    sessions = runtime / "sessions"
    web = None
    try:
        command, configs = profiles(cli, editor, backend)
        async with adapter(command, env) as host:
            await host.configure(configs[0], EXAMPLE / "src/main.rs",
                                 "host.add_rust_app", env={"TANZANITE_DASHBOARD": "0"})
            await host.check_breakpoint()
            web = await wait_for_web(cli, env, sessions)
            address = web["endpoints"]["http"]
            if attach:
                async with adapter(command, env) as app:
                    await app.configure(configs[2], EXAMPLE / "web/src/main.rs",
                                        'println!("GET /")')
                    with closing(HTTPConnection(address, timeout=15)) as http:
                        http.request("GET", "/")
                        await app.check_breakpoint()
                        assert http.getresponse().read() == b"Hello from Tanzanite!\n"
                assert (await wait_for_web(cli, env, sessions))["pid"] == web["pid"]
            with closing(HTTPConnection(address, timeout=5)) as http:
                http.request("GET", "/")
                assert http.getresponse().read() == b"Hello from Tanzanite!\n"
        for _ in range(100):
            if not any(sessions.glob("*.json")):
                break
            await asyncio.sleep(0.1)
        assert not any(sessions.glob("*.json")), "Host session survived disconnect"
    finally:
        # A force-killed Host may leave its worker in a separate process group.
        if web and os.name == "posix":
            pid = web["pid"]
            name = subprocess.run(["ps", "-p", str(pid), "-o", "comm="], timeout=5,
                                  capture_output=True, text=True).stdout.strip()
            if Path(name).name == "hello-web":
                with suppress(ProcessLookupError):
                    os.kill(pid, signal.SIGTERM)
                raise RuntimeError("web survived Host disconnect")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, default=ROOT / "target/debug/tanzanite")
    parser.add_argument("--extension", action="store_true")
    parser.add_argument("--attach", action="store_true")
    parser.add_argument("--editor", choices=["vscode", "zed"], default="vscode")
    parser.add_argument("--runtime", choices=["rust", "microsoft"], default="rust")
    options = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        cli = None if options.extension else options.cli.resolve()
        asyncio.run(asyncio.wait_for(check(cli, options.attach,
                                           Path(temp).resolve(), options.editor, options.runtime), 240))
    print("DAP smoke test passed")
