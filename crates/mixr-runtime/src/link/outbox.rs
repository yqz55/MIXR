//! Ordered plaintext waiting for the video session's nonblocking TLS socket.
//! The application owns the unwritten suffix. Once rustls accepts bytes it
//! owns the corresponding ciphertext, including any partial socket write.
use anyhow::{Result, ensure};
use mixr_media::{Frame, Op};
use rustls::Connection;
use std::{
    collections::VecDeque,
    io::{ErrorKind, IoSlice, Write},
    net::TcpStream,
    time::{Duration, Instant},
};

struct Pending {
    header: [u8; 16],
    body: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Outbox {
    queue: VecDeque<Pending>,
    // Cursor in the concatenated header + body of the first frame.
    offset: usize,
    // Count the whole allocation until a frame leaves the queue.
    bytes: usize,
    blocked: Option<Instant>,
}

impl Outbox {
    pub(super) fn empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub(super) fn push(&mut self, frame: Frame) -> Result<()> {
        let header = frame.header()?;
        let cost = header.len() + frame.data.capacity();
        // Bulk producers wait for an empty outbox. Reserve space for input,
        // heartbeat and release messages even behind a full-size video frame.
        // Terminate a stalled session explicitly rather than lose a key-up.
        ensure!(
            self.queue.len() < 8192
                && self.bytes.saturating_add(cost) <= Op::Video.max_len() + 1024 * 1024,
            "串流发送队列已满，连接已停止"
        );
        self.bytes += cost;
        self.queue.push_back(Pending {
            header,
            body: frame.data,
        });
        Ok(())
    }

    pub(super) fn flush(&mut self, tls: &mut Connection, socket: &mut TcpStream) -> Result<()> {
        // A large keyframe on a fast link must still yield to inbound input.
        // Bound both encryption work and the number of writes per polling turn.
        let mut budget: usize = 128 * 1024;
        for _ in 0..16 {
            if tls.wants_write() {
                match tls.write_tls(socket) {
                    Ok(n) => {
                        ensure!(n != 0, "写入中断");
                        self.blocked = None;
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        let since = self.blocked.get_or_insert_with(Instant::now);
                        ensure!(since.elapsed() < Duration::from_secs(6), "串流发送超时");
                        return Ok(());
                    }
                    Err(e) => return Err(e.into()),
                }
                continue;
            }
            let Some(front) = self.queue.front() else {
                break;
            };
            if budget == 0 {
                break;
            }
            let h = front.header.len();
            let n = if self.offset < h {
                let prefix = &front.header[self.offset..];
                let n = front.body.len().min(budget.saturating_sub(prefix.len()));
                if n == 0 {
                    tls.writer().write(&prefix[..prefix.len().min(budget)])?
                } else {
                    tls.writer()
                        .write_vectored(&[IoSlice::new(prefix), IoSlice::new(&front.body[..n])])?
                }
            } else {
                let rest = &front.body[self.offset - h..];
                tls.writer().write(&rest[..rest.len().min(budget)])?
            };
            ensure!(n > 0, "TLS 缓冲区已满");
            self.offset += n;
            budget -= n;
            if self.offset == h + front.body.len() {
                self.bytes -= h + front.body.capacity();
                self.offset = 0;
                self.queue.pop_front();
            }
        }
        Ok(())
    }
}
