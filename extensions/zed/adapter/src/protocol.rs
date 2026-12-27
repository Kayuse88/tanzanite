//! Read complete DAP packets on a separate task for each pipe. Cancelling a
//! select branch must never discard part of a packet.
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use tokio::{
    io::{
        AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt,
        BufReader,
    },
    sync::mpsc,
};

const MAX_HEADER: usize = 8192;
const MAX_PAYLOAD: usize = 64 * 1024 * 1024;

async fn read(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Option<Value>> {
    let mut line = String::new();
    let mut remaining = MAX_HEADER;
    let mut length = None;
    loop {
        line.clear();
        let n = (&mut *reader)
            .take(remaining as u64)
            .read_line(&mut line)
            .await?;
        if n == 0 && remaining == MAX_HEADER {
            return Ok(None);
        }
        remaining -= n;
        let field = line
            .strip_suffix("\r\n")
            .context("Incomplete or oversized DAP header")?;
        if field.is_empty() {
            break;
        }
        let (key, value) = field.split_once(':').context("Invalid DAP header")?;
        if key.eq_ignore_ascii_case("Content-Length") {
            ensure!(length.is_none(), "Duplicate DAP Content-Length");
            length = Some(value.trim().parse::<usize>()?);
        }
    }
    let len = length
        .filter(|size| (1..=MAX_PAYLOAD).contains(size))
        .context("Missing or invalid DAP Content-Length")?;
    let mut body = vec![0; len];
    reader.read_exact(&mut body).await?;
    Ok(Some(serde_json::from_slice(&body)?))
}

pub fn packets(pipe: impl AsyncRead + Unpin + Send + 'static) -> mpsc::Receiver<Result<Value>> {
    let (send, recv) = mpsc::channel(1);
    tokio::spawn(async move {
        let mut reader = BufReader::new(pipe);
        loop {
            match read(&mut reader).await {
                Ok(Some(packet)) => {
                    if send.send(Ok(packet)).await.is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    let _ = send.send(Err(error)).await;
                    break;
                }
            }
        }
    });
    recv
}

pub async fn send(writer: &mut (impl AsyncWrite + Unpin), packet: &Value) -> Result<()> {
    let body = serde_json::to_vec(packet)?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    writer.write_all(header.as_bytes()).await?;
    writer.write_all(&body).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn fragmented_utf8_and_back_to_back_messages() {
        let event = json!({"type":"event","event":"output","body":{"output":"중단점"}});
        let mut bytes = Vec::new();
        send(&mut bytes, &event).await.unwrap();
        bytes.extend_from_slice(b"content-length: 2\r\nContent-Type: application/json\r\n\r\n{}");
        let mut input = BufReader::with_capacity(1, bytes.as_slice());
        assert_eq!(read(&mut input).await.unwrap(), Some(event));
        assert_eq!(read(&mut input).await.unwrap(), Some(json!({})));
        assert_eq!(read(&mut input).await.unwrap(), None);
    }

    #[tokio::test]
    async fn invalid_frames_fail_before_dispatch() {
        for data in [
            "Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
            "Content-Length: 1000000000\r\n\r\n",
            "Content-Length: 8\r\n\r\n{}",
            "Content-Length: 1\r\n\r\n?",
            &"x".repeat(MAX_HEADER + 10),
        ] {
            assert!(read(&mut data.as_bytes()).await.is_err());
        }
    }
}
