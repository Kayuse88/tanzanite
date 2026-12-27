use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn workspace(members: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("Cargo.toml"),
        format!("[workspace]\nmembers={members:?}\nresolver='2'"),
    )
    .unwrap();
    dir
}

fn write_package(
    root: &Path,
    directory: &str,
    name: &str,
    settings: &str,
    source: &str,
    code: &str,
) {
    let path = root.join(directory);
    let source = path.join("src").join(source);
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    fs::write(
        path.join("Cargo.toml"),
        format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2021'\n{settings}"),
    )
    .unwrap();
    fs::write(source, code).unwrap();
}

fn run_command(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tanzanite"));
    command
        .arg("run")
        .args(args)
        .env("CARGO_TARGET_DIR", root.join("build elsewhere"))
        .current_dir(root);
    command
}

fn run(root: &Path, args: &[&str]) -> Output {
    run_command(root, args).output().unwrap()
}

fn assert_exit(output: Output, code: i32) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn runtime_selection_prioritizes_flag_then_environment_then_the_host() {
    let dir = workspace(&["host"]);
    write_package(
        dir.path(),
        "host",
        "host",
        "",
        "main.rs",
        r#"
fn main() {
    let runtime = std::env::var("TANZANITE_RUNTIME").unwrap_or_else(|_| "builder".into());
    let path = std::env::var_os("TANZANITE_DCP_PATH").is_some();
    assert!(std::env::var_os("TANZANITE_BUNDLED_CLI").is_none());
    println!("{runtime} {path}");
}
"#,
    );
    for (args, inherited, expected) in [
        (vec![], None, "builder true"),
        (vec![], Some("rust"), "rust false"),
        (vec!["--runtime", "rust"], Some("invalid"), "rust false"),
        (
            vec!["--runtime", "microsoft"],
            Some("rust"),
            "microsoft true",
        ),
        (vec!["--runtime", "native"], None, "rust false"),
        (vec!["--runtime", "go"], None, "microsoft true"),
    ] {
        let mut command = run_command(dir.path(), &args);
        command
            .env_remove("TANZANITE_RUNTIME")
            .env("TANZANITE_BUNDLED_CLI", "stale")
            .env("TANZANITE_DCP_PATH", dir.path().join("missing-dcp"));
        if let Some(runtime) = inherited {
            command.env("TANZANITE_RUNTIME", runtime);
        }
        let output = command.output().unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected);
        assert_exit(output, 0);
    }
}

#[test]
fn invalid_runtime_fails_before_build_or_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    for action in ["run", "doctor"] {
        let cli = || {
            let mut command = Command::new(env!("CARGO_BIN_EXE_tanzanite"));
            command.current_dir(dir.path()).arg(action);
            command
        };
        let output = cli().args(["--runtime", "invalid"]).output().unwrap();
        assert!(String::from_utf8_lossy(&output.stderr).contains("--runtime"));
        assert_exit(output, 2);
        let output = cli().env("TANZANITE_RUNTIME", "invalid").output().unwrap();
        assert!(String::from_utf8_lossy(&output.stderr).contains("TANZANITE_RUNTIME"));
        assert_exit(output, 1);
    }
}

#[test]
fn rejects_conflicting_dashboard_flags() {
    let dir = tempfile::tempdir().unwrap();
    for flag in ["--no-dashboard", "--no-open"] {
        let output = run(dir.path(), &["--open", flag]);
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(message.contains("--open") && message.contains(flag));
        assert_exit(output, 2);
    }
}

#[test]
fn dashboard_flags_override_inherited_settings() {
    let dir = workspace(&["host"]);
    write_package(
        dir.path(),
        "host",
        "host",
        "",
        "main.rs",
        r#"
fn main() {
    let dashboard = std::env::var("TANZANITE_DASHBOARD").unwrap();
    let open = std::env::var("TANZANITE_DASHBOARD_OPEN").unwrap();
    println!("{dashboard} {open}");
}
"#,
    );
    for (args, dashboard, open, expected) in [
        (vec![], "0", "0", "0 0"),
        (vec!["--manifest-path", "Cargo.toml"], "1", "0", "1 0"),
        (vec!["--open"], "0", "0", "1 1"),
        (vec!["--no-open"], "1", "1", "1 0"),
        (vec!["--no-open"], "0", "1", "0 0"),
        (vec!["--no-dashboard"], "1", "1", "0 0"),
        (vec!["--no-open", "--no-dashboard"], "1", "1", "0 0"),
    ] {
        let output = run_command(dir.path(), &args)
            .env("TANZANITE_DASHBOARD", dashboard)
            .env("TANZANITE_DASHBOARD_OPEN", open)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected);
        assert_exit(output, 0);
    }
}

