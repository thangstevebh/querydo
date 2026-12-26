//! Reads the source of the layers above the databases. They never compare which database it is:
//! what one can do is in [`Capabilities`](qd_core::Capabilities), how it words a statement in
//! `qd-sql`, what its errors mean in its driver. A fifth database then changes those, and no line
//! here.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use qd_core::Database;

struct Layer {
    dir: &'static str,
    /// Lines that may name a database.
    allowed: &'static [Allowed],
}

struct Allowed {
    file: &'static str,
    /// A part of the line.
    line: &'static str,
    why: &'static str,
}

const LAYERS: [Layer; 4] = [
    Layer {
        dir: "crates/qd-engine/src",
        allowed: &[],
    },
    Layer {
        dir: "crates/qd-mcp/src",
        allowed: &[],
    },
    Layer {
        dir: "apps/cli/src",
        allowed: &[],
    },
    Layer {
        dir: "apps/desktop/src",
        allowed: &[Allowed {
            file: "highlight.rs",
            line: "pub const NO_CONNECTION: DbKind = ",
            why: "an editor without a connection still colors its SQL, as one database writes it",
        }],
    },
];

/// What the desktop says. A text takes a product's name from `DbKind::products`.
const TEXTS: &str = "apps/desktop/locales/en.yml";
/// The keys of the texts that may name one, and why.
const TEXTS_ALLOWED: [(&str, &str); 1] = [(
    "list_unsupported",
    "it names a release, and qd-sql finds the problem on that database only",
)];

const ENGINE: &str = "crates/qd-engine/src";
const LANGUAGE: &str = "language.rs";

/// What `qd-sql` reads of a query's text.
const READERS: [&str; 14] = [
    "changes_schema",
    "changes_session_view",
    "classify",
    "contains_password",
    "leading_words",
    "only_plain_reads",
    "repeated_batch",
    "select_shape",
    "split",
    "statement_at",
    "statement_body",
    "statement_count",
    "statement_name",
    "tokenize",
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every `.rs` file under `dir`, by its path from there.
fn sources(dir: &str) -> Vec<(String, String)> {
    fn walk(at: &Path, from: &Path, out: &mut Vec<(String, String)>) {
        for entry in fs::read_dir(at).unwrap_or_else(|error| panic!("{}: {error}", at.display())) {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, from, out);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                let name = path.strip_prefix(from).unwrap().to_str().unwrap();
                out.push((name.to_owned(), fs::read_to_string(&path).unwrap()));
            }
        }
    }
    let dir = root().join(dir);
    let mut out = Vec::new();
    walk(&dir, &dir, &mut out);
    out.sort();
    assert!(!out.is_empty(), "no source in {}", dir.display());
    out
}

/// The lines of code with their numbers from 1: no comment lines, no `#[cfg(test)]` module.
fn code(source: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut lines = source.lines().enumerate().peekable();
    while let Some((at, line)) = lines.next() {
        let tests = line == "#[cfg(test)]"
            && lines
                .peek()
                .is_some_and(|(_, next)| next.starts_with("mod ") && next.ends_with('{'));
        if tests {
            lines.by_ref().find(|(_, line)| *line == "}");
        } else if !line.trim_start().starts_with("//") {
            out.push((at + 1, line));
        }
    }
    out
}

fn products() -> Vec<&'static str> {
    Database::ALL
        .iter()
        .flat_map(|database| database.products())
        .copied()
        .collect()
}

/// What names one database: a product, or the names of a type brought in without it.
fn database_names() -> Vec<String> {
    let mut names: Vec<String> = ["Database", "DbKind", "Dialect"]
        .iter()
        .flat_map(|of| ["::{", "::*", " as "].map(|after| format!("{of}{after}")))
        .collect();
    names.extend(products().iter().map(|product| format!("{product:?}")));
    names
}

/// `::Sqlite` of any type: `DbKind`, `Dialect`, or one a shell made for itself. Not
/// `::SqliteDriver`.
fn names_a_variant(line: &str, variants: &[String]) -> bool {
    line.split("::").skip(1).any(|after| {
        let end = after.find(|c: char| !c.is_alphanumeric() && c != '_');
        let name = &after[..end.unwrap_or(after.len())];
        variants.iter().any(|variant| variant == name)
    })
}

