//! `querydo mcp`: the app's own program serves an MCP client without starting the app. What it
//! answers and how it ends is the same code as `qd mcp`, tested in `apps/cli/tests/mcp.rs`.

#[allow(dead_code)]
#[path = "../../../crates/qd-mcp/tests/common/process.rs"]
mod process;

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

use process::{Client, end_limit};
use qd_core::{ConnectionConfig, DbKind};
use qd_store::{AddOptions, ConnectionStore, MemorySecrets, Prompt};
use serde_json::json;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let name = format!("querydo-mcp-{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_querydo"));
        command
            .arg("mcp")
            .args(args)
            .env("QD_CONFIG_DIR", self.0.join("config"))
            .env("QD_DATA_DIR", self.0.join("data"))
            .env_remove("QD_PASSWORD");
        command
    }

    fn output(&self, args: &[&str]) -> Output {
        let mut command = self.command(args);
        command.stdin(Stdio::null()).output().unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn it_serves_a_client_and_leaves_nothing_of_the_app() {
    let dir = Dir::new("serves");
    let mut config = ConnectionConfig::new(DbKind::Sqlite);
    config.path = Some(dir.0.join("shop.db"));
    ConnectionStore::new(dir.0.join("config"), Arc::new(MemorySecrets::default()))
        .add("shop", &config, AddOptions::default(), None, Prompt::Never)
        .unwrap();

    let mut client = Client::start(&mut dir.command(&["--conn", "shop"]));
    let found = client.discover();
    assert!(found["capabilities"]["tools"].is_object(), "{found}");
    let list = client.call("list_connections", json!({}));
    assert_eq!(list, ("shop (SQLite)".to_owned(), false));
    client.close_input();
    let ended = client.ended();
    assert_eq!(ended.code, Some(0), "{}", ended.stderr);
    assert!(ended.took < end_limit(), "{:?}", ended.took);
    assert_eq!(ended.stderr, "");
    assert!(!dir.0.join("data").exists(), "a log or a workspace");
}

#[test]
fn a_wrong_command_line_opens_no_window() {
    let dir = Dir::new("wrong");
    for (args, says) in [
        (vec![], "--conn <NAME>"),
        (vec!["--conn", "shop", "--url", "x"], "--url"),
        (
            vec!["--conn", "shop", "--log", "calls.log"],
            "the log needs a full path",
        ),
    ] {
        let ran = dir.output(&args);
        let stderr = String::from_utf8(ran.stderr).unwrap();
        assert_eq!(ran.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(
            stderr.starts_with("error: ") && stderr.contains(says),
            "{args:?}: {stderr}"
        );
        assert!(ran.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn the_help_names_this_program() {
    let ran = Dir::new("help").output(&["--help"]);
    let help = String::from_utf8(ran.stdout).unwrap();
    let add = format!(
        "claude mcp add querydo -- {} mcp --conn shop",
        env!("CARGO_BIN_EXE_querydo")
    );
    assert_eq!(ran.status.code(), Some(0), "{help}");
    assert!(help.contains("Usage: querydo mcp"), "{help}");
    assert!(help.contains(&add), "no `{add}` in\n{help}");
}