#[test]
fn runs_default_host_from_cargo_artifacts_and_returns_its_status() {
    for name in ["host", "apphost"] {
        let dir = workspace(&[name, "sdk", "integration"]);
        let root = dir.path();
        let dependency = "[dependencies]\ntanzanite={path='../sdk'}";
        write_package(root, "sdk", "tanzanite", "", "lib.rs", "");
        write_package(
            root,
            "integration",
            "custom-integration",
            dependency,
            "lib.rs",
            "",
        );
        write_package(
            root,
            name,
            "fixture",
            &format!("default-run='launcher'\n{dependency}"),
            "bin/launcher.rs",
            r#"
fn main() {
    let sibling = std::env::current_exe().unwrap()
        .with_file_name(format!("service{}", std::env::consts::EXE_SUFFIX));
    assert!(sibling.is_file());
    let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
    let workspace = std::path::PathBuf::from(std::env::var_os("TANZANITE_WORKSPACE").unwrap());
    assert_eq!(cwd.parent(), Some(workspace.as_path()));
    for key in ["TANZANITE_HOST_DIR", "TANZANITE_APPHOST_DIR"] {
        assert_eq!(std::path::PathBuf::from(std::env::var_os(key).unwrap()).canonicalize().unwrap(), cwd);
    }
    assert_eq!(std::env::var("TANZANITE_CLI_PARENT").unwrap(), "1");
    std::process::exit(23);
}
"#,
        );
        fs::write(root.join(name).join("src/bin/service.rs"), "fn main() {}").unwrap();

        // Both the conventional directory and SDK-based discovery must ignore
        // the integration library, even though it depends on the same SDK.
        assert_exit(run(root, &[]), 23);
        assert_exit(run(root, &["--manifest-path", "Cargo.toml"]), 23);
    }
}

#[test]
fn prefers_host_features_over_a_cargo_only_binary_unless_explicit() {
    let dir = workspace(&["launcher", "host", "sdk"]);
    let root = dir.path();
    write_package(
        root,
        "sdk",
        "tanzanite",
        "[features]\ncargo=[]\nrust=[]",
        "lib.rs",
        "",
    );
    write_package(
        root,
        "host",
        "host",
        "[dependencies]\ntanzanite={path='../sdk',default-features=false,features=['cargo']}",
        "main.rs",
        "fn main() {}",
    );
    write_package(
        root,
        "launcher",
        "launcher",
        "[dependencies]\ntanzanite={path='../sdk',default-features=false,features=['rust']}",
        "main.rs",
        "fn main() { std::process::exit(23); }",
    );
    assert_exit(run(root, &[]), 23);
    assert_exit(run(root, &["--manifest-path", "Cargo.toml"]), 23);
    assert_exit(run(root, &["--manifest-path", "host/Cargo.toml"]), 0);
}

#[test]
fn recognizes_both_package_names_and_rejects_ambiguous_workspaces() {
    for name in ["host", "apphost"] {
        let dir = workspace(&["launcher"]);
        write_package(dir.path(), "launcher", name, "", "main.rs", "fn main() {}");
        assert_exit(run(dir.path(), &[]), 0);
    }

    let dir = workspace(&["host", "apphost"]);
    for name in ["host", "apphost"] {
        write_package(dir.path(), name, name, "", "main.rs", "fn main() {}");
    }
    let output = run(dir.path(), &[]);
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        error.contains("several Hosts") && error.contains("--manifest-path"),
        "{error}"
    );
    assert_exit(run(dir.path(), &["--manifest-path", "host/Cargo.toml"]), 0);
}

#[test]
fn foreground_json_separates_run_events_from_private_host_output() {
    let dir = workspace(&["host"]);
    write_package(
        dir.path(),
        "host",
        "host",
        "",
        "main.rs",
        r#"fn main() {
            println!("private stdout");
            eprintln!("private dashboard token");
            std::process::exit(23);
        }"#,
    );
    let output = run(dir.path(), &["--json", "--runtime", "rust"]);
    assert_eq!(output.status.code(), Some(23));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("private dashboard token"));
    let events: Vec<serde_json::Value> = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["event"], "started");
    assert!(events[0]["run_id"].is_string());
    assert_eq!(events[1]["run_id"], events[0]["run_id"]);
    assert_eq!(events[1]["event"], "exited");
    assert_eq!(events[1]["error"]["code"], "host_exited");
    assert_eq!(events[1]["exit_code"], 23);
}

#[test]
fn cancelled_detach_closes_the_parent_pipe() {
    let dir = workspace(&["host"]);
    write_package(
        dir.path(),
        "host",
        "host",
        "",
        "main.rs",
        r#"fn main() {
            let mut input = Vec::new();
            std::io::Read::read_to_end(&mut std::io::stdin(), &mut input).unwrap();
            assert!(input.is_empty());
            std::fs::write("stopped", "").unwrap();
        }"#,
    );
    let output = run_command(
        dir.path(),
        &["--json", "--detach", "--timeout", "1", "--runtime", "rust"],
    )
    .env("TANZANITE_RUNTIME_DIR", dir.path().join("runtime"))
    .output()
    .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["error"]["code"], "timeout");
    assert!(dir.path().join("host/stopped").is_file());
}
