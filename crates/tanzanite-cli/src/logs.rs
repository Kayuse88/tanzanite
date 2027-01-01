use std::{collections::VecDeque, io};

use anyhow::Result;
use serde_json::json;
use tokio::io::AsyncWriteExt;

use crate::{history::Reader, output};

pub async fn print(
    reader: &Reader,
    resource: &str,
    source: &str,
    follow: bool,
    tail: Option<usize>,
    json: bool,
) -> Result<()> {
    let metadata = || {
        json!({
            "ok": true, "command": "logs", "run_id": reader.id(),
            "resource": resource, "source": source,
        })
    };
    let mut lines = VecDeque::new();
    match reader {
        Reader::Saved(_) if follow => {
            return Err(output::error(
                "invalid_arguments",
                "--follow requires a live Host session",
            ));
        }
        Reader::Saved(run) => {
            let saved = run.logs(resource, source)?;
            if !json && tail.is_none() {
                return allow_closed_pipe(write_tail(VecDeque::from([saved.into_bytes()])).await);
            }
            for line in saved.split_inclusive('\n') {
                retain(&mut lines, tail, line.as_bytes().to_vec());
            }
        }
        Reader::Live(host) => {
            let response = host.logs(resource, follow, source).await?;
            if !json && tail.is_none() {
                return allow_closed_pipe(stream_bytes(response).await);
            }
            if follow {
                let result = read_lines(response, |line| {
                    let mut event = metadata();
                    event["line"] = text(&line).into();
                    output::emit(event)
                })
                .await;
                return allow_closed_pipe(result);
            }
            read_lines(response, |line| {
                retain(&mut lines, tail, line);
                Ok(())
            })
            .await?;
        }
    }
    if json {
        let mut snapshot = metadata();
        snapshot["lines"] = lines.into_iter().map(|line| text(&line)).collect();
        allow_closed_pipe(output::emit(snapshot))
    } else {
        allow_closed_pipe(write_tail(lines).await)
    }
}

// Consumers such as head close stdout once they have enough records. Stop
// reading the Host stream at the first failed write, including for NDJSON.
fn allow_closed_pipe(result: Result<()>) -> Result<()> {
    match result {
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe) =>
        {
            Ok(())
        }
        other => other,
    }
}

async fn stream_bytes(mut response: reqwest::Response) -> Result<()> {
    // Preserve arbitrary bytes and flush partial lines immediately.
    let mut stdout = tokio::io::stdout();
    while let Some(bytes) = response.chunk().await? {
        stdout.write_all(&bytes).await?;
        stdout.flush().await?;
    }
    Ok(())
}

async fn write_tail(lines: VecDeque<Vec<u8>>) -> Result<()> {
    let mut stdout = tokio::io::BufWriter::new(tokio::io::stdout());
    for line in lines {
        stdout.write_all(&line).await?;
    }
    stdout.flush().await?;
    Ok(())
}

async fn read_lines(
    mut response: reqwest::Response,
    mut accept: impl FnMut(Vec<u8>) -> Result<()>,
) -> Result<()> {
    let mut pending = Vec::new();
    while let Some(bytes) = response.chunk().await? {
        split(&mut pending, &bytes, &mut accept)?;
    }
    if !pending.is_empty() {
        accept(pending)?;
    }
    Ok(())
}

// HTTP chunks can split a UTF-8 code point or a CRLF terminator. Keep the
// original bytes until a line is complete, including its terminator for --tail.
fn split(
    pending: &mut Vec<u8>,
    chunk: &[u8],
    mut accept: impl FnMut(Vec<u8>) -> Result<()>,
) -> Result<()> {
    for part in chunk.split_inclusive(|byte| *byte == b'\n') {
        pending.extend_from_slice(part);
        if part.ends_with(b"\n") {
            accept(std::mem::take(pending))?;
        }
    }
    Ok(())
}

fn text(line: &[u8]) -> String {
    let bytes = line
        .strip_suffix(b"\r\n")
        .or_else(|| line.strip_suffix(b"\n"))
        .unwrap_or(line);
    String::from_utf8_lossy(bytes).into_owned()
}

fn retain(lines: &mut VecDeque<Vec<u8>>, limit: Option<usize>, line: Vec<u8>) {
    lines.push_back(line);
    if limit.is_some_and(|limit| lines.len() > limit) {
        lines.pop_front();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_pipe_ends_follow_on_first_failed_record() {
        let mut calls = 0;
        let result = split(&mut Vec::new(), b"first\nsecond\n", |_| {
            calls += 1;
            Err(io::Error::from(io::ErrorKind::BrokenPipe).into())
        });
        assert!(allow_closed_pipe(result).is_ok());
        assert_eq!(calls, 1);
        let other = io::Error::from(io::ErrorKind::PermissionDenied);
        assert!(allow_closed_pipe(Err(other.into())).is_err());
    }

    #[test]
    fn splits_at_newlines_only_and_preserves_utf8_between_reads() -> Result<()> {
        let input = "한글\r\n\n[web-1] ***\npartial";
        for size in 1..=input.len() {
            let mut pending = Vec::new();
            let mut lines = Vec::new();
            for chunk in input.as_bytes().chunks(size) {
                split(&mut pending, chunk, |line| {
                    lines.push(text(&line));
                    Ok(())
                })?;
            }
            assert_eq!(lines, ["한글", "", "[web-1] ***"]);
            assert_eq!(pending, b"partial");
        }
        assert_eq!(text(b"progress\r"), "progress\r");
        assert_eq!(text(b"\xff\n"), "\u{fffd}");
        Ok(())
    }

    #[test]
    fn tail_retains_original_bytes_without_allocating_for_requested_size() {
        for (limit, expected) in [
            (Some(0), ""),
            (Some(1), "end"),
            (Some(2), "middle\r\nend"),
            (Some(usize::MAX), "first\nmiddle\r\nend"),
            (None, "first\nmiddle\r\nend"),
        ] {
            let mut lines = VecDeque::new();
            for line in ["first\n", "middle\r\n", "end"] {
                retain(&mut lines, limit, line.as_bytes().to_vec());
            }
            assert_eq!(
                lines.into_iter().flatten().collect::<Vec<_>>(),
                expected.as_bytes()
            );
        }
    }
}
