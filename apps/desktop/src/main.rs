use std::env;

fn main() {
    // No window, log or workspace: an AI agent's client starts this one.
    if env::args_os().nth(1).is_some_and(|first| first == "mcp") {
        std::process::exit(qd_mcp::run_command_line("querydo", env::args_os()));
    }
    qd_desktop::run();
}