fn naming_a_database(source: &str) -> Vec<(usize, &str)> {
    let names = database_names();
    let mut variants: Vec<String> = Database::ALL
        .iter()
        .map(|database| match database.sql() {
            Some(kind) => format!("{kind:?}"),
            None => format!("{database:?}"),
        })
        .collect();
    variants.push("MariaDb".to_owned());
    code(source)
        .into_iter()
        .filter(|(_, line)| {
            names.iter().any(|name| line.contains(name.as_str()))
                || names_a_variant(line, &variants)
        })
        .collect()
}

/// The [`READERS`] a file takes from `qd-sql`, by path or by `use`.
fn readers_taken(source: &str) -> BTreeSet<&'static str> {
    let text: String = code(source)
        .iter()
        .flat_map(|(_, line)| [*line, "\n"])
        .collect();
    let mut taken = BTreeSet::new();
    for after in text.split("qd_sql::").skip(1) {
        let names = match after.strip_prefix('{') {
            Some(list) => list.split('}').next().unwrap_or(""),
            None => after
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .next()
                .unwrap_or(""),
        };
        for name in names.split(|c: char| !c.is_alphanumeric() && c != '_') {
            taken.extend(READERS.iter().find(|reader| **reader == name));
        }
    }
    taken
}

#[test]
fn no_layer_above_compares_which_database_it_is() {
    let mut found = Vec::new();
    for layer in &LAYERS {
        let mut used = vec![false; layer.allowed.len()];
        for (file, source) in sources(layer.dir) {
            for (number, line) in naming_a_database(&source) {
                let allowed = layer
                    .allowed
                    .iter()
                    .position(|allowed| allowed.file == file && line.contains(allowed.line));
                match allowed {
                    Some(index) => used[index] = true,
                    None => found.push(format!("{}/{file}:{number}: {}", layer.dir, line.trim())),
                }
            }
        }
        for (allowed, _) in layer.allowed.iter().zip(used).filter(|(_, used)| !used) {
            found.push(format!(
                "{}/{}: nothing holds {:?} any more ({}); take it off the list",
                layer.dir, allowed.file, allowed.line, allowed.why
            ));
        }
    }
    assert!(
        found.is_empty(),
        "ask `Database::reach()`, `DbKind::capabilities()`, `qd-sql` or the driver instead, or put \
         the line on the list of `LAYERS` with its reason:\n{}",
        found.join("\n")
    );
}

#[test]
fn the_texts_of_the_desktop_name_no_database() {
    let texts = fs::read_to_string(root().join(TEXTS)).unwrap();
    let naming: Vec<&str> = texts
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter(|line| products().iter().any(|product| line.contains(product)))
        .collect();
    let key = |line: &&str| line.split(':').next().unwrap_or("").to_owned();
    let keys: Vec<String> = naming.iter().map(key).collect();
    assert_eq!(
        keys,
        TEXTS_ALLOWED.map(|(key, _)| key),
        "give the text a `%{{database}}` instead:\n{}",
        naming.join("\n")
    );
}

#[test]
fn the_engine_reads_a_query_only_through_its_language() {
    for (file, source) in sources(ENGINE) {
        let taken = readers_taken(&source);
        if file == LANGUAGE {
            assert!(!taken.is_empty(), "the test no longer sees {LANGUAGE}");
        } else {
            assert!(
                taken.is_empty(),
                "{ENGINE}/{file} takes {taken:?} from qd-sql; go through `language`"
            );
        }
    }
}

/// Only the desktop changes documents, after its review dialog.
const ONLY_READ_DOCUMENTS: [&str; 2] = ["apps/cli/src", "crates/qd-mcp/src"];
/// A save needs a plan, and only the first of these makes one. The others write without it.
const CHANGES_DOCUMENTS: [&str; 4] = [
    "prepare_save",
    "DocumentSavePlan",
    "DocumentEdits",
    "DocumentWriter",
];

fn changing_documents(source: &str) -> Vec<(usize, &str)> {
    code(source)
        .into_iter()
        .filter(|(_, line)| {
            line.split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|word| CHANGES_DOCUMENTS.contains(&word))
        })
        .collect()
}

#[test]
fn the_command_line_and_the_agents_change_no_document() {
    for dir in ONLY_READ_DOCUMENTS {
        let files = sources(dir);
        assert!(!files.is_empty(), "{dir} moved");
        for (file, source) in files {
            let found = changing_documents(&source);
            assert!(found.is_empty(), "{dir}/{file}: {found:?}");
        }
    }
    let engine = sources(ENGINE);
    for name in CHANGES_DOCUMENTS {
        let known = engine.iter().any(|(_, source)| source.contains(name));
        assert!(known, "the engine has no {name} any more");
    }
}

