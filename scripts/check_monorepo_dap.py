"""Exercise Zed DAP breakpoints after Turbo builds a shared pnpm dependency.

Requires Python 3.11+, LLDB DAP, Node.js, pnpm 12, Turbo 2.10+ and the
standalone vscode-js-debug server. Set TANZANITE_TEST_TURBO to the Turbo
binary if it isn't on PATH and TANZANITE_JS_DEBUG_DAP to dapDebugServer.js.
The workspace only depends on local packages.
"""

import argparse
import asyncio
import json
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

from check_dap import ROOT, profiles
from check_polyglot_dap import exercise, write_sources


def package(directory, name, **fields):
    directory.mkdir(exist_ok=True, parents=True)
    (directory / "package.json").write_text(json.dumps({
        "name": f"@sample/{name}", "version": "1.0.0", "private": True, **fields,
    }))


def fixture(root):
    pnpm = "pnpm.exe" if os.name == "nt" else "pnpm"
    version = subprocess.check_output([pnpm, "--version"], cwd=root, text=True, timeout=30).strip()
    package(root, "workspace", packageManager=f"pnpm@{version}",
            scripts={"preinstall": "node record.cjs"})
    (root / "pnpm-workspace.yaml").write_text("packages:\n  - packages/*\n")
    (root / "turbo.json").write_text(json.dumps({"tasks": {
        "build": {"cache": False},
        "dev": {"dependsOn": ["^build"], "persistent": True, "cache": False},
    }}))
    package(root / "packages/shared", "shared", scripts={"build": "node ../../record.cjs"})
    # Stop immediately in the wrong file if a prerequisite steals the debugger.
    (root / "record.cjs").write_text(r"""
if (require("node:inspector").url()) debugger;
require("node:fs").appendFileSync(__dirname + "/events", process.env.npm_lifecycle_event + "\n");
""")

    (root / "src").mkdir()
    shutil.copyfile(ROOT / "Cargo.lock", root / "Cargo.lock")
    sdk = json.dumps(str(ROOT / "crates/tanzanite"))
    (root / "Cargo.toml").write_text(f"""
[workspace]
[package]
name = "{root.name}"
version = "0.1.0"
edition = "2021"
[dependencies]
tanzanite = {{ path = {sdk}, features = ["turbo"] }}
tokio = {{ version = "1", features = ["rt-multi-thread", "macros"] }}
""")
    sources = {"host": ("src/main.rs", """
use tanzanite::Host;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let host = Host::new();
    let mut frontend = host.add_turbo_workspace("frontend", ".")?.install(); // BREAK
    if let Some(path) = std::env::var_os("TANZANITE_TEST_TURBO") {
        frontend = frontend.executable(path);
    }
    frontend.add_app("web", "@sample/web")?;
    frontend.add_app("api", "@sample/api")?;
    host.run().await?;
    Ok(())
}
""")}
    for name in ("api", "web"):
        package(root / "packages" / name, name, dependencies={"@sample/shared": "workspace:*"},
                scripts={"dev": "node server.cjs"})
        sources[name] = (f"packages/{name}/server.cjs", """
const item = 42;
console.log(item); // BREAK
setInterval(() => {}, 500);
""")

    # Provide a lockfile for frozen installs without installing the shared package.
    subprocess.run([pnpm, "install", "--offline", "--lockfile-only", "--ignore-scripts"],
                   cwd=root, check=True, timeout=60)
    return write_sources(root, sources)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runtime", choices=["rust", "microsoft"], default="rust")
    options = parser.parse_args()
    if turbo := os.getenv("TANZANITE_TEST_TURBO"):
        os.environ["TANZANITE_TEST_TURBO"] = str(Path(turbo).resolve(strict=True))
    elif not shutil.which("turbo"):
        parser.error("Install Turbo or set TANZANITE_TEST_TURBO to the Turbo executable.")
    adapter, _ = profiles(None, "zed", options.runtime)
    with tempfile.TemporaryDirectory(prefix="tz-monorepo-") as temporary:
        root = Path(temporary).resolve()
        os.environ.update(PNPM_CONFIG_STORE_DIR=str(root / "store"), PNPM_CONFIG_OFFLINE="true",
                          TURBO_TELEMETRY_DISABLED="1")
        asyncio.run(exercise(root, options.runtime, adapter, fixture(root)))
        events = (root / "events").read_text().splitlines()
        assert events == ["preinstall", "build", "build", "build", "build"], events
    print(f"Monorepo DAP smoke test passed ({options.runtime})")
