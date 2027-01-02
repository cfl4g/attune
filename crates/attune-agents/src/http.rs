//! Plain HTTP/1.1 over a `TcpStream` to a server on this machine: one
//! connection per request (`Connection: close`), a deadline and a cancel
//! flag checked while connecting, writing and reading, and a bounded reply.
//!
//! The deadline is on silence, not on the whole exchange. Every byte that
//! arrives moves it on, so a reply the server is still streaming never
//! times out, however slowly a busy GPU writes it, and a server that has
//! stopped answering still does ([`Deadline`]).
//!
//! This crate has no `unsafe`, so the socket blocks for at most
//! [`WAIT_SLICE`] at a time and the loop checks cancellation and the
//! deadline between slices. The body is handed to the caller as it arrives,
//! so a streamed reply is read while the model writes it.

use std::cell::Cell;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use attune_core::clock::Clock;

use crate::cancel::Cancel;
use crate::error::ModelError;

/// How often a stalled read or write checks cancellation and the deadline.
pub(crate) const WAIT_SLICE: Duration = Duration::from_millis(50);
/// A loopback server either accepts at once or is not there.
const CONNECT_DEADLINE: Duration = Duration::from_secs(2);
const MAX_HEAD_BYTES: usize = 64 * 1024;
const READ_PIECE: usize = 64 * 1024;

/// When a request gives up: once the server has sent nothing for `limit`
/// (from the start, or from the last byte it sent); and the flag that
/// cancels it.
pub(crate) struct Deadline<'a> {
    clock: &'a dyn Clock,
    until: Cell<Instant>,
    limit: Duration,
    cancel: &'a Cancel,
    extra_cancel: Option<&'a Cancel>,
}

impl<'a> Deadline<'a> {
    pub(crate) fn new(clock: &'a dyn Clock, limit: Duration, cancel: &'a Cancel) -> Deadline<'a> {
        Deadline {
            clock,
            until: Cell::new(clock.now() + limit),
            limit,
            cancel,
            extra_cancel: None,
        }
    }

    pub(crate) fn with_extra_cancel(mut self, cancel: &'a Cancel) -> Self {
        self.extra_cancel = Some(cancel);
        self
    }

    fn check(&self) -> Result<(), ModelError> {
        if self.cancel.is_cancelled() || self.extra_cancel.is_some_and(Cancel::is_cancelled) {
            return Err(ModelError::Cancelled);
        }
        if self.clock.now() >= self.until.get() {
            return Err(ModelError::TimedOut(self.limit));
        }
        Ok(())
    }

    /// The server sent something: it has `limit` again.
    fn heard(&self) {
        self.until.set(self.clock.now() + self.limit);
    }

    fn remaining(&self) -> Duration {
        self.until.get().saturating_duration_since(self.clock.now())
    }
}

/// How the reply's body ends.
enum Framing {
    Length(usize),
    Chunked,
    Close,
}

/// A reply whose head has been read; its body is read with [`Response::body`].
pub(crate) struct Response<'a> {
    pub(crate) status: u16,
    framing: Framing,
    connection: Connection<'a>,
}

/// Sends one request to `address` and reads the reply's head.
pub(crate) fn send<'a>(
    address: SocketAddr,
    method: &str,
    path: &str,
    bearer_token: Option<&str>,
    body: Option<&[u8]>,
    deadline: &'a Deadline<'a>,
) -> Result<Response<'a>, ModelError> {
    deadline.check()?;
    let stream = TcpStream::connect_timeout(&address, deadline.remaining().min(CONNECT_DEADLINE))
        .map_err(|error| ModelError::Unreachable(format!("{address}: {error}")))?;
    let configure = |result: std::io::Result<()>| {
        result.map_err(|error| ModelError::Unreachable(format!("{address}: {error}")))
    };
    configure(stream.set_read_timeout(Some(WAIT_SLICE)))?;
    configure(stream.set_write_timeout(Some(WAIT_SLICE)))?;
    configure(stream.set_nodelay(true))?;
    let mut connection = Connection {
        stream,
        buffer: Vec::new(),
        start: 0,
        deadline,
    };
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAccept: application/json, text/event-stream\r\nConnection: close\r\n"
    );
    if let Some(token) = bearer_token {
        head.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    if let Some(body) = body {
        head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    head.push_str("\r\n");
    connection.write_all(head.as_bytes())?;
    connection.write_all(body.unwrap_or_default())?;
    connection.read_head()
}

impl Response<'_> {
    /// Hands the body to `sink` piece by piece as it arrives, and fails once
    /// more than `limit` bytes have come. A body cut short is
    /// [`ModelError::Disconnected`].
    pub(crate) fn body(
        mut self,
        limit: usize,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), ModelError>,
    ) -> Result<(), ModelError> {
        let mut total = 0;
        let mut bounded = |piece: &[u8]| -> Result<(), ModelError> {
            total += piece.len();
            if total > limit {
                return Err(ModelError::TooLarge { limit });
            }
            sink(piece)
        };
        match self.framing {
            Framing::Length(length) => self.connection.take(length, &mut bounded),
            Framing::Close => self.connection.rest(&mut bounded),
            Framing::Chunked => loop {
                let line = self.connection.line()?;
                let size = line.split(';').next().unwrap_or_default().trim();
                let size = usize::from_str_radix(size, 16)
                    .map_err(|_| ModelError::Invalid(format!("bad chunk size {size:?}")))?;
                if size == 0 {
                    return Ok(());
                }
                self.connection.take(size, &mut bounded)?;
                if !self.connection.line()?.is_empty() {
                    return Err(ModelError::Invalid("a chunk did not end with CRLF".into()));
                }
            },
        }
    }

    /// The whole body, up to `limit` bytes.
    pub(crate) fn bytes(self, limit: usize) -> Result<Vec<u8>, ModelError> {
        let mut bytes = Vec::new();
        self.body(limit, &mut |piece| {
            bytes.extend_from_slice(piece);
            Ok(())
        })?;
        Ok(bytes)
    }
}

