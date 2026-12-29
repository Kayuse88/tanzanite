use anyhow::Result;
use std::{fs, path::Path, process::Command};
use toml_edit::{DocumentMut, Item};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn cli(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tanzanite"));
    cmd.current_dir(dir).env("CARGO_NET_OFFLINE", "true");
    cmd
}

fn features(dep: &Item) -> Vec<&str> {
    dep["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect()
}

#[test]
fn templates_enable_testing_only_for_dev_builds() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    for (template, feature) in [("minimal", "host"), ("http", "rust"), ("redis", "redis")] {
        assert!(cli(tmp.path())
            .args(["new", template, "--template", template])
            .output()?
            .status
            .success());
        let path = tmp.path().join(template);
        let cargo = path.join("host/Cargo.toml");
        let doc = fs::read_to_string(&cargo)?.parse::<DocumentMut>()?;
        let dep = &doc["dependencies"]["tanzanite"];
        assert_eq!(dep["version"].as_str(), Some(VERSION));
        assert_eq!(features(dep), [feature]);
        assert!(fs::read_to_string(path.join("host/src/main.rs"))?.contains("use tanzanite::Host;"));
        assert!(cli(&path).args(["add", "mysql"]).output()?.status.success());
        let modified = fs::read_to_string(&cargo)?;
        let doc = modified.parse::<DocumentMut>()?;
        assert_eq!(
            features(&doc["dependencies"]["tanzanite"]),
            [feature, "mysql"]
        );
        assert!(cli(&path).args(["add", "mysql"]).output()?.status.success());
        assert_eq!(modified, fs::read_to_string(&cargo)?);
        assert!(!cli(&path)
            .args(["add", "not-an-integration"])
            .output()?
            .status
            .success());
        assert!(cli(&path)
            .args(["add", "testing"])
            .output()?
            .status
            .success());
        let raw = fs::read_to_string(&cargo)?;
        let tested = raw.parse::<DocumentMut>()?;
        assert_eq!(
            tested["dependencies"].to_string(),
            doc["dependencies"].to_string()
        );
        let dev = &tested["dev-dependencies"]["tanzanite"];
        assert_eq!(dev["version"].as_str(), Some(VERSION));
        assert_eq!(features(dev), ["testing"]);
        assert!(!raw.contains("tanzanite-testing"));
        assert!(cli(&path)
            .args(["add", "testing"])
            .output()?
            .status
            .success());
        assert_eq!(fs::read_to_string(&cargo)?, raw);
        assert_eq!(path.join("web/Dockerfile").exists(), template == "http");
        assert!(!cli(&path).arg("init").output()?.status.success());
    }
    Ok(())
}

#[test]
fn add_accepts_only_individual_integrations() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    assert!(cli(tmp.path())
        .args(["new", "demo", "--template", "minimal"])
        .output()?
        .status
        .success());
    let root = tmp.path().join("demo");
    let manifest = root.join("host/Cargo.toml");
    let original = fs::read_to_string(&manifest)?;
    let integrations = [
        "go",
        "javascript",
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
    ];
    for group in ["frontend", "databases", "full", "tanzanite-frontend"] {
        let output = cli(&root).args(["add", group]).output()?;
        assert!(!output.status.success(), "unexpectedly accepted {group}");
        let error = String::from_utf8(output.stderr)?;
        for integration in integrations {
            assert!(
                error.contains(integration),
                "missing {integration} in {error}"
            );
        }
        assert_eq!(fs::read_to_string(&manifest)?, original);
    }
    for integration in integrations {
        fs::write(&manifest, &original)?;
        assert!(cli(&root)
            .args(["add", integration])
            .output()?
            .status
            .success());
        let doc = fs::read_to_string(&manifest)?.parse::<DocumentMut>()?;
        assert_eq!(
            features(&doc["dependencies"]["tanzanite"]),
            ["host", integration]
        );
    }
    Ok(())
}

