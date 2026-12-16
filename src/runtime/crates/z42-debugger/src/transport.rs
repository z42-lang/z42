//! One authenticated loopback connection per interpreter session. Only the
//! reader waits for commands; mutators release the state lock while parked.
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpStream};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

type Lines = BTreeMap<String, BTreeSet<u32>>;
const LIMIT: u64 = 65536;

struct State {
    writer: TcpStream,
    next: i32,
    paused: BTreeSet<i32>,
    closed: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn release(&self, state: &mut State) {
        state.closed = true;
        state.paused.clear();
        let _ = state.writer.shutdown(Shutdown::Both);
        self.changed.notify_all();
    }

    fn listen(&self, mut input: BufReader<TcpStream>) {
        while let Ok(row) = record(&mut input) {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if row == "PING" {
                if state.writer.write_all(b"PONG\n").is_err() {
                    break;
                }
            } else if let Some(id) = row
                .strip_prefix("CONTINUE\t")
                .and_then(|n| n.parse::<i32>().ok())
            {
                if !state.paused.remove(&id) {
                    break;
                }
                self.changed.notify_all();
            } else {
                break;
            }
        }
        self.release(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()));
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid remote debugger record")
}

fn record(input: &mut impl BufRead) -> io::Result<String> {
    let mut row = String::new();
    input.take(LIMIT + 1).read_line(&mut row)?;
    if row.pop() != Some('\n') || row.contains(['\r', '\0']) {
        return Err(invalid());
    }
    Ok(row)
}

pub(super) struct Connection {
    shared: Arc<Shared>,
    reader: Option<JoinHandle<()>>,
}

impl Connection {
    pub(super) fn connect(port: u16, timeout_ms: u32, token: &str) -> io::Result<(Self, Lines)> {
        if port == 0
            || !(3000..=120000).contains(&timeout_ms)
            || !(32..=128).contains(&token.len())
            || !token.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err(invalid());
        }
        let timeout = Duration::from_millis(timeout_ms.into());
        let mut writer = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), timeout)?;
        writer.set_read_timeout(Some(timeout))?;
        writer.set_write_timeout(Some(timeout))?;
        writer.set_nodelay(true)?;
        writeln!(writer, "Z42/1\t{token}")?;
        let mut input = BufReader::new(writer.try_clone()?);
        let mut lines = Lines::new();
        let deadline = Instant::now() + timeout;
        let mut budget = 4 * 1024 * 1024usize;
        loop {
            let row = record(&mut input)?;
            if Instant::now() > deadline {
                return Err(invalid());
            }
            if row == "READY" {
                break;
            }
            budget = budget.checked_sub(row.len()).ok_or_else(invalid)?;
            let (line, file) = row
                .strip_prefix("BREAK\t")
                .and_then(|s| s.split_once('\t'))
                .ok_or_else(invalid)?;
            let line = line.parse().map_err(|_| invalid())?;
            if line == 0 || file.is_empty() || file.contains('\t') {
                return Err(invalid());
            }
            lines.entry(file.to_owned()).or_default().insert(line);
        }
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                writer,
                next: 0,
                paused: BTreeSet::new(),
                closed: false,
            }),
            changed: Condvar::new(),
        });
        let worker = shared.clone();
        let reader = thread::Builder::new()
            .name("z42-debug-reader".into())
            .spawn(move || worker.listen(input))?;
        Ok((
            Self {
                shared,
                reader: Some(reader),
            },
            lines,
        ))
    }

    pub(super) fn stopped(&self, file: &str, line: u32, column: u32, name: &str) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return;
        }
        let Some(id) = state.next.checked_add(1) else {
            return self.shared.release(&mut state);
        };
        state.next = id;
        let row = format!("STOP\t{id}\t{line}\t{column}\t{file}\t{name}");
        if row.len() > LIMIT as usize
            || row.contains(['\n', '\r'])
            || file.contains('\t')
            || name.contains('\t')
            || writeln!(state.writer, "{row}").is_err()
        {
            return self.shared.release(&mut state);
        }
        state.paused.insert(id);
        while state.paused.contains(&id) {
            state = self
                .shared
                .changed
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    pub(super) fn close(&self) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.closed {
            let _ = state.writer.write_all(b"EXIT\n");
            self.shared.release(&mut state);
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.close();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

#[cfg(test)]
#[path = "transport_tests.rs"]
mod transport_tests;
