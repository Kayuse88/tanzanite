//! Write standalone hosts without replacing existing application source.
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{bail, ensure, Context, Result};
use clap::{Args, ValueEnum};
use serde_json::json;
use toml_edit::{value, Array, DocumentMut, InlineTable, Item, Table, Value};

use crate::output::emit;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const INTEGRATIONS: &[&str] = &[
    "rust",
    "javascript",
    "python",
    "go",
    "pnpm",
    "bun",
    "yarn",
    "turbo",
    "redis",
    "valkey",
    "postgres",
    "mysql",
    "mongodb",
    "elasticsearch",
    "rabbitmq",
    "kafka",
    "testing",
];

#[derive(Clone, Copy, ValueEnum)]
pub enum Template {
    /// A Rust HTTP server and a Dockerfile for Compose
    Http,
    /// An authenticated Redis server with a project volume
    Redis,
    /// A Host with one short-lived startup task
    Minimal,
}

#[derive(Args)]
pub struct Options {
    /// Starter project. Init also recognizes an existing Cargo package.
    #[arg(long, value_enum)]
    pub template: Option<Template>,
    /// Reference SDK crates in a local Tanzanite checkout
    #[arg(long)]
    pub sdk_path: Option<PathBuf>,
}

fn dependency(sdk: Option<&Path>) -> Result<Item> {
    if let Some(root) = sdk {
        let path = root
            .join("crates")
            .join("tanzanite")
            .canonicalize()
            .with_context(|| format!("cannot find 'tanzanite' in {}", root.display()))?;
        ensure!(
            path.join("Cargo.toml").is_file(),
            "missing manifest for 'tanzanite'"
        );
        let mut dep = InlineTable::new();
        dep.insert(
            "path",
            path.to_str().context("SDK path must be UTF-8")?.into(),
        );
        Ok(value(dep))
    } else {
        Ok(value(VERSION))
    }
}

// Cargo requires a single source for a dependency across normal and dev builds.
// Keep its package identity and source, leaving feature choices in each section.
fn source_dependency(dep: &Item) -> Result<Item> {
    if let Some(version) = dep.as_str() {
        return Ok(value(version));
    }
    let mut table = dep.clone();
    table.make_value();
    let source = table
        .as_inline_table_mut()
        .context("expected a tanzanite dependency table or version")?;
    for key in ["features", "optional", "public"] {
        source.remove(key);
    }
    source.fmt();
    source.decor_mut().clear();
    Ok(table)
}

fn enable_feature(dep: &mut Item, feature: &str) -> Result<bool> {
    // Preserve the version and trailing comments when expanding a short dependency.
    if let Item::Value(Value::String(version)) = dep {
        let mut table = InlineTable::new();
        table.insert("version", version.value().as_str().into());
        *table.decor_mut() = version.decor().clone();
        *dep = value(table);
    }
    let features = dep
        .as_table_like_mut()
        .context("expected a tanzanite dependency table or version")?
        .entry("features")
        .or_insert_with(|| value(Array::new()))
        .as_array_mut()
        .context("tanzanite features must be a TOML array")?;
    if features.iter().any(|v| v.as_str() == Some(feature)) {
        return Ok(false);
    }
    features.push(feature);
    Ok(true)
}

fn manifest(feature: &str, sdk: Option<&Path>) -> Result<String> {
    let mut doc = r#"[package]
name = "host"
version = "0.1.0"
edition = "2021"
publish = false

[workspace]

[dependencies]
anyhow = "1"
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
"#
    .parse::<DocumentMut>()?;
    let mut dep = dependency(sdk)?;
    enable_feature(&mut dep, feature)?;
    doc["dependencies"]["tanzanite"] = dep;
    Ok(doc.to_string())
}

