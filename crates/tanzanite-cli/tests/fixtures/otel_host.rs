//! The fixture is its own workload. Publish OTLP before declaring readiness so
//! that the CLI can query a complete trace as soon as the detached run returns.
use std::{
    env,
    net::{Ipv4Addr, TcpListener},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde_json::json;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if env::args().nth(1).as_deref() != Some("export") {
        let host = tanzanite::Host::new();
        // Give the dashboard history test a distinct live model with no exports.
        if env::var_os("TEST_OTEL_VIEWER").is_some() {
            host.add_process("viewer", "rustc")
                .arg("--version")
                .explicit_start();
            host.run().await?;
            return Ok(());
        }
        let secret = host.add_secret("test-secret").from_env("TEST_SECRET");
        host.add_process("api", env::current_exe()?)
            .arg("export")
            .env("INJECTED", secret)
            .listen_tcp("ready", "PORT")
            .tcp_health_check("ready");
        host.run().await?;
        return Ok(());
    }

    assert!(env::var_os("TANZANITE_DASHBOARD_URL").is_none());
    assert_eq!(env::var("OTEL_EXPORTER_OTLP_PROTOCOL")?, "http/protobuf");
    let endpoint = env::var("OTEL_EXPORTER_OTLP_ENDPOINT")?;
    let service = env::var("OTEL_SERVICE_NAME")?;
    let resource =
        |name: &str| json!({"attributes":[{"key":"service.name","value":{"stringValue":name}}]});
    let trace = "1234567890abcdef1234567890abcdef";
    let start = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let logs = json!({"resourceLogs":[{
        "resource":resource(&service), "scopeLogs":[{"logRecords":[
            {"severityNumber":9, "body":{"stringValue":"info only"}},
            {"severityNumber":17, "traceId":trace, "body":{"stringValue":format!("failed {}",env::var("INJECTED")?)}}
        ]}]
    }]});
    let traces = json!({"resourceSpans":[
        {"resource":resource(&service),"scopeSpans":[{"spans":[{
            "name":"checkout","traceId":trace,"spanId":"1111111111111111",
            "events":[{"timeUnixNano":(start+500_000).to_string(),"name":"retry",
                "attributes":[{"key":"reason","value":{"stringValue":env::var("INJECTED")?}}]}],
            "startTimeUnixNano":start.to_string(),"endTimeUnixNano":(start+5_000_000).to_string()
        }]}]},
        {"resource":resource("worker"),"scopeSpans":[{"spans":[{
            "name":"save","traceId":trace,"spanId":"2222222222222222","parentSpanId":"1111111111111111",
            "links":[{"traceId":trace,"spanId":"1111111111111111","traceState":"a=b"}],
            "startTimeUnixNano":(start+1_000_000).to_string(),"endTimeUnixNano":(start+2_000_000).to_string(),
            "status":{"code":2}
        }]}]}
    ]});
    let metrics = json!({"resourceMetrics":[{
        "resource":resource(&service), "scopeMetrics":[{"metrics":[{
            "name":"jobs", "gauge":{"dataPoints":[{"asInt":"9","exemplars":[{
                "asInt":"9","traceId":trace,"spanId":"2222222222222222","timeUnixNano":start.to_string(),
                "filteredAttributes":[{"key":"queue","value":{"stringValue":env::var("INJECTED")?}}]
            }]}]}
        }]}]
    }]});
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()?;
    for (signal, batch) in [("logs", logs), ("traces", traces), ("metrics", metrics)] {
        client
            .post(format!("{endpoint}/v1/{signal}"))
            .json(&batch)
            .send()
            .await?
            .error_for_status()?;
    }
    // The exporter listener must not expose the private control API or UI.
    for path in ["/", "/api/telemetry", "/v1/otel/logs"] {
        assert!(client
            .get(format!("{endpoint}{path}"))
            .send()
            .await?
            .status()
            .is_client_error());
    }
    println!("console only");
    eprintln!("private {}", env::var("INJECTED")?);
    let ready = TcpListener::bind((Ipv4Addr::LOCALHOST, env::var("PORT")?.parse::<u16>()?))?;
    loop {
        ready.accept()?;
    }
}
