//! The lines to and from the tool, and the time they carry.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

pub enum Recv {
    Line(String),
    /// The tool closed its output.
    Closed,
    /// No line within the wait.
    Quiet,
}

pub trait Wire {
    fn send(&mut self, line: &str) -> std::io::Result<()>;
    fn recv(&mut self, wait: Duration) -> Recv;
    /// Milliseconds since the epoch.
    fn now(&mut self) -> i64;
    /// How long the tool has owed a line: since it last sent one, or was last sent one.
    fn quiet_for(&mut self) -> Duration;
}

/// A tool running as a child process. Every line, both ways, goes to `evidence`.
pub struct ProcessWire<E: Write> {
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    heard: Instant,
    evidence: E,
}

impl<E: Write> ProcessWire<E> {
    /// `child` must have piped stdin and stdout.
    pub fn new(child: &mut Child, evidence: E) -> ProcessWire<E> {
        let out = child.stdout.take().expect("piped");
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut out = BufReader::new(out);
            let mut line = Vec::new();
            while matches!(out.read_until(b'\n', &mut line), Ok(n) if n > 0) {
                if tx
                    .send(String::from_utf8_lossy(&line).into_owned())
                    .is_err()
                {
                    break;
                }
                line.clear();
            }
        });
        ProcessWire {
            stdin: child.stdin.take(),
            lines,
            heard: Instant::now(),
            evidence,
        }
    }

    /// Closes the tool's input, which asks it to end.
    pub fn close(&mut self) {
        self.stdin = None;
    }
}

impl<E: Write> Wire for ProcessWire<E> {
    fn send(&mut self, line: &str) -> std::io::Result<()> {
        let _ = writeln!(self.evidence, "{line}");
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::BrokenPipe))?;
        writeln!(stdin, "{line}")?;
        stdin.flush()?;
        self.heard = Instant::now();
        Ok(())
    }

    fn recv(&mut self, wait: Duration) -> Recv {
        match self.lines.recv_timeout(wait) {
            Ok(line) => {
                self.heard = Instant::now();
                let _ = self.evidence.write_all(line.as_bytes());
                Recv::Line(line)
            }
            Err(RecvTimeoutError::Timeout) => Recv::Quiet,
            Err(RecvTimeoutError::Disconnected) => Recv::Closed,
        }
    }

    fn now(&mut self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64)
    }

    fn quiet_for(&mut self) -> Duration {
        self.heard.elapsed()
    }
}