pub fn create(root: &Path, new: bool, opts: Options, json: bool) -> Result<()> {
    if root.try_exists()? {
        ensure!(root.is_dir(), "{} is not a directory", root.display());
        ensure!(
            !new || fs::read_dir(root)?.next().is_none(),
            "{} is not empty, use init to add a Host",
            root.display()
        );
    }
    let package = root.join("Cargo.toml");
    let existing = !new
        && opts.template.is_none()
        && package.is_file()
        && fs::read_to_string(&package)?
            .parse::<DocumentMut>()?
            .contains_key("package");
    let template = opts.template.unwrap_or(Template::Http);
    let (main, feature, web) = if existing {
        (include_str!("templates/existing.rs.txt"), "rust", false)
    } else {
        match template {
            Template::Http => (include_str!("templates/http.rs.txt"), "rust", true),
            Template::Redis => (include_str!("templates/redis.rs.txt"), "redis", false),
            Template::Minimal => (include_str!("templates/minimal.rs.txt"), "host", false),
        }
    };
    let cargo = manifest(feature, opts.sdk_path.as_deref())?;
    let mut files = vec![
        ("host/Cargo.toml", cargo.as_str()),
        ("host/src/main.rs", main),
    ];
    if web {
        files.extend([
            ("web/Cargo.toml", "[package]\nname = \"web\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n[workspace]\n"),
            ("web/src/main.rs",include_str!("templates/web.rs.txt")),
            ("web/Dockerfile",include_str!("templates/Dockerfile")),
            ("web/.dockerignore","*\n!Cargo.toml\n!src\n!src/**\n"),
        ]);
    }
    if new {
        files.push((".gitignore", "**/target/\n/artifacts/\n.env\n"));
    }
    // Refuse entire conflicting subtrees (including symlinks) before writing.
    for dir in ["host", "web"] {
        if dir == "web" && !web {
            continue;
        }
        let path = root.join(dir);
        ensure!(
            fs::symlink_metadata(&path).is_err(),
            "refusing to overwrite {}",
            path.display()
        );
    }
    fs::create_dir_all(root)?;
    for (relative, contents) in files {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::File::create_new(&path)?.write_all(contents.as_bytes())?;
    }
    if json {
        let path = std::path::absolute(root)?;
        let choice = template.to_possible_value().unwrap();
        emit(json!({
            "ok": true, "command": if new { "new" } else { "init" },
            "path": path.to_string_lossy(),
            "manifest": path.join("host/Cargo.toml").to_string_lossy(),
            "template": if existing { "existing" } else { choice.get_name() }, "changed": true,
        }))?;
    } else {
        println!(
            "Created {}. Run tanzanite run from {}",
            root.join("host").display(),
            root.display()
        );
    }
    Ok(())
}

pub async fn add(
    explicit: Option<&Path>,
    integration: &str,
    sdk: Option<&Path>,
    json: bool,
) -> Result<()> {
    let id = integration
        .strip_prefix("tanzanite-")
        .unwrap_or(integration);
    if !INTEGRATIONS.contains(&id) {
        bail!(
            "unknown integration '{id}', choose one of {}",
            INTEGRATIONS.join(", ")
        );
    }
    let (path, workspace) = crate::project::host_manifests(explicit).await?;
    let mut doc = fs::read_to_string(&path)?.parse::<DocumentMut>()?;
    let root = if workspace != path {
        Some(fs::read_to_string(&workspace)?.parse::<DocumentMut>()?)
    } else {
        None
    };
    let inherited = root
        .as_ref()
        .unwrap_or(&doc)
        .get("workspace")
        .and_then(|w| w.get("dependencies"));
    let (section, other) = if id == "testing" {
        ("dev-dependencies", "dependencies")
    } else {
        ("dependencies", "dev-dependencies")
    };
    let matching = |section: &str, name: &str| {
        doc.get(section)?
            .as_table_like()?
            .iter()
            .find(|(key, dep)| {
                let source = if dep.get("workspace").and_then(Item::as_bool) == Some(true) {
                    inherited.and_then(|d| d.get(key)).unwrap_or(dep)
                } else {
                    dep
                };
                source.get("package").and_then(Item::as_str).unwrap_or(key) == name
            })
    };
    let existing = matching(section, "tanzanite");
    let previous = matching(other, "tanzanite");
    let name = existing
        .or(previous)
        .map_or("tanzanite", |(name, _)| name)
        .to_owned();
    if id == "testing" && matching(section, "tanzanite-testing").is_some() {
        eprintln!(
            "Migrate your tests to {}::testing::TestApp, then remove the old tanzanite-testing dependency.",
            name.replace('-', "_")
        );
    }
    let new = match (existing, previous) {
        (Some(_), _) => None,
        (None, Some((_, dep))) => Some(source_dependency(dep)?),
        (None, None) => Some(dependency(sdk)?),
    };
    let deps = doc
        .entry(section)
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .context("dependency section must be a TOML table")?;
    let dep = if let Some(source) = new {
        ensure!(!deps.contains_key(&name), "'{name}' names another package");
        deps.entry(&name).or_insert(source)
    } else {
        deps.get_mut(&name)
            .context("missing tanzanite dependency")?
    };
    let changed = enable_feature(dep, id)?;
    if changed {
        let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        tmp.as_file()
            .set_permissions(fs::metadata(&path)?.permissions())?;
        tmp.write_all(doc.to_string().as_bytes())?;
        tmp.persist(&path)?;
    }
    if json {
        emit(json!({
            "ok": true, "command": "add", "manifest": path.to_string_lossy(),
            "integration": id, "dependency": name, "section": section, "changed": changed,
        }))?;
    } else if changed {
        println!("Added {id} to {}", path.display());
    } else {
        println!("{id} is already enabled in {}", path.display());
    }
    Ok(())
}
