//! DAP over stdio. Limits are per message, including fragmented input from a pipe.
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_HEADER: usize = 8192;
const MAX_BODY: usize = 32 * 1024 * 1024;

pub(super) async fn read(input: &mut (impl AsyncBufRead + Unpin)) -> Result<Option<Value>> {
    let mut header = Vec::new();
    let mut length = None;
    loop {
        let start = header.len();
        let count = (&mut *input)
            .take((MAX_HEADER + 1 - start) as u64)
            .read_until(b'\n', &mut header)
            .await?;
        if count == 0 && start == 0 {
            return Ok(None);
        }
        ensure!(header.len() <= MAX_HEADER, "DAP header too large");
        let line = std::str::from_utf8(&header[start..])?
            .strip_suffix("\r\n")
            .context("incomplete DAP header")?;
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').context("invalid DAP header")?;
        if name.eq_ignore_ascii_case("Content-Length") {
            ensure!(length.is_none(), "duplicate DAP Content-Length");
            length = Some(
                value
                    .trim()
                    .parse::<usize>()
                    .context("invalid DAP Content-Length")?,
            );
        }
    }
    let size = length.context("missing DAP Content-Length")?;
    ensure!(
        (1..=MAX_BODY).contains(&size),
        "invalid DAP body size {size}"
    );
    let mut body = vec![0; size];
    input
        .read_exact(&mut body)
        .await
        .context("incomplete DAP body")?;
    Ok(Some(
        serde_json::from_slice(&body).context("invalid DAP JSON")?,
    ))
}

pub(super) async fn write(output: &mut (impl AsyncWrite + Unpin), message: &Value) -> Result<()> {
    let body = serde_json::to_vec(message)?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    output.write_all(header.as_bytes()).await?;
    output.write_all(&body).await?;
    output.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn fragmented_messages_preserve_utf8_and_frame_boundaries() {
        let event = json!({"type":"event", "event":"output", "body":{"output":"준비됨\n"}});
        let mut bytes = Vec::new();
        write(&mut bytes, &event).await.unwrap();
        bytes.extend(b"Content-Type: application/json\r\ncontent-length: 2\r\n\r\n{}");
        let mut input = BufReader::with_capacity(1, bytes.as_slice());
        assert_eq!(read(&mut input).await.unwrap(), Some(event));
        assert_eq!(read(&mut input).await.unwrap(), Some(json!({})));
        assert_eq!(read(&mut input).await.unwrap(), None);
    }

    #[tokio::test]
    async fn rejects_bad_frames_before_allocating_unbounded_buffers() {
        for frame in [
            "Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
            "Content-Length: 999999999\r\n\r\n",
            "Content-Length: 4\r\n\r\n{}",
            "Content-Length: 1\r\n\r\n{",
            "Other: 2\r\n\r\n{}",
            &"x".repeat(MAX_HEADER + 1),
        ] {
            assert!(read(&mut frame.as_bytes()).await.is_err());
        }
    }
}
