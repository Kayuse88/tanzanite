"""Exercise Zed-style DAP child sessions against a temporary multilingual Host.

Requires Python 3.11+ with debugpy, Node.js, LLDB DAP and the standalone
vscode-js-debug server (set TANZANITE_JS_DEBUG_DAP to dapDebugServer.js).
Run the script once per --runtime. No editor, GUI or Tanzanite CLI is needed.
"""

import argparse
import asyncio
import importlib.util
import json
import os
import shutil
import sys
import tempfile
import time
from collections import defaultdict
from contextlib import AsyncExitStack, closing, suppress
from http.client import HTTPConnection
from pathlib import Path

from check_dap import Client, ROOT, profiles


def fixture(root):
    (root / "src").mkdir()
    (root / "api/src").mkdir(parents=True)
    shutil.copyfile(ROOT / "Cargo.lock", root / "Cargo.lock")
    sdk = json.dumps(str(ROOT / "crates/tanzanite"))
    # Keep source paths in DWARF specific to this run even when sharing target/.
    suffix = root.name.removeprefix("tz-polyglot-")
    (root / "Cargo.toml").write_text(f"""
[workspace]
members = ["api"]
resolver = "2"
[package]
name = "polyglot-test-host-{suffix}"
version = "0.1.0"
edition = "2021"
[dependencies]
tanzanite = {{ path = {sdk}, features = ["rust", "javascript", "python"] }}
tokio = {{ version = "1", features = ["rt-multi-thread", "macros"] }}
""")
    (root / "api/Cargo.toml").write_text(f"""
[package]
name = "polyglot-test-api-{suffix}"
version = "0.1.0"
edition = "2021"
""")
    sources = {
        "host": ("src/main.rs", """
use tanzanite::{Host, PythonProject};

#[tokio::main]
async fn main() {
    let host = Host::new();
    host.add_rust_app("api", "api/Cargo.toml"); // BREAK
    host.add_node_app("web", ".", "web.js").unwrap();
    let python = PythonProject::new(".").interpreter(std::env::var("TEST_PYTHON").unwrap());
    host.add_python_app("worker", python, "worker.py").unwrap();
    host.build().unwrap().run().await.unwrap();
}
"""),
        "api": ("api/src/main.rs", """
fn main() {
    let item = 42;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(300));
        println!("Item {item}"); // BREAK
    }
}
"""),
        "web": ("web.js", """
const item = 42;
console.log(item); // BREAK
setInterval(() => {}, 500);
"""),
        "worker": ("worker.py", """
import time
item = 42
print(item)  # BREAK
time.sleep(240)
"""),
    }
    return write_sources(root, sources)


def write_sources(root, sources):
    breakpoints = {}
    for name, (file, code) in sources.items():
        path = root / file
        path.write_text(code)
        line = next(i for i, text in enumerate(code.splitlines(), 1) if "BREAK" in text)
        breakpoints[name] = path, line
    return breakpoints


class Session(Client):
    def __init__(self, process, resource):
        super().__init__(process)
        self.resource = resource
        self.responses = defaultdict(asyncio.Queue)

    async def receive(self, key):
        return await self.responses[key].get()

    async def disconnect(self):
        proc = self.process
        if proc.returncode is None:
            # The original service may already have exited during a restart.
            with suppress(ConnectionError):
                await self.send("disconnect")
        proc.stdin.close()
        try:
            await asyncio.wait_for(proc.wait(), timeout=10)
        except TimeoutError:
            proc.kill()
            await proc.wait()

    async def pump(self, spawn_child):
        # A startDebugging reply is just an acknowledgment. Zed starts a
        # *new instance* of the same adapter with the supplied configuration.
        stream = self.process.stdout
        while True:
            try:
                header = await stream.readuntil(b"\r\n\r\n")
            except asyncio.IncompleteReadError:
                return
            size = next(int(line.split(b":", 1)[1]) for line in header.splitlines()
                        if line.lower().startswith(b"content-length:"))
            packet = json.loads(await stream.readexactly(size))
            body = packet.get("body") or {}
            if packet["type"] == "request":
                assert packet["command"] == "startDebugging", packet["command"]
                self.seq += 1
                reply = json.dumps(dict(seq=self.seq, type="response", request_seq=packet["seq"],
                                        command="startDebugging", success=True)).encode()
                self.process.stdin.write(f"Content-Length: {len(reply)}\r\n\r\n".encode() + reply)
                await self.process.stdin.drain()
                args = packet["arguments"]
                spawn_child(args["request"], args["configuration"])
            elif packet["type"] == "response":
                if not packet["success"]:
                    raise RuntimeError(f"{self.resource} {packet['command']}: {packet.get('message')}")
                self.responses[packet["request_seq"]].put_nowait(body)
            elif packet.get("event") in ("initialized", "stopped"):
                self.responses[packet["event"]].put_nowait(body)
            elif packet.get("event") == "output" and body.get("category") == "stderr":
                print(body.get("output", ""), file=sys.stderr, end="")

    async def check(self, command, config, sources, seen):
        await self.request("initialize", clientID="zed", adapterID="Tanzanite", pathFormat="path",
                           supportsStartDebuggingRequest=True, linesStartAt1=True, columnsStartAt1=True)
        launch = await self.send(command, **config)
        await self.receive("initialized")
        # Like Zed, send the workspace's breakpoints to every child adapter.
        for path, number in sources.values():
            await self.request("setBreakpoints", source={"path": str(path)},
                               breakpoints=[{"line": number}])
        await self.request("configurationDone")
        await self.receive(launch)
        if self.resource not in sources:
            return
        source, line = sources[self.resource]
        stopped = await self.receive("stopped")
        thread = stopped["threadId"]
        assert stopped["reason"] == "breakpoint", (self.resource, stopped["reason"])
        stack = await self.request("stackTrace", threadId=thread, levels=5)
        frame = stack["stackFrames"][0]
        assert Path(frame["source"]["path"]).samefile(source) and frame["line"] == line, frame
        scopes = await self.request("scopes", frameId=frame["id"])
        ref = scopes["scopes"][0]["variablesReference"]
        variables = await self.request("variables", variablesReference=ref, count=10)
        assert isinstance(variables["variables"], list)
        if self.resource != "host":
            assert any(v["name"] == "item" and v["value"] == "42"
                       for v in variables["variables"]), self.resource
        await self.request("setBreakpoints", source={"path": str(source)}, breakpoints=[])
        await self.request("continue", threadId=thread)
        print(f"{self.resource} breakpoint verified at {source.name}:{line}", flush=True)
        seen.put_nowait((self.resource, config.get("__tanzaniteTarget")))


