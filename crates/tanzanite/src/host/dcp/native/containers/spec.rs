//! Translate the Host's literal container specification to local engine
//! arguments and verify its identity and published ports on inspection.
use std::collections::BTreeMap;
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr};

use anyhow::{ensure, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::process::Command;

use super::{Engine, OWNER};
use crate::host::dcp::network::HOST_ALIAS;

pub(super) const CONFIG: &str = "dev.tanzanite.config";

impl Engine {
    pub(super) fn create_command(
        &self,
        spec: &Value,
        name: &str,
        persistent: bool,
    ) -> Result<(Command, Option<tempfile::NamedTempFile>)> {
        let mut cmd = self.command("create");
        cmd.args(["--name", name]);
        if persistent {
            cmd.arg("--label").arg(format!("{OWNER}={name}"));
            cmd.arg("--label")
                .arg(format!("{CONFIG}={}", config_id(spec)));
        } else {
            cmd.args(["--label", &self.0.label]);
        }
        if let Some(net) = array(spec, "networks").first() {
            let network = self.0.network.get().context("missing session network")?;
            cmd.args(["--network", &network.name]);
            for alias in array(net, "aliases") {
                cmd.args([
                    "--network-alias",
                    alias.as_str().context("invalid network alias")?,
                ]);
            }
            let host = if network.host.is_loopback() {
                "host-gateway".to_owned()
            } else {
                network.host.to_string()
            };
            cmd.arg("--add-host").arg(format!("{HOST_ALIAS}:{host}"));
        }
        for binding in array(spec, "ports") {
            cmd.arg("--publish")
                .arg(format!("127.0.0.1::{}", port(binding)?));
        }
        for mount in array(spec, "volumeMounts") {
            cmd.arg("--mount").arg(mount_arg(mount)?);
        }
        if let Some(command) = spec["command"].as_str() {
            cmd.args(["--entrypoint", command]);
        }
        let env_file = container_env(&mut cmd, array(spec, "env"))?;
        cmd.arg("--").arg(field(spec, "image")?);
        for arg in array(spec, "args") {
            cmd.arg(arg.as_str().context("invalid container argument")?);
        }
        Ok((cmd, env_file))
    }
}

// Keep values out of argv. A private file scoped to `create` also keeps the
// workload's PATH, HOME, DOCKER_HOST, etc. from reconfiguring the engine CLI.
fn container_env(
    cmd: &mut Command,
    variables: &[Value],
) -> Result<Option<tempfile::NamedTempFile>> {
    if variables.is_empty() {
        return Ok(None);
    }
    let mut file = tempfile::NamedTempFile::new()?;
    for variable in variables {
        let key = field(variable, "name")?;
        let value = field(variable, "value")?;
        ensure!(
            !key.starts_with('#') && !key.contains(char::is_whitespace),
            "invalid container environment key '{key}'"
        );
        if value.contains(['\n', '\r']) {
            // CLI env files are line-based. Multiline values such as PEMs
            // need the CLI's pass-through mode, limited to application keys.
            let name = key.to_ascii_uppercase();
            ensure!(
                !matches!(name.as_str(), "PATH" | "HOME" | "TMPDIR")
                    && ![
                        "DOCKER_",
                        "CONTAINER_",
                        "CONTAINERS_",
                        "PODMAN_",
                        "LD_",
                        "DYLD_",
                        "SSH_"
                    ]
                    .iter()
                    .any(|prefix| name.starts_with(prefix)),
                "engine environment key '{key}' cannot contain multiple lines"
            );
            cmd.arg("--env").arg(key).env(key, value);
        } else {
            writeln!(file, "{key}={value}")?;
        }
    }
    cmd.arg("--env-file").arg(file.path());
    Ok(Some(file))
}

pub(super) fn field<'a>(object: &'a Value, key: &str) -> Result<&'a str> {
    object[key]
        .as_str()
        .with_context(|| format!("missing container field '{key}'"))
}

pub(super) fn array<'a>(object: &'a Value, key: &str) -> &'a [Value] {
    object[key]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn port(binding: &Value) -> Result<u16> {
    binding["containerPort"]
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .filter(|n| *n > 0)
        .context("invalid target port")
}

pub(super) fn published_ports(spec: &Value, info: &Value) -> Result<BTreeMap<u16, SocketAddr>> {
    let mut ports = BTreeMap::new();
    for binding in array(spec, "ports") {
        let target = port(binding)?;
        let addresses = &info["NetworkSettings"]["Ports"][format!("{target}/tcp")];
        let host = addresses
            .as_array()
            .and_then(|addresses| addresses.iter().find(|a| a["HostIp"] == "127.0.0.1"))
            .with_context(|| format!("missing loopback binding for container port {target}"))?;
        let published: u16 = field(host, "HostPort")?.parse()?;
        ensure!(published > 0, "invalid published port");
        ports.insert(target, (Ipv4Addr::LOCALHOST, published).into());
    }
    Ok(ports)
}

fn mount_arg(mount: &Value) -> Result<String> {
    // Docker parses --mount as CSV. Quote the entire field for paths with commas.
    let quote = |field: String| {
        if field.contains([',', '"', '\r', '\n']) {
            format!("\"{}\"", field.replace('"', "\"\""))
        } else {
            field
        }
    };
    Ok(format!(
        "type={},{},{}{}",
        field(mount, "type")?,
        quote(format!("source={}", field(mount, "source")?)),
        quote(format!("target={}", field(mount, "target")?)),
        if mount["readOnly"] == true {
            ",readonly"
        } else {
            ""
        }
    ))
}

// Never include credentials or their hashes in container labels. Compare
// injected values directly against the engine's private inspection result.
pub(super) fn config_id(spec: &Value) -> String {
    let mut public = spec.clone();
    for var in public["env"].as_array_mut().into_iter().flatten() {
        var["value"] = Value::Null;
    }
    format!("{:x}", Sha256::digest(public.to_string()))
}

pub(super) fn matches_config(spec: &Value, info: &Value) -> bool {
    info["Config"]["Labels"][CONFIG] == config_id(spec)
        && array(spec, "env").iter().all(|var| {
            let (Some(key), Some(value)) = (var["name"].as_str(), var["value"].as_str()) else {
                return false;
            };
            array(&info["Config"], "Env")
                .iter()
                .any(|v| v.as_str().and_then(|s| s.split_once('=')) == Some((key, value)))
        })
}