/// HTTP goes through the one crate that sends only reads (4th layer).
const HTTP_CRATES: [&str; 3] = ["hyper", "hyper-util", "http-body-util"];
const SPEAKS_HTTP: &str = "crates/qd-driver-qdrant";

fn members() -> Vec<String> {
    let mut members = Vec::new();
    for parent in ["crates", "apps"] {
        for entry in fs::read_dir(root().join(parent)).unwrap() {
            let path = entry.unwrap().path();
            if path.join("Cargo.toml").is_file() {
                members.push(format!(
                    "{parent}/{}",
                    path.file_name().unwrap().to_str().unwrap()
                ));
            }
        }
    }
    members.sort();
    members
}

fn http_dependencies(manifest: &str) -> Vec<&str> {
    manifest
        .lines()
        .filter_map(|line| {
            let key = line.split('=').next()?.trim();
            let key = key.strip_suffix(".workspace").unwrap_or(key);
            HTTP_CRATES.contains(&key).then_some(key)
        })
        .collect()
}

#[test]
fn only_the_qdrant_driver_speaks_http() {
    let members = members();
    assert!(members.contains(&SPEAKS_HTTP.to_owned()), "{members:?}");
    for member in members {
        let manifest = fs::read_to_string(root().join(&member).join("Cargo.toml")).unwrap();
        let found = http_dependencies(&manifest);
        if member == SPEAKS_HTTP {
            assert!(!found.is_empty(), "the test no longer sees {SPEAKS_HTTP}");
            continue;
        }
        assert!(found.is_empty(), "{member} depends on {found:?}");
        for (file, source) in sources(&format!("{member}/src")) {
            for (number, line) in code(&source) {
                assert!(
                    !line.contains("hyper::") && !line.contains("hyper_util"),
                    "{member}/src/{file}:{number} speaks HTTP; only {SPEAKS_HTTP} does"
                );
            }
        }
    }
    assert_eq!(
        http_dependencies("hyper.workspace = true\nhyper-util = { workspace = true }\nhyperx = 1"),
        ["hyper", "hyper-util"]
    );
}

#[test]
fn the_test_sees_each_way_to_name_a_database() {
    let source = r#"
//! [`DbKind::MySql`] in a comment
use qd_core::DbKind;
use qd_core::DbKind::{MySql, Sqlite};
use qd_core::DbKind as K;
fn a(kind: DbKind) -> bool {
    // DbKind::Sqlite here
    if kind == DbKind::Postgres { return true }
    match dialect { Dialect::MariaDb => {} }
    let name = server.product == "MariaDB";
    let other = "SQL Server";
    let said = "MariaDB can't tell";
    DbKind::ALL.contains(&kind) && Dialect::of_server(kind, "x").kind() == kind
}

#[cfg(test)]
mod tests {
    fn b() { DbKind::SqlServer }
}

fn c() { DbKind::SqlServer }
fn d(kind: Kind) -> bool { kind != Kind::Sqlite && saved == MySqlProduct::MariaDb }
fn e() -> Driver { qd_driver_sqlite::SqliteDriver::new() }
fn f(config: &Config) -> bool { config.kind == Database::Qdrant || config.kind.sql().is_some() }
fn g() -> &str { "Qdrant" }
fn h() -> Database { Database::from(DbKind::ALL[0]) }
"#;
    let lines: Vec<usize> = naming_a_database(source)
        .iter()
        .map(|(number, _)| *number)
        .collect();
    assert_eq!(lines, [4, 5, 8, 9, 10, 11, 21, 22, 24, 25]);
}

#[test]
fn the_test_sees_each_way_to_read_a_query() {
    let taken = |source| readers_taken(source).into_iter().collect::<Vec<_>>();
    assert_eq!(
        taken("use qd_sql::{\n    Class,\n    classify,\n    split,\n};\n"),
        ["classify", "split"]
    );
    assert_eq!(taken("use qd_sql::tokenize;\n"), ["tokenize"]);
    assert_eq!(taken("    qd_sql::split(a, b)\n"), ["split"]);
    assert_eq!(
        taken("/// [`qd_sql::split`]\nfn a() { b.split(',') }\n"),
        [""; 0]
    );
    assert_eq!(taken("use qd_sql::{Class, split_at};\n"), [""; 0]);
}