def restart(sessions, runtime, resource):
    session = json.loads(next(sessions.glob("*.json")).read_text())
    assert session["address"].startswith("127.0.0.1:")
    headers = {"Authorization": "Bearer " + session["token"]}
    with closing(HTTPConnection(session["address"], timeout=30)) as http:
        # A breakpoint can be hit before the Host starts accepting controls.
        for _ in range(100):
            http.request("GET", "/v1/resources", headers=headers)
            response = http.getresponse()
            response.read()
            assert response.status == 200, response.status
            assert response.headers["x-tanzanite-runtime"] == runtime
            if response.headers["x-tanzanite-ready"] == "true":
                break
            time.sleep(0.1)
        else:
            raise RuntimeError("Host is not accepting controls")
        http.request("POST", f"/v1/resources/{resource}/restart", headers=headers)
        response = http.getresponse()
        assert 200 <= response.status < 300, (response.status, response.read())


async def exercise(root, runtime, cmd, sources=None):
    if sources is None:
        sources = fixture(root)
    sessions = root / "run/sessions"
    env = dict(os.environ, TANZANITE_RUNTIME_DIR=str(root / "run"))
    if "CARGO_TARGET_DIR" in env:
        env["CARGO_TARGET_DIR"] = str(Path(env["CARGO_TARGET_DIR"]).resolve())
    seen = asyncio.Queue()
    peers = []
    tasks = set()
    async with AsyncExitStack() as cleanup, asyncio.TaskGroup() as group:
        def spawn(command, config, name=None):
            label = name or config.get("resource", "host")
            print(f"Starting {label} ({command})", flush=True)
            tasks.add(group.create_task(connect(command, config, label)))

        async def connect(command, config, name):
            proc = await asyncio.create_subprocess_exec(
                *cmd, env=env, cwd=root, stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE)
            peer = Session(proc, name)
            peers.append(peer)
            cleanup.push_async_callback(peer.disconnect)
            tasks.add(group.create_task(peer.pump(spawn)))
            await peer.check(command, config, sources, seen)

        host_env = {"TANZANITE_DASHBOARD": "0", "TEST_PYTHON": sys.executable}
        spawn("launch", {"runtime": runtime, "env": host_env}, "coordinator")
        hits = {}
        missing = set(sources)
        try:
            async with asyncio.timeout(240):
                while missing:
                    name, instance = await seen.get()
                    assert name not in hits, f"duplicate breakpoint in {name}"
                    hits[name] = instance
                    missing.remove(name)
                for resource in reversed(sources):
                    if resource == "host":
                        continue
                    missing = {f"restarted {resource}"}
                    print(f"Restarting {resource}", flush=True)
                    await asyncio.to_thread(restart, sessions, runtime, resource)
                    name, instance = await seen.get()
                    assert name == resource and instance != hits[name], f"{resource} did not reattach"
        except TimeoutError as error:
            raise TimeoutError(f"Missing breakpoints for {sorted(missing)}") from error
        # The JS parent delegates the breakpoint to a nested target. Its
        # request loop remains active until the child session ends.
        for task in tasks:
            task.cancel()
    for peer in peers:
        assert peer.process.returncode == 0, (peer.resource, peer.process.returncode)
    for _ in range(100):
        if not any(sessions.glob("*.json")):
            break
        await asyncio.sleep(0.1)
    assert not any(sessions.glob("*.json")), "Host session survived disconnect"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runtime", choices=["rust", "microsoft"], default="rust")
    options = parser.parse_args()
    if importlib.util.find_spec("debugpy") is None:
        parser.error("Run this script using a Python interpreter with debugpy installed.")
    adapter, _ = profiles(None, "zed", options.runtime)
    with tempfile.TemporaryDirectory(prefix="tz-polyglot-") as temporary:
        asyncio.run(exercise(Path(temporary).resolve(), options.runtime, adapter))
    print(f"Polyglot DAP smoke test passed ({options.runtime})")
