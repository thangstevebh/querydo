//! An MCP client that starts the real program, as Claude Code does. The tests of `apps/cli` and
//! `apps/desktop` take this file, one for `qd mcp`, the other for `querydo mcp`.

#[path = "../../../qd-driver/src/time_limit.rs"]
mod time_limit;

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Claude Code kills a server half a second after it asked it to stop.
pub fn end_limit() -> Duration {
    time_limit::on_this_cpu(Duration::from_millis(500))
}

const ANSWER: Duration = Duration::from_secs(10);

pub struct Client {
    child: Child,
    input: Option<ChildStdin>,
    output: Receiver<String>,
    errors: Option<JoinHandle<String>>,
    /// Everything it wrote to stdout.
    pub said: String,
    asked: u64,
}

pub struct Ended {
    pub code: Option<i32>,
    pub took: Duration,
    pub stdout: String,
    pub stderr: String,
}

impl Client {
    /// `command` with its arguments, `mcp` among them.
    pub fn start(command: &mut Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (sender, output) = channel();
        let stdout = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if sender.send(line.unwrap()).is_err() {
                    return;
                }
            }
        });
        let mut stderr = child.stderr.take().unwrap();
        let errors = std::thread::spawn(move || {
            let mut text = String::new();
            stderr.read_to_string(&mut text).unwrap();
            text
        });
        Self {
            input: child.stdin.take(),
            child,
            output,
            errors: Some(errors),
            said: String::new(),
            asked: 0,
        }
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// In the protocol of 2026-07-28: each request says who asks.
    pub fn send(&mut self, method: &str, mut params: Value) -> u64 {
        self.asked += 1;
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": { "name": "process-test", "version": "1" },
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        let id = self.asked;
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        writeln!(self.input.as_mut().unwrap(), "{request}").unwrap();
        id
    }

    /// Every line of the output is a message.
    pub fn next(&mut self) -> Value {
        let line = match self.output.recv_timeout(ANSWER) {
            Ok(line) => line,
            Err(RecvTimeoutError::Timeout) => panic!("no answer in {ANSWER:?}"),
            Err(RecvTimeoutError::Disconnected) => panic!("it ended instead of answering"),
        };
        self.said.push_str(&line);
        self.said.push('\n');
        let message: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("{line}"));
        assert_eq!(message["jsonrpc"], "2.0", "{line}");
        message
    }

    pub fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.send(method, params);
        let answer = self.next();
        assert_eq!(answer["id"], id, "{answer}");
        assert!(answer["error"].is_null(), "{answer}");
        answer["result"].clone()
    }

    pub fn discover(&mut self) -> Value {
        self.request("server/discover", json!({}))
    }

    pub fn send_call(&mut self, tool: &str, arguments: Value) -> u64 {
        self.send(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        )
    }

    /// The text and whether it is an error.
    pub fn call(&mut self, tool: &str, arguments: Value) -> (String, bool) {
        let params = json!({ "name": tool, "arguments": arguments });
        let result = self.request("tools/call", params);
        let text = result["content"][0]["text"].as_str().unwrap().to_owned();
        (text, result["isError"] == true)
    }

    pub fn close_input(&mut self) {
        self.input = None;
    }

    /// Waits for the end; the caller has just asked for it.
    pub fn ended(mut self) -> Ended {
        let started = Instant::now();
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "it does not end"
            );
            std::thread::sleep(Duration::from_millis(1));
        };
        let took = started.elapsed();
        while let Ok(line) = self.output.recv_timeout(Duration::from_secs(1)) {
            let _: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("{line}"));
            self.said.push_str(&line);
        }
        Ended {
            code: status.code(),
            took,
            stdout: std::mem::take(&mut self.said),
            stderr: self.errors.take().unwrap().join().unwrap(),
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
