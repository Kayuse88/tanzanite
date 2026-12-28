//! Run as both Host and startup tasks. Only the consumer receives mapped inputs.
use std::env;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    match env::args().nth(1).as_deref() {
        Some("observer") => {
            if env::vars_os().any(|(_, value)| value.to_string_lossy().contains("private-fixture-"))
            {
                return Err("unmapped secret reached observer".into());
            }
        }
        Some("consumer") => {
            let key = env::var("INJECTED_API_KEY")?;
            let connection = env::var("INJECTED_CONNECTION")?;
            let source = match key.as_str() {
                "private-fixture-stored" => "stored",
                "private-fixture-override" => "override",
                _ => return Err("unexpected API key".into()),
            };
            if env::var_os("CUSTOM_SOURCE").is_some()
                || connection != "private-fixture-connection"
                || env::var("INJECTED_REGION")? != "local"
            {
                return Err("unexpected input mapping".into());
            }
            println!("{source} values: {key} and {connection}");
        }
        _ => {
            let host = tanzanite::Host::new();
            let key = host.add_secret("api-key").from_env("CUSTOM_SOURCE");
            let orders = host.add_connection_string("orders");
            let region = host.add_parameter("region").default("local");
            host.add_process("observer", env::current_exe()?)
                .arg("observer")
                .run_to_completion();
            host.add_process("consumer", env::current_exe()?)
                .arg("consumer")
                .env("INJECTED_API_KEY", key)
                .env("INJECTED_CONNECTION", orders)
                .env("INJECTED_REGION", region)
                .run_to_completion();
            host.run().await?;
        }
    }
    Ok(())
}
