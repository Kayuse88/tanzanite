use super::spec::{config_id, CONFIG};
use super::*;
use serde_json::json;

#[test]
fn container_arguments_preserve_literals_and_publish_only_on_loopback() -> Result<()> {
    let engine = Engine::new("docker", Arc::new(Parameters::default()));
    let spec = json!({
        "image": "example",
        "ports": [{"containerPort": 5432}],
        "env": [{"name":"SECRET","value":"test-private"}, {"name":"DOCKER_HOST","value":"inside"}, {"name":"PEM", "value":"a\nb"}],
        "command": "run",
        "volumeMounts": [{"type": "bind", "source": "/a,b", "target": "/data", "readOnly": true}],
        "args": ["a b", "{{literal}}", "--env"]
    });
    let (command, file) = engine.create_command(&spec, "server", false)?;
    let file = file.unwrap();
    assert_eq!(
        std::fs::read_to_string(file.path())?,
        "SECRET=test-private\nDOCKER_HOST=inside\n"
    );
    assert!(!command
        .as_std()
        .get_envs()
        .any(|(key, value)| key == "DOCKER_HOST" && value.is_some()));
    let args: Vec<_> = command
        .as_std()
        .get_args()
        .map(|s| s.to_str().unwrap())
        .collect();
    assert_eq!(
        args,
        [
            "create",
            "--name",
            "server",
            "--label",
            engine.0.label.as_str(),
            "--publish",
            "127.0.0.1::5432",
            "--mount",
            r#"type=bind,"source=/a,b",target=/data,readonly"#,
            "--entrypoint",
            "run",
            "--env",
            "PEM",
            "--env-file",
            file.path().to_str().unwrap(),
            "--",
            "example",
            "a b",
            "{{literal}}",
            "--env"
        ]
    );
    Ok(())
}

#[test]
fn persistent_configuration_checks_env_without_encoding_secrets_in_labels() {
    let mut spec = json!({"image":"redis:7","env":[{"name":"PASS","value":"one="}]});
    let label = config_id(&spec);
    let info = json!({"Config":{"Labels":{(CONFIG): label},"Env":["PATH=/app","PASS=one="]}});
    assert!(matches_config(&spec, &info));
    spec["env"][0]["value"] = json!("other");
    assert_eq!(config_id(&spec), label);
    assert!(!matches_config(&spec, &info));
    spec["image"] = json!("redis:8");
    assert_ne!(config_id(&spec), label);
}

#[test]
fn backend_requires_an_allocated_loopback_port() -> Result<()> {
    let spec = json!({"ports":[{"containerPort":80}]});
    let mut info =
        json!({"NetworkSettings":{"Ports":{"80/tcp":[{"HostIp":"127.0.0.1","HostPort":"30123"}]}}});
    assert_eq!(
        published_ports(&spec, &info)?[&80],
        "127.0.0.1:30123".parse()?
    );
    info["NetworkSettings"]["Ports"]["80/tcp"][0]["HostIp"] = json!("0.0.0.0");
    assert!(published_ports(&spec, &info).is_err());
    assert!(published_ports(&spec, &Value::Null).is_err());
    Ok(())
}