struct Connection<'a> {
    stream: TcpStream,
    /// Bytes read and not yet consumed start at `start`.
    buffer: Vec<u8>,
    start: usize,
    deadline: &'a Deadline<'a>,
}

impl<'a> Connection<'a> {
    /// The status line and headers. Only the framing headers matter here.
    fn read_head(mut self) -> Result<Response<'a>, ModelError> {
        let status_line = self.line()?;
        let mut parts = status_line.split_whitespace();
        let status = match (parts.next(), parts.next()) {
            (Some(version), Some(code)) if version.starts_with("HTTP/1.") => code.parse().ok(),
            _ => None,
        }
        .ok_or_else(|| ModelError::Invalid(format!("not an HTTP reply: {status_line:.80}")))?;
        let mut length = None;
        let mut chunked = false;
        let mut head_bytes = status_line.len();
        loop {
            let line = self.line()?;
            if line.is_empty() {
                break;
            }
            head_bytes += line.len();
            if head_bytes > MAX_HEAD_BYTES {
                return Err(ModelError::Invalid("the HTTP head was too long".into()));
            }
            let Some((name, value)) = line.split_once(':') else {
                return Err(ModelError::Invalid(format!("bad HTTP header {line:.80}")));
            };
            let value = value.trim();
            if name.eq_ignore_ascii_case("content-length") {
                length =
                    Some(value.parse().map_err(|_| {
                        ModelError::Invalid(format!("bad Content-Length {value:.40}"))
                    })?);
            } else if name.eq_ignore_ascii_case("transfer-encoding") {
                chunked = value.eq_ignore_ascii_case("chunked");
            }
        }
        let framing = match (chunked, length) {
            (true, _) => Framing::Chunked,
            (false, Some(length)) => Framing::Length(length),
            (false, None) => Framing::Close,
        };
        Ok(Response {
            status,
            framing,
            connection: self,
        })
    }

    fn write_all(&mut self, mut bytes: &[u8]) -> Result<(), ModelError> {
        while !bytes.is_empty() {
            self.deadline.check()?;
            match self.stream.write(bytes) {
                Ok(0) => return Err(ModelError::Disconnected),
                Ok(written) => bytes = &bytes[written..],
                Err(error) if waiting(&error) => {}
                Err(_) => return Err(ModelError::Disconnected),
            }
        }
        Ok(())
    }

    /// Reads more into the buffer. `false` at the end of the stream.
    fn fill(&mut self) -> Result<bool, ModelError> {
        if self.start == self.buffer.len() {
            self.buffer.clear();
            self.start = 0;
        }
        let mut piece = [0_u8; READ_PIECE];
        loop {
            self.deadline.check()?;
            match self.stream.read(&mut piece) {
                Ok(0) => return Ok(false),
                Ok(read) => {
                    self.deadline.heard();
                    self.buffer.extend_from_slice(&piece[..read]);
                    return Ok(true);
                }
                Err(error) if waiting(&error) => {}
                Err(_) => return Err(ModelError::Disconnected),
            }
        }
    }

    fn pending(&self) -> &[u8] {
        &self.buffer[self.start..]
    }

    /// One CRLF-terminated line, without its terminator.
    fn line(&mut self) -> Result<String, ModelError> {
        loop {
            if let Some(end) = self.pending().windows(2).position(|pair| pair == b"\r\n") {
                let line = String::from_utf8_lossy(&self.pending()[..end]).into_owned();
                self.start += end + 2;
                return Ok(line);
            }
            if self.pending().len() > MAX_HEAD_BYTES {
                return Err(ModelError::Invalid("an HTTP line was too long".into()));
            }
            if !self.fill()? {
                return Err(ModelError::Disconnected);
            }
        }
    }

    fn take(
        &mut self,
        mut length: usize,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), ModelError>,
    ) -> Result<(), ModelError> {
        while length > 0 {
            if self.pending().is_empty() && !self.fill()? {
                return Err(ModelError::Disconnected);
            }
            let piece = self.pending().len().min(length);
            let end = self.start + piece;
            sink(&self.buffer[self.start..end])?;
            self.start = end;
            length -= piece;
        }
        Ok(())
    }

    fn rest(
        &mut self,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), ModelError>,
    ) -> Result<(), ModelError> {
        loop {
            if !self.pending().is_empty() {
                let end = self.buffer.len();
                sink(&self.buffer[self.start..end])?;
                self.start = end;
            }
            if !self.fill()? {
                return Ok(());
            }
        }
    }
}

/// A read or write that timed out after [`WAIT_SLICE`] or was interrupted:
/// check the deadline and try again.
fn waiting(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
    )
}
