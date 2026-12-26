//! `qd`: runs SQL against a database from the command line.

mod app;
mod check;
mod cli;
mod collections;
mod confirm;
mod conn;
mod connect;
mod copy;
mod document_schema;
mod documents;
mod exit;
mod export;
mod files;
mod import;
mod input;
mod insert;
mod output;
mod points;
mod reading;
mod report;
mod schema;
mod signals;
mod sql_format;
mod ssh;
mod table;

use clap::Parser;

fn main() {
    let mut cli = cli::Cli::parse();
    if let Some(cli::Command::Mcp(args)) = cli.command {
        std::process::exit(qd_mcp::run("qd", args));
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("cannot start the tokio runtime");
    let exit = match cli.command.take() {
        Some(cli::Command::Conn { action }) => runtime.block_on(conn::run(action)),
        Some(cli::Command::Format {
            file,
            dialect,
            url,
            conn,
        }) => sql_format::run(file.as_deref(), dialect, url.as_deref(), conn.as_deref()),
        Some(cli::Command::Schema {
            name,
            ddl,
            sizes,
            url,
            conn,
            ssh,
            format,
        }) => runtime.block_on(schema::run(schema::Request {
            conn: conn.as_deref(),
            url: url.as_deref(),
            ssh: &ssh,
            name: name.as_deref(),
            ddl,
            sizes,
            format,
        })),
        Some(cli::Command::Points(args)) => runtime.block_on(points::run(args)),
        Some(cli::Command::Documents(args)) => runtime.block_on(documents::run(*args)),
        Some(cli::Command::Check(args)) => runtime.block_on(check::run(args)),
        Some(cli::Command::Mcp(_)) => unreachable!("it has a runtime of its own"),
        Some(cli::Command::Export(args)) => runtime.block_on(export::run(args)),
        Some(cli::Command::Copy(args)) => runtime.block_on(copy::run(args)),
        Some(cli::Command::Import(args)) => runtime.block_on(import::run(args)),
        None => runtime.block_on(app::run(cli)),
    };
    // Without waiting for the runtime: a sink thread may still sit on a write to a closed pipe.
    std::process::exit(exit.code());
}