#[test]
fn add_preserves_local_sdk_paths_and_features() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
    assert!(cli(tmp.path())
        .args(["new", "demo", "--sdk-path"])
        .arg(root)
        .status()?
        .success());
    let demo = tmp.path().join("demo");
    assert!(cli(&demo).args(["add", "python"]).status()?.success());
    assert!(cli(&demo).args(["add", "testing"]).status()?.success());
    let doc = fs::read_to_string(demo.join("host/Cargo.toml"))?.parse::<DocumentMut>()?;
    let sdk = &doc["dependencies"]["tanzanite"];
    assert_eq!(features(sdk), ["rust", "python"]);
    let dev = &doc["dev-dependencies"]["tanzanite"];
    assert_eq!(features(dev), ["testing"]);
    for dep in [sdk, dev] {
        assert_eq!(
            Path::new(dep["path"].as_str().unwrap()),
            root.join("crates/tanzanite").canonicalize()?
        );
    }
    let manifest = demo.join("host/Cargo.toml");
    fs::write(
        &manifest,
        "[package]\nname='app'\nversion='1.0.0'\n[workspace]\n",
    )?;
    assert!(cli(&demo)
        .args(["add", "testing", "--sdk-path"])
        .arg(root)
        .status()?
        .success());
    let doc = fs::read_to_string(&manifest)?.parse::<DocumentMut>()?;
    assert!(doc.get("dependencies").is_none());
    let dev = &doc["dev-dependencies"]["tanzanite"];
    assert_eq!(features(dev), ["testing"]);
    assert_eq!(
        Path::new(dev["path"].as_str().unwrap()),
        root.join("crates/tanzanite").canonicalize()?
    );
    assert!(cli(&demo).args(["add", "python"]).status()?.success());
    let doc = fs::read_to_string(&manifest)?.parse::<DocumentMut>()?;
    let sdk = &doc["dependencies"]["tanzanite"];
    assert_eq!(features(sdk), ["python"]);
    assert_eq!(sdk["path"].as_str(), dev["path"].as_str());
    Ok(())
}

#[test]
fn add_preserves_versions_aliases_workspace_and_existing_options() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("src"))?;
    fs::write(root.join("src/main.rs"), "fn main() {}")?;
    let manifest = root.join("Cargo.toml");
    for (name, initial) in [
        ("tanzanite", "tanzanite = '=0.5.0' # preserve"),
        ("sdk", "[dependencies.sdk]\npackage='tanzanite'\nversion='=0.5.0'\ndefault-features=false # preserve"),
        ("tanzanite", "tanzanite.workspace = true # preserve\n[workspace.dependencies]\ntanzanite='=0.5.0'"),
    ] {
        let base = "[package]\nname='app'\nversion='1.0.0'\n[workspace]\n[dependencies]\nanyhow='1'";
        fs::write(&manifest, format!("{base}\n{initial}\n"))?;
        assert!(cli(root).args(["add", "postgres"]).status()?.success());
        assert!(cli(root).args(["add", "testing"]).status()?.success());
        let text = fs::read_to_string(&manifest)?;
        assert!(text.contains("# preserve"));
        assert!(text.contains(base));
        let doc = text.parse::<DocumentMut>()?;
        let dep = &doc["dependencies"][name];
        let dev = &doc["dev-dependencies"][name];
        assert_eq!(features(dep), ["postgres"]);
        assert_eq!(features(dev), ["testing"]);
        assert_eq!(text.matches("# preserve").count(), 1);
        if initial.contains(".workspace") {
            assert_eq!(dep["workspace"].as_bool(), Some(true));
            assert_eq!(dev["workspace"].as_bool(), Some(true));
        } else {
            assert_eq!(dep["version"].as_str(), Some("=0.5.0"));
            assert_eq!(dev["version"].as_str(), Some("=0.5.0"));
        }
        if name == "sdk" {
            assert_eq!(dep["default-features"].as_bool(), Some(false));
            assert_eq!(dev["package"].as_str(), Some("tanzanite"));
            assert_eq!(dev["default-features"].as_bool(), Some(false));
            assert!(doc["dependencies"].get("tanzanite").is_none());
        }
        assert!(cli(root).args(["add", "testing"]).status()?.success());
        assert_eq!(fs::read_to_string(&manifest)?, text);
    }
    Ok(())
}

