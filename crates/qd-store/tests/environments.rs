//! Environments in `connections.toml`, and the read-only flag and environment of a saved
//! connection.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use qd_core::ConnectionConfig;
use qd_store::{
    AddOptions, ConnectionStore, Environment, EnvironmentColor, EnvironmentId, MemorySecrets,
    Prompt, Safety, SkippedKind, StoreError, Update,
};

fn store(name: &str) -> (ConnectionStore, PathBuf) {
    let dir = std::env::temp_dir().join(format!("qd-store-env-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let secrets = Arc::new(MemorySecrets::default());
    (ConnectionStore::new(&dir, secrets), dir)
}

fn config(url: &str) -> ConnectionConfig {
    ConnectionConfig::from_url(url).unwrap().0
}

fn pg() -> ConnectionConfig {
    config("postgres://qd@127.0.0.1/qd_test")
}

fn add(store: &ConnectionStore, name: &str, options: AddOptions) {
    store
        .add(name, &pg(), options, None, Prompt::Never)
        .unwrap();
}

fn text(store: &ConnectionStore) -> String {
    fs::read_to_string(store.path()).unwrap()
}

fn names(environments: &[Environment]) -> Vec<&str> {
    environments.iter().map(|e| e.name.as_str()).collect()
}

fn production() -> Environment {
    Environment::built_in()[0].clone()
}

fn minutes(count: u64) -> Option<Duration> {
    Some(Duration::from_secs(count * 60))
}

fn uat() -> Environment {
    Environment {
        id: EnvironmentId::new(),
        name: "UAT".to_owned(),
        label: "UAT".to_owned(),
        color: EnvironmentColor::Purple,
        read_only: false,
        safety: Safety {
            confirm: true,
            manual_commit: false,
            idle_close: minutes(2),
            idle_rollback: minutes(5),
        },
    }
}

const PRODUCTION: &str = "a2f09666-fc99-4ef0-8265-2fec12bfb32c";

#[test]
fn a_file_without_environments_reads_the_built_in_ones() {
    let (store, dir) = store("built-in");
    let listing = store.list().unwrap();
    assert_eq!(
        names(&listing.environments),
        ["Production", "Staging", "Development"]
    );
    assert_eq!(listing.environments, Environment::built_in());
    assert!(listing.skipped_environments.is_empty());
    assert!(!store.path().exists(), "reading writes nothing");

    let m3 = "version = 1\n\n[[connections]]\nid = \"0b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42\"\nname = \"a\"\nkind = \"postgres\"\n";
    fs::write(store.path(), m3).unwrap();
    assert_eq!(store.environments().unwrap(), Environment::built_in());
    assert_eq!(text(&store), m3, "reading writes nothing");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn the_first_write_puts_the_built_in_ones_in_the_file() {
    let (store, _) = store("first-write");
    let m3 = "# mine\nversion = 1\n\n[[connections]]\nid = \"0b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42\"\nname = \"a\" # kept\nkind = \"postgres\"\nfolder = \"Work\"\n";
    fs::write(store.path(), m3).unwrap();
    add(&store, "b", AddOptions::default());
    let written = text(&store);
    let environments = written.find("[[environments]]").unwrap();
    assert!(
        written.starts_with("# mine\nversion = 1\n\n[[environments]]\nid = \"a2f09666-"),
        "{written}"
    );
    assert!(environments < written.find("[[connections]]").unwrap());
    assert_eq!(written.matches("[[environments]]").count(), 3);
    assert!(written.contains("name = \"a\" # kept\nkind = \"postgres\"\nfolder = \"Work\"\n"));
    assert_eq!(store.environments().unwrap(), Environment::built_in());

    add(&store, "c", AddOptions::default());
    assert_eq!(text(&store).matches("[[environments]]").count(), 3);
}

#[test]
fn removing_every_environment_leaves_an_empty_list() {
    let (store, _) = store("remove-all");
    for environment in Environment::built_in() {
        store.remove_environment(environment.id).unwrap();
    }
    assert!(store.environments().unwrap().is_empty());
    assert!(
        text(&store).contains("environments = []\n"),
        "{}",
        text(&store)
    );
    add(&store, "a", AddOptions::default());
    assert!(store.environments().unwrap().is_empty(), "they stay gone");

    let uat = uat();
    store.add_environment(&uat).unwrap();
    assert_eq!(store.environments().unwrap(), std::slice::from_ref(&uat));
    assert!(
        !text(&store).contains("environments = []"),
        "{}",
        text(&store)
    );
    store.remove_environment(uat.id).unwrap();
    assert!(text(&store).contains("environments = []\n"));
}

#[test]
fn removing_an_environment_in_use_takes_its_connections_off_it() {
    let (store, _) = store("remove-in-use");
    let [production, staging, _] = Environment::built_in();
    let on = |id: EnvironmentId| AddOptions {
        environment: Some(id),
        ..AddOptions::default()
    };
    add(&store, "p1", on(production.id));
    add(&store, "s1", on(staging.id));
    add(&store, "none", AddOptions::default());
    add(
        &store,
        "p2",
        AddOptions {
            read_only: true,
            ..on(production.id)
        },
    );
    let ids: Vec<_> = ["p1", "p2"].map(|name| store.find(name).unwrap().id).into();

    let removal = store.remove_environment(production.id).unwrap();
    assert_eq!(removal.removed, production);
    assert_eq!(removal.detached, ids);
    let written = text(&store);
    assert_eq!(
        written.matches("environment = ").count(),
        1,
        "only s1 keeps one: {written}"
    );
    assert!(!written.contains(PRODUCTION), "{written}");
    let listing = store.list().unwrap();
    let find = |name: &str| listing.connections.iter().find(|c| c.name == name).unwrap();
    assert_eq!(find("p1").environment, None);
    assert_eq!(find("s1").environment, Some(staging.id));
    assert!(find("p2").read_only, "the flag stays with the connection");
    assert!(matches!(
        store.remove_environment(production.id),
        Err(StoreError::EnvironmentNotFound(_))
    ));
}

#[test]
fn a_connection_on_a_missing_environment_has_none() {
    let (store, _) = store("missing-id");
    let gone = "11111111-2222-4333-8444-555555555555";
    let file = format!(
        "version = 1\nenvironments = []\n\n[[connections]]\nid = \"0b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42\"\nname = \"a\"\nkind = \"postgres\"\nenvironment = \"{gone}\"\n"
    );
    fs::write(store.path(), &file).unwrap();
    let listing = store.list().unwrap();
    let saved = &listing.connections[0];
    assert_eq!(saved.environment, Some(gone.parse().unwrap()));
    assert_eq!(listing.environment_of(saved), None);
    assert_eq!(listing.safety_of(saved), Safety::NO_ENVIRONMENT);
    add(&store, "b", AddOptions::default());
    assert!(text(&store).starts_with(&file), "the id stays in the file");
}

#[test]
fn a_connection_gets_the_safety_of_its_environment() {
    let (store, _) = store("safety");
    let [production, staging, _] = Environment::built_in();
    add(
        &store,
        "p",
        AddOptions {
            environment: Some(production.id),
            ..AddOptions::default()
        },
    );
    add(
        &store,
        "s",
        AddOptions {
            environment: Some(staging.id),
            ..AddOptions::default()
        },
    );
    add(&store, "none", AddOptions::default());
    let listing = store.list().unwrap();
    let safety: Vec<Safety> = listing
        .connections
        .iter()
        .map(|saved| listing.safety_of(saved))
        .collect();
    assert_eq!(
        safety,
        [production.safety, staging.safety, Safety::NO_ENVIRONMENT]
    );
    assert_eq!(
        Safety::NO_ENVIRONMENT,
        Safety {
            confirm: true,
            manual_commit: false,
            idle_close: minutes(2),
            idle_rollback: minutes(5),
        }
    );
}

#[test]
fn unusable_environments_are_skipped_and_kept() {
    let (store, _) = store("skip");
    let table = |id: &str, name: &str, rest: &str| {
        format!("[[environments]]\nid = \"{id}\"\nname = \"{name}\"\n{rest}\n")
    };
    let ok = "label = \"L\"\ncolor = \"blue\"\n";
    let cases = [
        (
            "no-id",
            "[[environments]]\nname = \"no-id\"\nlabel = \"L\"\ncolor = \"blue\"\n\n".to_owned(),
            "`id` is missing",
        ),
        ("bad-id", table("prod", "bad-id", ok), "`id` is not a UUID"),
        (
            "-dash",
            table("01000000-0000-4000-8000-000000000001", "-dash", ok),
            "the environment name must not start with `-`",
        ),
        (
            "no-label",
            table(
                "01000000-0000-4000-8000-000000000002",
                "no-label",
                "color = \"blue\"\n",
            ),
            "`label` is missing",
        ),
        (
            "long-label",
            table(
                "01000000-0000-4000-8000-000000000003",
                "long-label",
                "label = \"123456789\"\ncolor = \"blue\"\n",
            ),
            "the environment label must be at most 8 characters long",
        ),
        (
            "no-color",
            table(
                "01000000-0000-4000-8000-000000000004",
                "no-color",
                "label = \"L\"\n",
            ),
            "`color` is missing",
        ),
        (
            "pink",
            table(
                "01000000-0000-4000-8000-000000000005",
                "pink",
                "label = \"L\"\ncolor = \"pink\"\n",
            ),
            "`color` must be one of red, orange, amber, green, teal, blue, purple, gray",
        ),
        (
            "yes",
            table(
                "01000000-0000-4000-8000-000000000006",
                "yes",
                &format!("{ok}confirm = \"yes\"\n"),
            ),
            "`confirm` must be true or false",
        ),
        (
            "spaced",
            table(
                "01000000-0000-4000-8000-000000000007",
                "spaced",
                &format!("{ok}idle_close = \"5 min\"\n"),
            ),
            "`idle_close` must be a time such as \"30s\", \"5m\", \"1h\", or \"never\"",
        ),
        (
            "zero",
            table(
                "01000000-0000-4000-8000-000000000008",
                "zero",
                &format!("{ok}idle_rollback = \"0m\"\n"),
            ),
            "`idle_rollback` must be a time such as \"30s\", \"5m\", \"1h\", or \"never\"",
        ),
        (
            "number",
            table(
                "01000000-0000-4000-8000-000000000009",
                "number",
                &format!("{ok}idle_close = 300\n"),
            ),
            "`idle_close` must be text",
        ),
    ];
    let mut file = "version = 1\n\n".to_owned();
    file.push_str(&table("02000000-0000-4000-8000-000000000001", "Good", ok));
    for (_, case, _) in &cases {
        file.push_str(case);
    }
    file.push_str(&table("02000000-0000-4000-8000-000000000002", "GOOD", ok));
    file.push_str(&table("02000000-0000-4000-8000-000000000001", "other", ok));
    fs::write(store.path(), &file).unwrap();

    let listing = store.list().unwrap();
    assert_eq!(names(&listing.environments), ["Good"]);
    let mut expected: Vec<(String, String)> = cases
        .iter()
        .map(|(name, _, reason)| (name.to_string(), reason.to_string()))
        .collect();
    expected.push(("GOOD".into(), "an earlier environment has this name".into()));
    expected.push(("other".into(), "an earlier environment has this id".into()));
    let skipped: Vec<(String, String)> = listing
        .skipped_environments
        .iter()
        .map(|s| {
            assert_eq!(s.kind, SkippedKind::Environment);
            (s.name.clone().unwrap_or_default(), s.reason.clone())
        })
        .collect();
    assert_eq!(skipped, expected);
    assert!(listing.skipped.is_empty(), "no connection is skipped");
    let first = &listing.skipped_environments[0];
    assert_eq!(first.line, 9);
    assert_eq!(
        first.to_string(),
        "line 9: environment `no-id`: `id` is missing"
    );

    add(&store, "a", AddOptions::default());
    assert!(
        text(&store).starts_with(&file),
        "skipped tables stay as written"
    );
    let taken = Environment {
        name: "PINK".to_owned(),
        ..uat()
    };
    assert!(
        matches!(
            store.add_environment(&taken),
            Err(StoreError::EnvironmentNameTaken(_))
        ),
        "an unreadable environment keeps its name"
    );
}

#[test]
fn keys_left_out_take_the_defaults() {
    let (store, _) = store("defaults");
    fs::write(
        store.path(),
        "version = 1\n\n[[environments]]\nid = \"02000000-0000-4000-8000-000000000001\"\nname = \"Bare\"\nlabel = \"B\"\ncolor = \"teal\"\n\n[[environments]]\nid = \"02000000-0000-4000-8000-000000000002\"\nname = \"Never\"\nlabel = \"N\"\ncolor = \"gray\"\nconfirm = false\nidle_close = \"never\"\nidle_rollback = \"90s\"\n",
    )
    .unwrap();
    let environments = store.environments().unwrap();
    assert_eq!(environments[0].safety, Safety::NO_ENVIRONMENT);
    assert!(!environments[0].read_only);
    assert_eq!(
        environments[1].safety,
        Safety {
            confirm: false,
            manual_commit: false,
            idle_close: None,
            idle_rollback: Some(Duration::from_secs(90)),
        }
    );
}

#[test]
fn bad_environment_keys_on_a_connection_skip_it() {
    let (store, _) = store("bad-connection-keys");
    let connection = |id: &str, name: &str, key: &str| {
        format!("[[connections]]\nid = \"{id}\"\nname = \"{name}\"\nkind = \"postgres\"\n{key}\n\n")
    };
    let file = format!(
        "version = 1\nenvironments = []\n\n{}{}{}{}",
        connection(
            "03000000-0000-4000-8000-000000000001",
            "word",
            "environment = \"Production\""
        ),
        connection(
            "03000000-0000-4000-8000-000000000002",
            "number",
            "environment = 1"
        ),
        connection(
            "03000000-0000-4000-8000-000000000003",
            "yes",
            "read_only = \"yes\""
        ),
        connection(
            "03000000-0000-4000-8000-000000000004",
            "fine",
            "read_only = false"
        ),
    );
    fs::write(store.path(), &file).unwrap();
    let listing = store.list().unwrap();
    let skipped: Vec<String> = listing.skipped.iter().map(ToString::to_string).collect();
    assert_eq!(
        skipped,
        [
            "line 4: connection `word`: `environment` is not a UUID",
            "line 10: connection `number`: `environment` must be text",
            "line 16: connection `yes`: `read_only` must be true or false",
        ]
    );
    assert_eq!(listing.connections.len(), 1);
    assert!(!listing.connections[0].read_only);
}

#[test]
fn the_read_only_flag_and_environment_round_trip() {
    let (store, _) = store("round-trip");
    let saved = store
        .add(
            "prod",
            &pg(),
            AddOptions {
                environment: Some(production().id),
                read_only: true,
                ..AddOptions::default()
            },
            None,
            Prompt::Never,
        )
        .unwrap();
    assert!(saved.read_only && saved.config.read_only);
    assert!(
        text(&store).contains(&format!(
            "name = \"prod\"\nkind = \"postgres\"\nhost = \"127.0.0.1\"\ndatabase = \"qd_test\"\nuser = \"qd\"\nenvironment = \"{PRODUCTION}\"\nread_only = true\n"
        )),
        "{}",
        text(&store)
    );
    let found = store.find("prod").unwrap();
    assert_eq!(found, saved);
    assert!(
        found.config.read_only,
        "a session opened with it is read-only"
    );

    // The desktop dialog builds its config from scratch, so `read_only` there is false.
    let mut from_dialog = config("postgres://qd@127.0.0.1/orders");
    from_dialog.read_only = false;
    let updated = store
        .update(
            "prod",
            Update {
                config: Some(&from_dialog),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap();
    assert!(updated.saved.read_only && updated.saved.config.read_only);
    assert!(store.find("prod").unwrap().read_only);
    assert_eq!(
        store.find("prod").unwrap().environment,
        Some(production().id)
    );

    let mut asks_for_it = pg();
    asks_for_it.read_only = true;
    let plain = store
        .add(
            "plain",
            &asks_for_it,
            AddOptions::default(),
            None,
            Prompt::Never,
        )
        .unwrap();
    assert!(
        !plain.read_only && !plain.config.read_only,
        "add takes the flag from its options only"
    );

    store
        .update(
            "prod",
            Update {
                read_only: Some(false),
                environment: Some(None),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap();
    let found = store.find("prod").unwrap();
    assert!(!found.read_only && !found.config.read_only);
    assert_eq!(found.environment, None);
    let written = text(&store);
    assert!(!written.contains("read_only = true\n\n[[connections]]"));
    assert!(!written.contains("environment ="), "{written}");
}

#[test]
fn a_hand_written_read_only_false_stays() {
    let (store, _) = store("false-stays");
    let file = "version = 1\nenvironments = []\n\n[[connections]]\nid = \"03000000-0000-4000-8000-000000000001\"\nname = \"a\"\nkind = \"postgres\"\nread_only = false # not yet\n";
    fs::write(store.path(), file).unwrap();
    store
        .update(
            "a",
            Update {
                name: Some("b"),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap();
    assert_eq!(text(&store), file.replace("\"a\"", "\"b\""));
    store
        .update(
            "b",
            Update {
                read_only: Some(true),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap();
    assert!(text(&store).contains("read_only = true # not yet\n"));
}

#[test]
fn a_connection_names_only_an_environment_in_the_file() {
    let (store, _) = store("unknown-environment");
    let unknown = EnvironmentId::new();
    let error = store
        .add(
            "a",
            &pg(),
            AddOptions {
                environment: Some(unknown),
                ..AddOptions::default()
            },
            None,
            Prompt::Never,
        )
        .unwrap_err();
    assert!(matches!(error, StoreError::EnvironmentNotFound(id) if id == unknown));
    assert!(!store.path().exists(), "nothing was written");

    add(&store, "a", AddOptions::default());
    let before = text(&store);
    let error = store
        .update(
            "a",
            Update {
                environment: Some(Some(unknown)),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap_err();
    assert!(matches!(error, StoreError::EnvironmentNotFound(_)));
    assert_eq!(text(&store), before);
    assert_eq!(
        error.to_string(),
        format!("no environment with id {unknown}")
    );
}

#[test]
fn environments_are_checked_before_they_are_written() {
    let (store, _) = store("checks");
    let before = || store.environments().unwrap();
    let start = before();
    let with = |change: &dyn Fn(&mut Environment)| {
        let mut environment = uat();
        change(&mut environment);
        environment
    };
    let refused = [
        (
            with(&|e| e.name = "production".into()),
            "an environment named `production` already exists",
        ),
        (
            with(&|e| e.name = String::new()),
            "the environment name must not be empty",
        ),
        (
            with(&|e| e.name = " UAT".into()),
            "the environment name must not start or end with a space",
        ),
        (
            with(&|e| e.name = "x".repeat(65)),
            "the environment name must be at most 64 characters long",
        ),
        (
            with(&|e| e.label = String::new()),
            "the environment label must not be empty",
        ),
        (
            with(&|e| e.label = "123456789".into()),
            "the environment label must be at most 8 characters long",
        ),
        (
            with(&|e| e.safety.idle_close = Some(Duration::from_millis(1500))),
            "an environment timeout must be a whole number of seconds, at least one",
        ),
        (
            with(&|e| e.safety.idle_rollback = Some(Duration::ZERO)),
            "an environment timeout must be a whole number of seconds, at least one",
        ),
        (
            with(&|e| e.id = production().id),
            &format!("an environment with id {PRODUCTION} already exists"),
        ),
    ];
    for (environment, message) in &refused {
        let error = store.add_environment(environment).unwrap_err();
        assert_eq!(&error.to_string(), message);
    }
    assert_eq!(before(), start, "nothing was added");
    assert!(!store.path().exists(), "nothing was written");

    let uat = uat();
    store.add_environment(&uat).unwrap();
    let renamed = Environment {
        name: "staging".to_owned(),
        ..uat.clone()
    };
    assert!(matches!(
        store.update_environment(&renamed),
        Err(StoreError::EnvironmentNameTaken(_))
    ));
    let recased = Environment {
        name: "uat".to_owned(),
        ..uat.clone()
    };
    store.update_environment(&recased).unwrap();
    assert!(matches!(
        store.update_environment(&Environment {
            id: EnvironmentId::new(),
            ..uat.clone()
        }),
        Err(StoreError::EnvironmentNotFound(_))
    ));
    assert!(matches!(
        store.update_environment(&Environment {
            label: "too long!".to_owned(),
            ..recased.clone()
        }),
        Err(StoreError::InvalidLabel(_))
    ));
    assert_eq!(
        names(&store.environments().unwrap()),
        ["Production", "Staging", "Development", "uat"]
    );
}

#[test]
fn editing_an_environment_changes_it_in_place() {
    let (store, _) = store("edit");
    let file = "version = 1\n\n[[environments]] # ours\nid = \"a2f09666-fc99-4ef0-8265-2fec12bfb32c\"\nname = \"Production\" # do not rename\nlabel = \"Prod\"\ncolor = \"red\"\nconfirm = true\nread_only = true\nmanual_commit = true\nidle_close = \"02m\" # typed by hand\nidle_rollback = \"300s\"\nowner = \"ops\"\n";
    fs::write(store.path(), file).unwrap();
    let mut changed = store.environments().unwrap()[0].clone();
    assert_eq!(changed.safety.idle_rollback, minutes(5));
    changed.color = EnvironmentColor::Orange;
    store.update_environment(&changed).unwrap();
    assert_eq!(
        text(&store),
        file.replace("color = \"red\"", "color = \"orange\"")
    );
    assert_eq!(store.environments().unwrap(), [changed.clone()]);

    changed.safety.idle_close = None;
    changed.safety.idle_rollback = minutes(60);
    changed.safety.manual_commit = false;
    store.update_environment(&changed).unwrap();
    let written = text(&store);
    assert!(written.contains("manual_commit = false\nidle_close = \"never\" # typed by hand\nidle_rollback = \"1h\"\nowner = \"ops\"\n"), "{written}");
    assert!(written.contains("name = \"Production\" # do not rename\n"));
}

#[test]
fn the_file_format_of_environments_is_checked() {
    let (store, _) = store("format");
    for (file, message) in [
        (
            "version = 1\nenvironments = \"all\"\n",
            "must be written as [[environments]] tables",
        ),
        (
            "version = 1\n[environments]\nname = \"x\"\n",
            "must be written as [[environments]] tables",
        ),
        (
            "version = 1\nenvironments = [{ name = \"x\" }]\n",
            "must be written as [[environments]] tables",
        ),
    ] {
        fs::write(store.path(), file).unwrap();
        let error = store.list().unwrap_err().to_string();
        assert!(error.contains(message), "{file}: {error}");
        assert!(error.contains(":2:"), "{file}: {error}");
    }
}

#[test]
fn writers_at_once_lose_nothing() {
    let (store, _) = store("threads");
    let store = Arc::new(store);
    let environments = {
        let store = Arc::clone(&store);
        thread::spawn(move || {
            for i in 0..20 {
                let environment = Environment {
                    name: format!("e{i}"),
                    ..uat()
                };
                store.add_environment(&environment).unwrap();
            }
        })
    };
    let connections = {
        let store = Arc::clone(&store);
        thread::spawn(move || {
            for i in 0..20 {
                add(
                    &store,
                    &format!("c{i}"),
                    AddOptions {
                        environment: Some(production().id),
                        ..AddOptions::default()
                    },
                );
            }
        })
    };
    environments.join().unwrap();
    connections.join().unwrap();
    let listing = store.list().unwrap();
    assert_eq!(listing.environments.len(), 23);
    assert_eq!(listing.connections.len(), 20);
    assert_eq!(text(&store).matches("[[environments]]").count(), 23);
}

const M4_FILE: &str = r#"version = 1

[[environments]]
id = "9d1c5f0a-3b7e-4a42-8c61-2e5f4b7a1d90"
name = "Production"
label = "Prod"
color = "red"
confirm = true
read_only = true
manual_commit = true
idle_close = "2m"
idle_rollback = "5m"

[[connections]]
id = "0b6f3c1e-5d0e-4b8f-9a51-2f1f7d0c9e42"
name = "orders-prod"
kind = "postgres"
host = "db.example"
environment = "9d1c5f0a-3b7e-4a42-8c61-2e5f4b7a1d90"
read_only = true

[[connections]]
id = "5a0f7b0e-2c1d-4f6a-8e3b-9d4c1a2b3c4d"
name = "scratch"
kind = "postgres"
"#;

/// Adding, editing and removing connections keeps every environment key. A version that knows
/// nothing of environments can so share the file with this one.
#[test]
fn changing_connections_keeps_the_environment_keys() {
    let (store, _) = store("keep");
    fs::write(store.path(), M4_FILE).unwrap();
    add(&store, "local", AddOptions::default());
    let moved = config("postgres://qd@db2.example/orders");
    store
        .update(
            "orders-prod",
            Update {
                name: Some("orders"),
                config: Some(&moved),
                ..Update::default()
            },
            Prompt::Never,
        )
        .unwrap();
    store.remove("scratch", Prompt::Never).unwrap();
    let text = text(&store);
    let environments = M4_FILE.split("[[connections]]").next().unwrap().trim_end();
    assert!(text.starts_with(environments), "{text}");
    assert!(
        text.contains("environment = \"9d1c5f0a-3b7e-4a42-8c61-2e5f4b7a1d90\"\nread_only = true\n"),
        "{text}"
    );
    assert!(store.find("orders").unwrap().read_only);
}
