//! `qd mcp` and `querydo mcp`: the same flags, streams, signals and end for both. Nothing goes to
//! stdout but MCP, and nothing is asked on the terminal, which the client draws on.

use std::ffi::OsString;
use std::io::{self, IsTerminal};
use std::path::PathBuf;

use clap::{Args, FromArgMatches};
use qd_engine::{Engine, KnownHosts, Settings};
use qd_store::{ConnectionStore, Folder, KEYCHAIN_WORD, move_old_folders};
use tokio::signal::unix::{Signal, SignalKind, signal};

use crate::mcp::serve;
use crate::text::shell_word;
use crate::tools::{Options, Tools};

const DONE: i32 = 0;
const FAILED: i32 = 1;
const USAGE: i32 = 2;
const INTERRUPTED: i32 = 130;
const TERMINATED: i32 = 143;

/// Let an AI agent see the structure of saved connections and have a query checked; nothing is run
/// and no row or document leaves this computer
#[derive(Debug, Clone, Args)]
pub struct McpArgs {
    /// A saved connection the agent may use, Production ones included; repeat it for more. The
    /// agent reaches no other
    #[arg(long = "conn", value_name = "NAME", required = true)]
    pub conn: Vec<String>,

    /// Add one line of JSON to FILE for each call of the agent, without the answers; a full path
    #[arg(long, value_name = "FILE")]
    pub log: Option<PathBuf>,
}

/// How to add this very program to a client, and what leaves the computer then.
pub fn after_help() -> String {
    let program = std::env::current_exe().unwrap_or_else(|_| "qd".into());
    let program = shell_word(&program.to_string_lossy());
    format!(
        "\
An MCP client such as Claude Code starts this command and talks to it. To add it there:
  claude mcp add querydo -- {program} mcp --conn shop --conn crm

What the agent can do: list the connections you name, find tables, views and collections, read
their structure, and have the database check a query without running it. No tool runs a statement
or returns a row or a document.

What leaves this computer: every answer goes to the AI provider of the client. Answers hold the
names of connections, schemas, tables and columns, types, defaults, comments, checks, the queries
of views, and errors of the server, which may name its host and login; for Qdrant the names of
collections, vectors and indexed payload keys, and the number of points; for MongoDB the names of
collections, their indexes, validators and number of documents, and the names and types of the keys
inside documents. Never a row, a point, a value of a document or a password.

MongoDB does not say which keys its documents have, so querydo reads up to 200 documents of a
collection on this computer and passes on the names of their keys. Names that look like data, such
as an email or a code, are left out; the name of a person used as a key is not recognized.

Passwords come from the {KEYCHAIN_WORD}, never from QD_PASSWORD. A client that may run commands on this
computer can still run `qd -e` by itself; in Claude Code, a deny rule for Bash(qd *) stops that."
    )
}

/// As [`run`], for a program that has no other command: `args` are its whole command line, `mcp`
/// after the program.
pub fn run_command_line(program: &'static str, args: impl IntoIterator<Item = OsString>) -> i32 {
    let mcp = McpArgs::augment_args(clap::Command::new("mcp")).after_help(after_help());
    let parsed = clap::Command::new(program)
        .subcommand_required(true)
        .subcommand(mcp)
        .try_get_matches_from(args)
        .and_then(|given| {
            let (_, given) = given.subcommand().expect("it is required");
            McpArgs::from_arg_matches(given)
        });
    match parsed {
        Ok(args) => run(program, args),
        Err(error) => {
            let _ = error.print();
            error.exit_code()
        }
    }
}

/// Serves the client on stdin and stdout until it goes or a signal comes; the exit code.
/// `program`: as the user types it. The process has to end with the code: a read of stdin that is under way never does.
pub fn run(program: &str, args: McpArgs) -> i32 {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: cannot start: {error}");
            return FAILED;
        }
    };
    let code = runtime.block_on(serve_process(program, args));
    runtime.shutdown_background();
    code
}

async fn serve_process(program: &str, args: McpArgs) -> i32 {
    let signals = signal(SignalKind::interrupt())
        .and_then(|interrupt| Ok((interrupt, signal(SignalKind::terminate())?)));
    let (interrupt, terminate) = match signals {
        Ok(signals) => signals,
        Err(error) => {
            eprintln!("error: cannot listen for signals: {error}");
            return FAILED;
        }
    };
    let store = move_old_folders(&[Folder::Config]).and_then(|_| ConnectionStore::open_default());
    let store = match store {
        Ok(store) => store,
        Err(error) => {
            eprintln!("error: {error}");
            return USAGE;
        }
    };
    let engine = Engine::with_default_drivers(Settings::default())
        .with_known_hosts(KnownHosts::new(store.known_hosts_path()));
    let options = Options {
        connections: args.conn,
        log: args.log,
    };
    let tools = match Tools::new(engine, store, options) {
        Ok(tools) => tools,
        Err(error) => {
            eprintln!("error: {error}");
            return USAGE;
        }
    };
    if io::stdin().is_terminal() {
        eprintln!(
            "{program} mcp waits for an MCP client, such as Claude Code, on its standard input. \
             Ctrl+C ends it; `{program} mcp --help` says how to add it to a client."
        );
    }
    let mut code = DONE;
    let stop = async { code = first(interrupt, terminate).await };
    let served = serve(tools, tokio::io::stdin(), tokio::io::stdout(), stop).await;
    if let Err(error) = served {
        eprintln!("error: {error}");
        return FAILED;
    }
    code
}

async fn first(mut interrupt: Signal, mut terminate: Signal) -> i32 {
    tokio::select! {
        _ = interrupt.recv() => INTERRUPTED,
        _ = terminate.recv() => TERMINATED,
    }
}
