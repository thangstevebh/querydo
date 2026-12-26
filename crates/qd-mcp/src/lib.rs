//! What `qd mcp` and `querydo mcp` serve to an AI agent: four tools that show the structure of the
//! databases the user named, and have the server check a statement. No tool runs a statement or
//! returns a row or a document, and no flag makes one.
//!
//! [`Tools`] knows nothing of MCP; [`serve`] puts it on a transport, in the one file that uses
//! `rmcp`. [`run`] is the whole of both commands: the shells only give it their name.

mod check;
mod collections;
mod connection;
mod documents;
mod log;
mod mcp;
mod objects;
mod process;
mod text;
mod tools;

pub use connection::{IDLE_CLOSE, KEYCHAIN_WAIT, MAX_AGE};
pub use mcp::{ServeError, serve};
pub use process::{McpArgs, after_help, run, run_command_line};
pub use text::MAX_ANSWER_CHARS;
pub use tools::{Answer, Call, Options, Outcome, StartError, Tools};
