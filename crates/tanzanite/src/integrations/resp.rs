//! Wire-compatible Redis and Valkey endpoints, authentication and readiness.
use crate::{expr, Container, DataStore, HealthReport, Parameter, Resource};

pub(super) fn configure<'a, T: DataStore>(
    server: Resource<'a, Container<T>>,
    endpoint: &'static str,
    password: Parameter<'_>,
) -> Resource<'a, Container<T>> {
    let server = server
        .endpoint(endpoint, 6379)
        .endpoint_scheme(endpoint, "redis")
        .data_password(password)
        .data_health_check(endpoint, move |ctx, password| async move {
            if matches!(probe(ctx.endpoints[endpoint], &password).await, Ok(true)) {
                HealthReport::healthy()
            } else {
                HealthReport::unhealthy("waiting for authenticated PING")
            }
        });
    server.connection_string(expr!(
        "redis://default:",
        password.url_encoded(),
        "@",
        server.get_endpoint(endpoint).address(),
        "/0"
    ))
}

// NOAUTH alone does not guarantee the server has finished loading its data.
// Pipeline AUTH and PING, framing the password as a length-prefixed bulk string.
async fn probe(address: std::net::SocketAddr, password: &str) -> std::io::Result<bool> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(address).await?;
    let request = format!(
        "*3\r\n$4\r\nAUTH\r\n$7\r\ndefault\r\n${}\r\n{password}\r\n*1\r\n$4\r\nPING\r\n",
        password.len()
    );
    stream.write_all(request.as_bytes()).await?;
    const EXPECTED: &[u8] = b"+OK\r\n+PONG\r\n";
    let mut reply = [0; EXPECTED.len()];
    stream.read_exact(&mut reply).await?;
    Ok(reply == EXPECTED)
}
