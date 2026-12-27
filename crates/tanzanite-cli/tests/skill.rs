use std::{fs, path::Path, process::Command};

use anyhow::Result;
use serde_json::Value;

fn cli(cwd: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tanzanite"));
    command
        .current_dir(cwd)
        .env("HOME", cwd.join("home"))
        .env("USERPROFILE", cwd.join("home"))
        .arg("skill");
    command
}

fn run(cwd: &Path, args: &[&str]) -> Result<Value> {
    let output = cli(cwd).args(args).arg("--json").output()?;
    assert!(output.status.success(), "{output:?}");
    let value: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(value["ok"], true);
    Ok(value)
}

#[test]
fn skill_preserves_user_changes_and_installs_the_preview_offline() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let file = root.join(".agents/skills/tanzanite/SKILL.md");
    let preview = run(root, &["show"])?;
    let content = preview["content"].as_str().unwrap();
    assert_eq!(cli(root).arg("show").output()?.stdout, content.as_bytes());
    assert_eq!(run(root, &["status"])?["status"], "missing");
    assert!(!root.join(".agents").exists());
    let install = run(root, &["install"])?;
    assert_eq!(install["command"], "skill install");
    assert_eq!(install["status"], "installed");
    assert_eq!(fs::read_to_string(&file)?, content);
    assert_eq!(run(root, &["status"])?["status"], "current");
    assert_eq!(run(root, &["install"])?["status"], "unchanged");

    fs::write(&file, "custom")?;
    assert_eq!(run(root, &["status"])?["status"], "modified");
    let conflict = cli(root).args(["install", "--json"]).output()?;
    assert!(!conflict.status.success());
    let response: Value = serde_json::from_slice(&conflict.stdout)?;
    assert_eq!(response["error"]["code"], "skill_conflict");
    assert_eq!(fs::read_to_string(&file)?, "custom");
    assert_eq!(run(root, &["install", "--force"])?["status"], "updated");
    assert_eq!(fs::read_to_string(file)?, content);
    Ok(())
}

#[test]
fn project_global_and_custom_skills_are_separate() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let skill = "tanzanite/SKILL.md";
    for (args, parent) in [
        (&["install", "--agent", "claude"][..], ".claude/skills"),
        (&["install", "--global"][..], "home/.agents/skills"),
        (
            &["install", "--agent", "claude", "--global"][..],
            "home/.claude/skills",
        ),
        (&["install", "--dir", "my skills"][..], "my skills"),
    ] {
        let result = run(root, args)?;
        let file = root.join(parent).join(skill);
        assert_eq!(
            Path::new(result["path"].as_str().unwrap()).canonicalize()?,
            file.canonicalize()?
        );
    }
    let invalid = cli(root)
        .args(["install", "--dir", "custom", "--global"])
        .output()?;
    assert_eq!(invalid.status.code(), Some(2));
    assert!(!root.join("custom").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn force_rejects_links_even_when_the_target_is_missing() -> Result<()> {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let other = root.join("other");
    fs::create_dir(&other)?;
    symlink(&other, root.join(".agents"))?;
    assert!(!cli(root)
        .args(["install", "--force"])
        .output()?
        .status
        .success());
    assert!(!other.join("skills").exists());
    let dir = root.join("custom/tanzanite");
    fs::create_dir_all(&dir)?;
    let missing = other.join("missing");
    symlink(&missing, dir.join("SKILL.md"))?;
    assert!(!cli(root)
        .args(["install", "--dir", "custom", "--force"])
        .output()?
        .status
        .success());
    assert!(!missing.exists());
    Ok(())
}
