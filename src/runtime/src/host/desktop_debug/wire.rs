use std::io::{self, BufRead, Write};

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

const MAX_HEADER: usize = 8192;
const MAX_BODY: usize = 8 * 1024 * 1024;

pub(super) fn read_request(input: &mut impl BufRead) -> Result<Option<Request>> {
    let mut header = Vec::new();
    let mut length = None;
    let mut total = 0;
    loop {
        header.clear();
        let remaining = MAX_HEADER - total;
        let n = read_header_line(input, remaining, &mut header)?;
        if total == 0 && n == 0 {
            return Ok(None);
        }
        total += n;
        ensure!(
            header.ends_with(b"\r\n"),
            "incomplete debug protocol header"
        );
        if header == b"\r\n" {
            break;
        }
        let line = std::str::from_utf8(&header[..n - 2])?;
        let (key, value) = line
            .split_once(':')
            .context("invalid debug protocol header")?;
        if key.eq_ignore_ascii_case("Content-Length") {
            ensure!(length.is_none(), "duplicate Content-Length");
            let size = value.trim().parse::<usize>()?;
            ensure!(
                (1..=MAX_BODY).contains(&size),
                "debug protocol body length out of range"
            );
            length = Some(size);
        }
    }
    let mut body = vec![0; length.context("missing Content-Length")?];
    input.read_exact(&mut body)?;
    let request: Value = serde_json::from_slice(&body)?;
    ensure!(
        request["type"] == "request",
        "expected a debug protocol request"
    );
    Ok(Some(Request {
        seq: request["seq"]
            .as_u64()
            .context("missing request sequence")?,
        command: request["command"]
            .as_str()
            .context("missing request command")?
            .to_owned(),
        arguments: request.get("arguments").cloned().unwrap_or(Value::Null),
    }))
}

fn read_header_line(
    input: &mut impl BufRead,
    limit: usize,
    line: &mut Vec<u8>,
) -> io::Result<usize> {
    let read = std::io::Read::take(input, limit as u64).read_until(b'\n', line)?;
    if read == limit && !line.ends_with(b"\n") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "debug protocol header too long",
        ));
    }
    Ok(read)
}

pub(super) struct Request {
    pub(super) seq: u64,
    pub(super) command: String,
    pub(super) arguments: Value,
}

pub(super) struct Output<W> {
    stream: W,
    next: u64,
}

impl<W: Write> Output<W> {
    pub(super) fn new(stream: W) -> Self {
        Self { stream, next: 1 }
    }

    fn send(&mut self, mut value: Value) -> Result<()> {
        value["seq"] = json!(self.next);
        self.next += 1;
        let body = serde_json::to_vec(&value)?;
        write!(self.stream, "Content-Length: {}\r\n\r\n", body.len())?;
        self.stream.write_all(&body)?;
        self.stream.flush()?;
        Ok(())
    }

    pub(super) fn respond(&mut self, request: &Request, result: Result<Value>) -> Result<()> {
        let mut response = json!({
            "type": "response", "request_seq": request.seq, "command": request.command,
            "success": result.is_ok(),
        });
        match result {
            Ok(body) => response["body"] = body,
            Err(error) => response["message"] = json!(format!("{error:#}")),
        }
        self.send(response)
    }

    pub(super) fn event(&mut self, name: &str, body: Value) -> Result<()> {
        self.send(json!({ "type": "event", "event": name, "body": body }))
    }
}
