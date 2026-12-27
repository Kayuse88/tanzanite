//! Bounded stdout/stderr histories for one launch. Mask bytes before retention
//! so eviction, live snapshots, and slow readers cannot split a secret.
use std::{collections::VecDeque, io};

use axum::body::Bytes;
use futures_util::stream::{self, StreamExt};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    sync::watch,
};

use crate::host::{backend::LogStream, redaction::Redactor};

const LIMIT: usize = 1024 * 1024;

#[derive(Clone, Default)]
pub(super) struct Logs {
    pub(super) stdout: Output,
    pub(super) stderr: Output,
}

impl Logs {
    pub(super) fn new(redactor: Redactor) -> Self {
        Self {
            stdout: Output::new(redactor.clone()),
            stderr: Output::new(redactor),
        }
    }

    pub(super) fn close(&self) {
        for output in [&self.stdout, &self.stderr] {
            output.history.send_modify(|h| h.closed = true);
        }
    }

    pub(super) fn stream(&self, source: &str, follow: bool) -> LogStream {
        let output = match source {
            "stdout" => &self.stdout,
            "stderr" => &self.stderr,
            _ => {
                return stream::once(async {
                    Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "invalid log source",
                    ))
                })
                .boxed()
            }
        };
        output.stream(follow)
    }
}

#[derive(Default)]
struct History {
    bytes: VecDeque<u8>,
    end: u64,
    closed: bool,
}

impl History {
    fn append(&mut self, chunk: &[u8]) {
        if self.closed {
            return;
        }
        self.end += chunk.len() as u64;
        let chunk = &chunk[chunk.len().saturating_sub(LIMIT)..];
        let evict = (self.bytes.len() + chunk.len()).saturating_sub(LIMIT);
        self.bytes.drain(..evict);
        self.bytes.extend(chunk);
    }

    fn tail(&self, length: usize) -> Bytes {
        let skip = self.bytes.len() - length;
        let (head, tail) = self.bytes.as_slices();
        let mut copy = Vec::with_capacity(length);
        copy.extend_from_slice(&head[skip.min(head.len())..]);
        copy.extend_from_slice(&tail[skip.saturating_sub(head.len())..]);
        Bytes::from(copy)
    }
}

#[derive(Clone)]
pub(super) struct Output {
    redactor: Redactor,
    history: watch::Sender<History>,
}

impl Default for Output {
    fn default() -> Self {
        Self::new(Redactor::default())
    }
}

impl Output {
    fn new(redactor: Redactor) -> Self {
        Self {
            redactor,
            history: watch::Sender::new(History::default()),
        }
    }

    pub(super) async fn pump(&self, mut reader: impl AsyncRead + Unpin) {
        let mut buf = [0; 8192];
        let mut pending = Vec::new();
        let mut covered = 0;
        loop {
            let count = match reader.read(&mut buf).await {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                // Never flush a possible secret prefix on a broken pipe.
                Err(_) => break,
            };
            pending.extend_from_slice(&buf[..count]);
            let (masked, used) = self.redactor.scan(&pending, count == 0, &mut covered);
            pending.drain(..used);
            if !masked.is_empty() {
                self.history.send_modify(|h| h.append(&masked));
            }
            if count == 0 {
                break;
            }
        }
    }

    fn stream(&self, follow: bool) -> LogStream {
        // Subscribe before copying, and mark exactly that snapshot as seen.
        // Each follower has a cursor, so coalesced notifications lose no bytes.
        let mut updates = self.history.subscribe();
        let (snapshot, cursor, closed) = {
            let h = updates.borrow_and_update();
            (h.tail(h.bytes.len()), h.end, h.closed)
        };
        let initial = stream::iter((!snapshot.is_empty()).then_some(Ok(snapshot)));
        if !follow || closed {
            return initial.boxed();
        }
        let live = stream::try_unfold((updates, cursor), |(mut updates, cursor)| async move {
            loop {
                let chunk = {
                    let h = updates.borrow_and_update();
                    let unread = h.end - cursor;
                    if unread > h.bytes.len() as u64 {
                        return Err(io::Error::other(
                            "log reader fell behind the retained history",
                        ));
                    }
                    if unread == 0 && h.closed {
                        return Ok(None);
                    }
                    (unread != 0).then(|| (h.tail(unread as usize), h.end))
                };
                if let Some((bytes, next)) = chunk {
                    return Ok(Some((bytes, (updates, next))));
                }
                if updates.changed().await.is_err() {
                    return Ok(None);
                }
            }
        });
        initial.chain(live).boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::TryStreamExt;
    use tokio::io::AsyncWriteExt;

    async fn collect(stream: LogStream) -> Vec<u8> {
        stream.try_collect::<Vec<_>>().await.unwrap().concat()
    }

    #[tokio::test]
    async fn replay_and_follow_share_one_cursor_across_close() {
        let logs = Logs::default();
        logs.stdout.pump(&b"first"[..]).await;
        let snapshot = logs.stream("stdout", false);
        let follower = logs.stream("stdout", true);
        logs.stdout.pump(&b" second"[..]).await;
        logs.stderr.pump(&b"other"[..]).await;
        logs.stdout.pump(&b" third"[..]).await;
        logs.close();
        assert_eq!(collect(snapshot).await, b"first");
        assert_eq!(collect(follower).await, b"first second third");
        assert_eq!(collect(logs.stream("stderr", true)).await, b"other");
    }

    #[tokio::test]
    async fn followers_report_overflow_without_repeating_the_retained_tail() {
        let logs = Logs::default();
        let mut slow = logs.stream("stdout", true);
        logs.stdout
            .history
            .send_modify(|h| h.append(&vec![0; LIMIT]));
        let mut live = logs.stream("stdout", true);
        assert_eq!(live.try_next().await.unwrap().unwrap().len(), LIMIT);
        logs.stdout.history.send_modify(|h| h.append(b"next"));
        logs.close();
        assert_eq!(collect(live).await, b"next");
        assert!(slow.try_next().await.is_err());
    }

    #[tokio::test]
    async fn mask_before_snapshot_and_eviction() {
        let logs = Logs::new(Redactor::new(["sensitive".to_owned()]));
        let (mut send, read) = tokio::io::duplex(32);
        let stdout = logs.stdout.clone();
        let pump = tokio::spawn(async move { stdout.pump(read).await });
        let mut follower = logs.stream("stdout", true);
        send.write_all(b"hello sens").await.unwrap();
        assert_eq!(follower.try_next().await.unwrap().unwrap(), "hello ");
        assert_eq!(collect(logs.stream("stdout", false)).await, b"hello ");
        send.write_all(b"itive").await.unwrap();
        drop(send);
        pump.await.unwrap();
        assert_eq!(follower.try_next().await.unwrap().unwrap(), "***");
        let padding = vec![b'x'; LIMIT - 2];
        logs.stdout.pump(padding.as_slice()).await;
        logs.close();
        let replay = collect(logs.stream("stdout", false)).await;
        assert_eq!(replay.len(), LIMIT);
        assert_eq!(&replay[..2], b"**");
        assert_eq!(&replay[2..], padding);
    }
}