#[test]
fn testing_inherits_the_workspace_alias_without_enabling_normal_features() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir_all(root.join("host/src"))?;
    fs::write(root.join("host/src/main.rs"), "fn main() {}")?;
    let workspace = r#"[workspace]
members = ["host"]
resolver = "2"
[workspace.dependencies]
sdk = { package = "tanzanite", version = "0.5" }
"#;
    fs::write(root.join("Cargo.toml"), workspace)?;
    let manifest = root.join("host/Cargo.toml");
    fs::write(
        &manifest,
        r#"[package]
name = "host"
version = "1.0.0"
[dependencies]
sdk = { workspace = true, features = ["rust"] }
"#,
    )?;
    assert!(cli(root).args(["add", "testing"]).status()?.success());
    let doc = fs::read_to_string(&manifest)?.parse::<DocumentMut>()?;
    let dev = &doc["dev-dependencies"]["sdk"];
    assert_eq!(features(&doc["dependencies"]["sdk"]), ["rust"]);
    assert_eq!(features(dev), ["testing"]);
    assert_eq!(dev["workspace"].as_bool(), Some(true));
    assert_eq!(fs::read_to_string(root.join("Cargo.toml"))?, workspace);
    Ok(())
}

#[test]
fn add_testing_preserves_existing_dev_options_and_warns_about_legacy_imports() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("src"))?;
    fs::write(root.join("src/main.rs"), "fn main() {}")?;
    let manifest = root.join("Cargo.toml");
    fs::write(
        &manifest,
        r#"[package]
name = "app"
version = "1.0.0"
[workspace]
[dependencies]
sdk = { package = "tanzanite", git = "https://example.com/sdk", branch = "main", features = ["rust"] }
[dev-dependencies]
sdk = { package = "tanzanite", git = "https://example.com/sdk", branch = "main", features = ["http"] } # keep this
tanzanite-testing = "0.5"
"#,
    )?;
    let output = cli(root).args(["add", "testing"]).output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("sdk::testing::TestApp"));
    let text = fs::read_to_string(&manifest)?;
    assert!(text.contains("# keep this"));
    let doc = text.parse::<DocumentMut>()?;
    assert_eq!(features(&doc["dependencies"]["sdk"]), ["rust"]);
    let dev = &doc["dev-dependencies"]["sdk"];
    assert_eq!(features(dev), ["http", "testing"]);
    assert_eq!(dev["branch"].as_str(), Some("main"));
    assert_eq!(
        doc["dev-dependencies"]["tanzanite-testing"].as_str(),
        Some("0.5")
    );
    Ok(())
}

#[test]
fn init_preserves_a_cargo_project_and_refuses_partial_overwrites() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("src"))?;
    fs::write(root.join("src/main.rs"), "fn main() {}")?;
    let manifest = "[package]\nname=\"existing\"\nversion=\"1.2.3\"\n";
    fs::write(root.join("Cargo.toml"), manifest)?;
    assert!(cli(root).arg("init").output()?.status.success());
    assert_eq!(fs::read_to_string(root.join("Cargo.toml"))?, manifest);
    assert!(fs::read_to_string(root.join("host/src/main.rs"))?.contains("../Cargo.toml"));
    let tmp = tempfile::tempdir()?;
    fs::create_dir(tmp.path().join("web"))?;
    assert!(!cli(tmp.path()).arg("init").output()?.status.success());
    assert!(!tmp.path().join("host").exists());
    Ok(())
}
