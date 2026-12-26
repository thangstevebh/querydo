//! What the connection dialog shows for each type of database, word for word. Moving code must not
//! change it.

use std::fmt::Write as _;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{App, TestAppContext, Window};
use qd_core::{ConnectionConfig, Database, ReachedBy};
use qd_store::{AddOptions, MySqlProduct, Prompt};

#[allow(dead_code)]
mod common;

use common::*;

/// Each Type of the dialog, servers, files, then what takes no SQL, as it lists them, from
/// `qd-core`: a new database turns the snapshots red until its texts are read.
fn types() -> Vec<&'static str> {
    let mut kinds = Database::ALL.to_vec();
    kinds.sort_by_key(|kind| {
        let file = kind.reach().reached_by == ReachedBy::File;
        (kind.sql().is_none(), file)
    });
    kinds
        .iter()
        .flat_map(|kind| kind.schemes())
        .map(|scheme| -> &'static str { format!("type-{scheme}").leak() })
        .collect()
}

const GENERAL: [&str; 17] = [
    "field-name",
    "field-file",
    "field-host",
    "field-port",
    "field-dns",
    "field-this-server",
    "field-host-hint",
    "field-database",
    "field-user",
    "field-password",
    "field-password-hint",
    "field-login-database",
    "field-read-only",
    "field-read-only-hint",
    "field-read-only-always",
    "field-exact-floats",
    "field-exact-floats-hint",
];

const TLS: [&str; 6] = [
    "field-tls-mode",
    "tls-warning",
    "field-ca-file",
    "field-client-cert",
    "field-client-cert-hint",
    "field-client-key",
];

fn show(window: &mut Window, id: &'static str, cx: &mut App) {
    window.click(id, cx);
    window.render_frame(cx);
}

fn say(said: &mut String, window: &Window, ids: &[&'static str]) {
    for id in ids {
        let Some(found) = window.try_find(*id) else {
            continue;
        };
        write!(said, "  {id}: {:?}", found.label().unwrap_or_default()).unwrap();
        if let Some(value) = found.value() {
            write!(said, ", value {value:?}").unwrap();
        }
        if let Some(text) = found.placeholder() {
            write!(said, ", placeholder {text:?}").unwrap();
        }
        if let Some(on) = found.checked() {
            write!(said, ", {}", if on { "on" } else { "off" }).unwrap();
        }
        if found.disabled() == Some(true) {
            said.push_str(", disabled");
        }
        said.push('\n');
    }
}

/// The snapshots hold what the dialog says on macOS; Linux has its own words for two things.
fn as_on_macos(said: String) -> String {
    if !cfg!(target_os = "linux") {
        return said;
    }
    assert!(!said.contains("macOS"), "{said}");
    said.replace("the keyring", "the macOS Keychain")
        .replace("System certificates", "macOS certificates")
}

fn say_dialog(said: &mut String, window: &mut Window, cx: &mut App) {
    say(said, window, &GENERAL);
    say(said, window, &["page-general", "page-ssh", "page-tls"]);
    if window.try_find("page-tls").is_none() {
        return;
    }
    show(window, "page-tls", cx);
    say(said, window, &TLS);
    show(window, "field-tls-mode", cx);
    for mode in (0_usize..).map_while(|ix| window.try_find(("tls-mode", ix))) {
        let (name, does) = (mode.label().unwrap(), mode.description().unwrap());
        let mark = if mode.checked() == Some(true) {
            "✓ "
        } else {
            ""
        };
        writeln!(said, "    {mark}{name}: {does}").unwrap();
    }
    window.press("escape", cx);
    window.render_frame(cx);
    show(window, "page-general", cx);
}

#[gpui_kit::test]
async fn a_new_connection_of_each_type(cx: &mut TestAppContext) {
    let window = open(cx, &store(&[]));
    let mut said = String::new();
    act(cx, window, |window, cx| {
        window.press(&common::key("cmd-n"), cx);
        window.render_frame(cx);
        show(window, "field-type", cx);
        let mut shown: Vec<_> = types()
            .iter()
            .map(|id| {
                let found = window.find(*id);
                let name = found.label().unwrap().to_owned();
                (f32::from(found.bounds().origin.y), name)
            })
            .collect();
        shown.sort_by(|a, b| a.0.total_cmp(&b.0));
        let names: Vec<_> = shown.into_iter().map(|(_, name)| name).collect();
        window.press("escape", cx);
        window.render_frame(cx);
        writeln!(said, "{}", names.join(" | ")).unwrap();
        writeln!(said, "opens as").unwrap();
        say_dialog(&mut said, window, cx);
        for host in ["127.0.0.1", "db.example.com"] {
            pick_type(window, "type-postgres", cx);
            fill(window, "field-host", host, cx);
            window.render_frame(cx);
            for id in types() {
                pick_type(window, id, cx);
                writeln!(said, "{id}, {host}").unwrap();
                say_dialog(&mut said, window, cx);
            }
        }
    });
    insta::assert_snapshot!(as_on_macos(said));
}

/// The type an open connection has in the dialog, and TLS that was never chosen.
#[gpui_kit::test]
async fn a_saved_connection_of_each_type(cx: &mut TestAppContext) {
    let saved = store(&[]);
    for (name, url, product) in [
        ("1 pg", "postgres://qd@127.0.0.1:1/shop", None),
        ("2 my", "mysql://qd@127.0.0.1:1/shop", None),
        (
            "3 ma",
            "mariadb://qd@127.0.0.1:1/shop",
            Some(MySqlProduct::MariaDb),
        ),
        ("4 ms", "sqlserver://qd@127.0.0.1:1/shop", None),
        ("5 lite", "sqlite:///tmp/shop.db", None),
        ("6 vectors", "qdrant://127.0.0.1:1", None),
        (
            "7 docs",
            "mongodb://qd@127.0.0.1:1,127.0.0.1:2/shop?replicaSet=rs0&authSource=shop",
            None,
        ),
    ] {
        let (config, _) = ConnectionConfig::from_url(url).unwrap();
        let options = AddOptions {
            product,
            ..AddOptions::default()
        };
        saved
            .store
            .add(name, &config, options, None, Prompt::Never)
            .unwrap();
    }
    let window = open(cx, &saved);
    settle(cx, window, "the rows", |window, _| {
        window.try_find(row(6)).is_some()
    })
    .await;
    let mut said = String::new();
    for ix in 0..7 {
        act(cx, window, |window, cx| {
            let row = window.find(row(ix));
            let (name, kind) = (row.label().unwrap(), row.description().unwrap());
            writeln!(said, "{name} · {kind}").unwrap();
            window.right_click(common::row(ix), cx);
            window.click("menu-edit", cx);
        });
        settle(cx, window, "the dialog", |window, _| {
            shows(window, "field-type")
        })
        .await;
        act(cx, window, |window, cx| {
            say(&mut said, window, &["field-type"]);
            say_dialog(&mut said, window, cx);
            window.press("escape", cx);
        });
        dialog_closed(cx, window).await;
    }
    insta::assert_snapshot!(as_on_macos(said));
}
