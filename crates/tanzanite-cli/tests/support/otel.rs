use std::{fs, path::Path};

use anyhow::Result;

use crate::support;

pub fn write_host(dir: &Path) -> Result<()> {
    let root = support::workspace_root();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/otel_host.rs");
    let manifest = format!(
        r#"[workspace]
[package]
name = "headless-otel-test"
version = "0.0.0"
edition = "2021"
[[bin]]
name = "headless-otel-test"
path = {}
[dependencies]
tokio = {{ version = "1", features = ["rt", "macros"] }}
reqwest = {{ version = "0.12", default-features = false, features = ["json"] }}
serde_json = "1"
tanzanite = {{ path = {} }}
"#,
        support::toml_path(&source)?,
        support::toml_path(&root.join("crates/tanzanite"))?,
    );
    fs::write(dir.join("Cargo.toml"), manifest)?;
    fs::copy(root.join("Cargo.lock"), dir.join("Cargo.lock"))?;
    Ok(())
}
