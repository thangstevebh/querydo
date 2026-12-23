//! `--log <file>`: one line of JSON for each call of the agent, never its answer. A call that
//! cannot be written down gets no answer.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

use chrono::{Local, SecondsFormat};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::tools::Outcome;

pub struct CallLog {
    file: Mutex<LogFile>,
}

struct LogFile {
    file: File,
    /// The last line did not go out whole, so the next one starts a line of its own.
    torn: bool,
}

#[derive(Serialize)]
struct Line<'a> {
    at: String,
    session: u32,
    client: Option<&'a str>,
    tool: &'a str,
    connection: Option<&'a str>,
    arguments: &'a Map<String, Value>,
    outcome: &'static str,
    ms: u64,
    chars: usize,
}

impl CallLog {
    /// Only the owner of the computer reads a file made here. One that is there is added to.
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(path)?;
        Ok(Self {
            file: Mutex::new(LogFile { file, torn: false }),
        })
    }

    /// In one write, so that several servers can share the file.
    fn write(&self, line: &Line<'_>) -> io::Result<()> {
        let mut log = self.file.lock().unwrap();
        let mut bytes = Vec::new();
        if log.torn {
            bytes.push(b'\n');
        }
        serde_json::to_writer(&mut bytes, line)?;
        bytes.push(b'\n');
        let written = loop {
            match log.file.write(&bytes) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                written => break written?,
            }
        };
        log.torn = written != 0 && written != bytes.len();
        if written == bytes.len() {
            Ok(())
        } else {
            Err(io::Error::from(io::ErrorKind::WriteZero))
        }
    }
}

/// A call under way. Dropped before it is finished, it is written down as cancelled: the client
/// went, or the server stops.
pub struct Entry<'a> {
    log: &'a CallLog,
    started: Instant,
    client: Option<String>,
    tool: String,
    connection: Option<String>,
    arguments: Map<String, Value>,
    finished: bool,
}

impl<'a> Entry<'a> {
    pub fn new(
        log: &'a CallLog,
        client: Option<String>,
        tool: String,
        connection: Option<String>,
        arguments: Map<String, Value>,
    ) -> Self {
        Self {
            log,
            started: Instant::now(),
            client,
            tool,
            connection,
            arguments,
            finished: false,
        }
    }

    pub fn finish(mut self, outcome: Outcome, chars: usize) -> io::Result<()> {
        self.finished = true;
        self.write(outcome, chars)
    }

    fn write(&self, outcome: Outcome, chars: usize) -> io::Result<()> {
        self.log.write(&Line {
            at: Local::now().to_rfc3339_opts(SecondsFormat::Secs, false),
            session: std::process::id(),
            client: self.client.as_deref(),
            tool: &self.tool,
            connection: self.connection.as_deref(),
            arguments: &self.arguments,
            outcome: outcome.word(),
            ms: u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX),
            chars,
        })
    }
}

impl Drop for Entry<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.write(Outcome::Cancelled, 0);
        }
    }
}
