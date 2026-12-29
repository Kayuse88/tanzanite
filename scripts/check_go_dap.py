"""Exercise Host and Go breakpoints with the Zed adapter, LLDB DAP and Delve.

Requires Python 3.11+, Go 1.22+ and dlv (or TANZANITE_DLV_PATH).
The fixture is also used by the VS Code extension host tests.
"""

import argparse
import asyncio
import json
import shutil
import tempfile
from pathlib import Path

from check_dap import ROOT, profiles
from check_polyglot_dap import exercise, write_sources


def fixture(root):
    (root / "src").mkdir()
    (root / "go-service").mkdir()
    (root / "go-service/go.mod").write_text("module example.com/worker\n\ngo 1.22\n")
    # A prerequisite must exit on its own, without a Delve session.
    (root / "go-service/setup").mkdir()
    (root / "go-service/setup/main.go").write_text("package main\nfunc main() {}\n")
    shutil.copyfile(ROOT / "Cargo.lock", root / "Cargo.lock")
    sdk = json.dumps(str(ROOT / "crates/tanzanite"))
    (root / "Cargo.toml").write_text(f"""
[workspace]
[package]
name = "{root.name}"
version = "0.1.0"
edition = "2021"
[dependencies]
tanzanite = {{ path = {sdk}, features = ["go"] }}
tokio = {{ version = "1", features = ["rt-multi-thread", "macros"] }}
""")
    return write_sources(root, {
        "host": ("src/main.rs", """
use tanzanite::Host;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let host = Host::new();
    let setup = host.add_go_app("setup", "go-service/setup")?.run_to_completion(); // BREAK
    host.add_go_app("worker", "go-service")?.wait_completion(setup);
    host.run().await?;
    Ok(())
}
"""),
        "worker": ("go-service/main.go", """
package main

import (
    "fmt"
    "time"
)

func main() {
    item := 42
    fmt.Println(item) // BREAK
    for {
        time.Sleep(time.Second)
    }
}
"""),
    })


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runtime", choices=["rust", "microsoft"], default="rust")
    options = parser.parse_args()
    adapter, _ = profiles(None, "zed", options.runtime)
    with tempfile.TemporaryDirectory(prefix="tz-go-") as temporary:
        root = Path(temporary).resolve()
        asyncio.run(exercise(root, options.runtime, adapter, fixture(root)))
    print(f"Go DAP smoke test passed ({options.runtime})")
