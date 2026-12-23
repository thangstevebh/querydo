//! A copy of tables against the fake driver: what the check says, the order of the statements at
//! the target, and how a copy ends.

use std::sync::Arc;
use std::time::Duration;

use qd_core::{
    AutoKind, Column, ColumnInfo, ConnectionConfig, DbError, DbKind, Error, Namespace, Relation,
    RelationDetails, RelationKind, Row, Value,
};
use qd_driver::testing::{
    FakeAnswer, FakeCatalog, FakeDriver, FakeNamespace, FakeRelation, FakeServer,
};
use qd_driver::{
    AfterRows, AfterRowsKind, KeyScript, KeyTarget, Loses, SharedObject, TableFacts, TableScript,
};
use qd_engine::{
    CopyCheck, CopyEnd, CopyError, CopySide, CopyStage, CopyState, CopySummary, CopyWay, Engine,
    MissingKey, MissingPart, PartKind, Secrets, Settings, Side, TablesCopy, TargetState,
};

const FROM: &str = "src";
const TO: &str = "dst";

fn column(name: &str, type_name: &str) -> ColumnInfo {
    ColumnInfo {
        name: name.to_owned(),
        type_name: type_name.to_owned(),
        nullable: true,
        ..ColumnInfo::default()
    }
}

fn ids() -> Vec<ColumnInfo> {
    vec![column("id", "integer")]
}

fn table(name: &str, columns: Vec<ColumnInfo>) -> FakeRelation {
    FakeRelation::new(
        Relation {
            name: name.to_owned(),
            kind: RelationKind::Table,
            comment: None,
        },
        RelationDetails {
            columns,
            ..RelationDetails::default()
        },
    )
}

fn view(name: &str) -> FakeRelation {
    FakeRelation::new(
        Relation {
            name: name.to_owned(),
            kind: RelationKind::View,
            comment: None,
        },
        RelationDetails::default(),
    )
}

fn namespace(name: &str, relations: Vec<FakeRelation>) -> FakeNamespace {
    FakeNamespace {
        namespace: Namespace {
            name: name.to_owned(),
            is_default: name == FROM,
        },
        relations,
    }
}

fn database_error(code: &str, message: &str) -> DbError {
    DbError {
        code: Some(code.to_owned()),
        message: message.to_owned(),
        detail: None,
        hint: None,
        position: None,
    }
}

fn sendable<F: Future + Send>(future: F) -> F {
    future
}

struct Fixture {
    engine: Engine,
    server: Arc<FakeServer>,
    kind: DbKind,
    config: ConnectionConfig,
    secrets: Secrets,
    source: Vec<FakeRelation>,
}

impl Fixture {
    fn new(kind: DbKind, source: Vec<FakeRelation>, target: Vec<FakeRelation>) -> Self {
        let driver = FakeDriver::new(kind);
        let server = driver.server();
        let engine = Engine::new(vec![Box::new(driver)], Settings::default());
        server.set_catalog(FakeCatalog {
            namespaces: vec![namespace(FROM, source.clone()), namespace(TO, target)],
        });
        for setting in ["set ", "pragma "] {
            server.answer(setting, FakeAnswer::Affected(0));
        }
        let fixture = Self {
            engine,
            server,
            kind,
            config: ConnectionConfig::new(kind),
            secrets: Secrets::default(),
            source,
        };
        for relation in &fixture.source {
            fixture.rows(
                &relation.relation.name,
                (1..=3).map(|n| vec![Value::Int(n)]).collect(),
            );
        }
        fixture
    }

    fn way(&self) -> CopyWay<'_> {
        CopyWay {
            from: CopySide {
                config: &self.config,
                secrets: &self.secrets,
                namespace: FROM,
            },
            to: CopySide {
                config: &self.config,
                secrets: &self.secrets,
                namespace: TO,
            },
            refused: None,
        }
    }

    async fn check(&self) -> Result<CopyCheck, CopyError> {
        sendable(self.engine.check_copy(self.way())).await
    }

    /// What the source table reads, through the columns it has.
    fn rows(&self, name: &str, rows: Vec<Row>) {
        let relation = self
            .source
            .iter()
            .find(|relation| relation.relation.name == name)
            .unwrap();
        self.answer_rows(&relation.details.columns, name, rows);
    }

    fn answer_rows(&self, columns: &[ColumnInfo], name: &str, rows: Vec<Row>) {
        let reads: Vec<(&str, &str)> = columns
            .iter()
            .map(|column| (column.name.as_str(), column.type_name.as_str()))
            .collect();
        self.server.answer(
            &qd_sql::copy_select(FROM, name, &reads, self.kind),
            FakeAnswer::Rows {
                columns: columns
                    .iter()
                    .map(|column| Column {
                        name: column.name.clone(),
                        type_name: column.type_name.clone(),
                        nullable: None,
                        origin: None,
                    })
                    .collect(),
                rows,
            },
        );
    }

    /// Whether each target table has rows, alone and in the one statement of the check.
    fn target_rows(&self, tables: &[(&str, bool)]) {
        let answer = |names: &[&str], flags: &[bool]| {
            let columns = ["i", "has"]
                .map(|name| Column {
                    name: name.to_owned(),
                    type_name: "int4".to_owned(),
                    nullable: None,
                    origin: None,
                })
                .to_vec();
            let rows = flags
                .iter()
                .enumerate()
                .map(|(index, has)| vec![Value::Int(index as i64), Value::Int(i64::from(*has))])
                .collect();
            self.server.answer(
                &qd_sql::rows_in(TO, names, self.kind),
                FakeAnswer::Rows { columns, rows },
            );
        };
        for (name, has) in tables {
            answer(&[name], &[*has]);
        }
        let names: Vec<&str> = tables.iter().map(|(name, _)| *name).collect();
        let flags: Vec<bool> = tables.iter().map(|(_, has)| *has).collect();
        answer(&names, &flags);
    }

    async fn copy(&self, check: &CopyCheck, names: &[&str]) -> (TablesCopy, CopySummary) {
        let copy = check.plan(names);
        let summary = sendable(self.engine.copy_tables(&copy)).await;
        assert_eq!(self.server.open_sessions(), 0);
        assert_eq!(self.server.open_results(), 0);
        (copy, summary)
    }

    /// Statements but the settings and the introspector's.
    fn sent(&self) -> Vec<String> {
        self.server
            .executed()
            .into_iter()
            .filter(|sql| {
                !sql.starts_with("meta ")
                    && !qd_sql::copy_settings(self.kind).contains(&sql.as_str())
            })
            .collect()
    }

    /// Of the first statement that starts with `sql`.
    fn position(&self, sql: &str) -> usize {
        let sent = self.sent();
        sent.iter()
            .position(|sent| sent.starts_with(sql))
            .unwrap_or_else(|| panic!("{sql:?} was not sent: {sent:#?}"))
    }

    fn exactly(&self, sql: &str) -> usize {
        let sent = self.sent();
        sent.iter()
            .position(|sent| sent == sql)
            .unwrap_or_else(|| panic!("{sql:?} was not sent: {sent:#?}"))
    }
}

/// `D` done, `F` failed, `S` stopped, one for each table.
fn states(copy: &TablesCopy) -> String {
    (0..copy.len())
        .map(|index| match copy.status(index).state {
            CopyState::Done => 'D',
            CopyState::Failed(_) => 'F',
            CopyState::Stopped => 'S',
            state => panic!("table {index} is {state:?}"),
        })
        .collect()
}

fn failure(copy: &TablesCopy, index: usize) -> String {
    match copy.status(index).state {
        CopyState::Failed(failure) => failure.to_string(),
        state => panic!("table {index} is {state:?}"),
    }
}

fn names(check: &CopyCheck) -> Vec<&str> {
    check
        .tables
        .iter()
        .map(|table| table.name.as_str())
        .collect()
}

#[tokio::test]
async fn a_new_table_is_made_and_filled_in_one_transaction() {
    let fixture = Fixture::new(DbKind::Postgres, vec![table("t0", ids())], vec![]);
    let check = fixture.check().await.unwrap();
    assert_eq!(names(&check), ["t0"]);
    assert_eq!(check.tables[0].state, TargetState::New);
    assert_eq!(check.servers_note(), None);
    assert_eq!(fixture.server.open_sessions(), 0);

    let (copy, summary) = fixture.copy(&check, &["t0"]).await;
    assert!(matches!(summary.end, CopyEnd::Finished));
    assert_eq!(summary.pairs, 1);
    assert_eq!(states(&copy), "D");
    let status = copy.status(0);
    assert_eq!(status.rows, 3);
    assert!(status.missing.is_empty());
    assert_eq!(
        fixture.sent(),
        [
            "BEGIN",
            "create table dst.t0",
            "select \"id\" from \"src\".\"t0\"",
            "insert into \"dst\".\"t0\" (\"id\")\nvalues (1),\n(2),\n(3)",
            "COMMIT",
        ]
    );
    // The source session read the script before the rows.
    let executed = fixture.server.executed();
    let script = executed
        .iter()
        .position(|sql| sql == "meta create_table src.t0 dst")
        .unwrap();
    let settings = executed
        .iter()
        .filter(|sql| *sql == "SET DateStyle TO ISO")
        .count();
    assert_eq!(settings, 2, "both connections");
    assert!(script < executed.iter().position(|sql| sql == "BEGIN").unwrap());
}

#[tokio::test]
async fn mysql_makes_the_table_first_and_drops_it_when_the_rows_fail() {
    let source = vec![table("t0", vec![column("note", "text")])];
    let fixture = Fixture::new(DbKind::MySql, source, vec![]);
    fixture.rows(
        "t0",
        vec![
            vec![Value::Text("fine".into())],
            vec![Value::Text("bad".into())],
        ],
    );
    fixture.server.refuse_text("bad");
    let check = fixture.check().await.unwrap();
    let (copy, summary) = fixture.copy(&check, &["t0"]).await;
    assert!(matches!(summary.end, CopyEnd::Finished));
    assert_eq!(states(&copy), "F");
    assert!(
        failure(&copy, 0).contains("\"bad\""),
        "{}",
        failure(&copy, 0)
    );
    let sent = fixture.sent();
    assert_eq!(sent[..2], ["create table dst.t0", "BEGIN"]);
    assert_eq!(sent[sent.len() - 2..], ["ROLLBACK", "DROP TABLE dst.t0"]);
}

#[tokio::test]
async fn postgres_leaves_nothing_of_a_new_table_that_fails() {
    let source = vec![table("t0", vec![column("note", "text")])];
    let fixture = Fixture::new(DbKind::Postgres, source, vec![]);
    fixture.rows("t0", vec![vec![Value::Text("bad".into())]]);
    fixture.server.refuse_text("bad");
    let check = fixture.check().await.unwrap();
    let (copy, _) = fixture.copy(&check, &["t0"]).await;
    assert_eq!(states(&copy), "F");
    let sent = fixture.sent();
    assert_eq!(sent.last().unwrap(), "ROLLBACK");
    assert!(!sent.iter().any(|sql| sql.starts_with("DROP")), "{sent:#?}");
}

#[tokio::test]
async fn the_check_says_what_each_table_becomes() {
    let with_facts = |name: &str, facts: TableFacts| FakeRelation {
        facts,
        ..table(name, ids())
    };
    let source = vec![
        table(
            "empty",
            vec![column("id", "integer"), column("note", "text")],
        ),
        table("full", ids()),
        table("named", ids()),
        with_facts(
            "new",
            TableFacts {
                loses: Some(Loses::Partitions),
                ..TableFacts::default()
            },
        ),
        table("other", ids()),
        with_facts(
            "unmade",
            TableFacts {
                refused: Some("it belongs to a virtual table".to_owned()),
                ..TableFacts::default()
            },
        ),
    ];
    let target = vec![
        table(
            "empty",
            vec![column("ID", "integer"), column("currency", "text")],
        ),
        table("full", ids()),
        view("named"),
        table("other", vec![column("x", "integer")]),
    ];
    let fixture = Fixture::new(DbKind::Postgres, source, target);
    fixture.target_rows(&[("empty", false), ("full", true), ("other", false)]);
    let check = fixture.check().await.unwrap();
    let found: Vec<(&str, &TargetState)> = check
        .tables
        .iter()
        .map(|t| (t.name.as_str(), &t.state))
        .collect();
    assert_eq!(
        found,
        [
            (
                "empty",
                &TargetState::Empty {
                    left_behind: vec!["note".to_owned()],
                    defaulted: vec!["currency".to_owned()],
                }
            ),
            ("full", &TargetState::HasRows),
            ("named", &TargetState::Taken(RelationKind::View)),
            ("new", &TargetState::New),
            ("other", &TargetState::NoColumnInCommon),
            (
                "unmade",
                &TargetState::CannotCreate("it belongs to a virtual table".to_owned())
            ),
        ]
    );
    assert_eq!(check.table("new").unwrap().loses, Some(Loses::Partitions));
    // The rows of the target are asked about in one statement.
    let asked = fixture
        .server
        .executed()
        .into_iter()
        .filter(|sql| sql.starts_with("select 0, case"))
        .count();
    assert_eq!(asked, 1);

    // Only those that copy are planned, in the order of the check.
    let copy = check.plan(&["unmade", "new", "full", "empty", "named", "other"]);
    let planned: Vec<&str> = (0..copy.len()).map(|index| copy.name(index)).collect();
    assert_eq!(planned, ["empty", "new"]);
    assert!(!copy.is_new(0) && copy.is_new(1));

    fixture.answer_rows(
        &[column("id", "integer")],
        "empty",
        vec![vec![Value::Int(7)]],
    );
    let summary = sendable(fixture.engine.copy_tables(&copy)).await;
    assert!(matches!(summary.end, CopyEnd::Finished));
    assert_eq!(states(&copy), "DD");
    // Through the columns both have, by the target's name for it.
    assert!(
        fixture
            .sent()
            .contains(&"insert into \"dst\".\"empty\" (\"ID\")\nvalues (7)".to_owned()),
        "{:#?}",
        fixture.sent()
    );
}

#[tokio::test]
async fn an_empty_table_that_got_rows_since_the_check_is_left_alone() {
    let fixture = Fixture::new(
        DbKind::Postgres,
        vec![table("t0", ids())],
        vec![table("t0", ids())],
    );
    fixture.target_rows(&[("t0", false)]);
    let check = fixture.check().await.unwrap();
    assert!(matches!(check.tables[0].state, TargetState::Empty { .. }));
    fixture.target_rows(&[("t0", true)]);
    let (copy, summary) = fixture.copy(&check, &["t0"]).await;
    assert!(matches!(summary.end, CopyEnd::Finished));
    assert_eq!(states(&copy), "F");
    assert_eq!(
        failure(&copy, 0),
        "it has rows now, so nothing was copied into it"
    );
    let sent = fixture.sent();
    assert!(
        !sent.iter().any(|sql| sql.starts_with("insert")),
        "{sent:#?}"
    );
    assert_eq!(sent.last().unwrap(), "ROLLBACK");
    assert_eq!(copy.status(0).rows, 0);
}

#[tokio::test]
async fn refused_targets_are_refused_before_connecting() {
    let fixture = Fixture::new(DbKind::Postgres, vec![table("t0", ids())], vec![]);
    let refused = CopyWay {
        refused: Some("tables are never copied into Production"),
        ..fixture.way()
    };
    let error = fixture.engine.check_copy(refused).await.unwrap_err();
    assert_eq!(error.to_string(), "tables are never copied into Production");
    assert_eq!(error.side(), Some(Side::To));

    let mut read_only = fixture.config.clone();
    read_only.read_only = true;
    let way = CopyWay {
        to: CopySide {
            config: &read_only,
            ..fixture.way().to
        },
        ..fixture.way()
    };
    assert_eq!(
        fixture.engine.check_copy(way).await.unwrap_err(),
        CopyError::ReadOnly
    );

    let way = CopyWay {
        to: CopySide {
            namespace: FROM,
            ..fixture.way().to
        },
        ..fixture.way()
    };
    assert_eq!(
        fixture.engine.check_copy(way).await.unwrap_err(),
        CopyError::SameSchema
    );

    let mysql = ConnectionConfig::new(DbKind::MySql);
    let way = CopyWay {
        to: CopySide {
            config: &mysql,
            ..fixture.way().to
        },
        ..fixture.way()
    };
    assert_eq!(
        fixture.engine.check_copy(way).await.unwrap_err(),
        CopyError::OtherKind
    );
    assert!(fixture.server.executed().is_empty());
}

#[tokio::test]
async fn a_schema_that_is_not_there_is_named() {
    let fixture = Fixture::new(DbKind::Postgres, vec![table("t0", ids())], vec![]);
    let way = CopyWay {
        to: CopySide {
            namespace: "app",
            ..fixture.way().to
        },
        ..fixture.way()
    };
    let error = fixture.engine.check_copy(way).await.unwrap_err();
    assert_eq!(
        error,
        CopyError::NoNamespace {
            side: Side::To,
            name: "app".to_owned()
        }
    );
    assert_eq!(fixture.server.open_sessions(), 0);
}

#[tokio::test]
async fn a_target_that_cannot_be_reached_says_which() {
    let fixture = Fixture::new(DbKind::Postgres, vec![table("t0", ids())], vec![]);
    let mut down = fixture.config.clone();
    down.options.insert("fake.connect".into(), "auth".into());
    let way = CopyWay {
        to: CopySide {
            config: &down,
            ..fixture.way().to
        },
        ..fixture.way()
    };
    let error = fixture.engine.check_copy(way).await.unwrap_err();
    assert!(
        matches!(error, CopyError::Connect { side: Side::To, .. }),
        "{error:?}"
    );
    assert_eq!(fixture.server.open_sessions(), 0);
}

#[tokio::test]
async fn a_failed_table_lets_the_others_go_on() {
    let source = vec![
        table("t0", vec![column("note", "text")]),
        table("t1", vec![column("note", "text")]),
        table("t2", vec![column("note", "text")]),
    ];
    let fixture = Fixture::new(DbKind::Postgres, source, vec![]);
    for name in ["t0", "t2"] {
        fixture.rows(name, vec![vec![Value::Text("fine".into())]]);
    }
    fixture.rows("t1", vec![vec![Value::Text("bad".into())]]);
    fixture.server.refuse_text("bad");
    let check = fixture.check().await.unwrap();
    let (copy, summary) = fixture.copy(&check, &["t0", "t1", "t2"]).await;
    assert!(matches!(summary.end, CopyEnd::Finished));
    assert_eq!(states(&copy), "DFD");
    assert_eq!(summary.pairs, 3);
    let ended = copy.ended().borrow().clone();
    assert_eq!(ended.len(), 3);
}

#[tokio::test]
async fn four_pairs_at_most_and_one_into_sqlite() {
    let source: Vec<FakeRelation> = (0..6).map(|n| table(&format!("t{n}"), ids())).collect();
    let all: Vec<String> = (0..6).map(|n| format!("t{n}")).collect();
    let all: Vec<&str> = all.iter().map(String::as_str).collect();

    let fixture = Fixture::new(DbKind::Postgres, source.clone(), vec![]);
    let check = fixture.check().await.unwrap();
    let (copy, summary) = fixture.copy(&check, &all).await;
    assert_eq!(states(&copy), "DDDDDD");
    assert_eq!(summary.pairs, 4);

    let fixture = Fixture::new(DbKind::Sqlite, source, vec![]);
    let check = fixture.check().await.unwrap();
    let (copy, summary) = fixture.copy(&check, &all).await;
    assert_eq!(states(&copy), "DDDDDD");
    assert_eq!(summary.pairs, 1);
    assert!(fixture.sent().contains(&"BEGIN IMMEDIATE".to_owned()));
    let pragmas = fixture
        .server
        .executed()
        .into_iter()
        .filter(|sql| sql == "PRAGMA foreign_keys = OFF")
        .count();
    assert_eq!(pragmas, 2);
}

#[tokio::test]
async fn fewer_pairs_when_the_server_takes_no_more_sessions() {
    let source: Vec<FakeRelation> = (0..4).map(|n| table(&format!("t{n}"), ids())).collect();
    let fixture = Fixture::new(DbKind::Postgres, source, vec![]);
    let check = fixture.check().await.unwrap();
    fixture.server.set_most_sessions(3);
    let (copy, summary) = fixture.copy(&check, &["t0", "t1", "t2", "t3"]).await;
    assert_eq!(states(&copy), "DDDD");
    assert_eq!(summary.pairs, 1);
    assert!(
        summary
            .refused
            .unwrap()
            .to_string()
            .contains("too many clients")
    );
}

#[tokio::test]
async fn cancel_stops_the_tables_being_copied_and_keeps_those_done() {
    let source = vec![table("t0", ids()), table("t1", ids())];
    let fixture = Fixture::new(DbKind::Postgres, source, vec![]);
    let check = fixture.check().await.unwrap();
    fixture.server.answer(
        &qd_sql::copy_select(FROM, "t1", &[("id", "integer")], DbKind::Postgres),
        FakeAnswer::Slow(Duration::from_secs(30)),
    );
    let copy = check.plan(&["t0", "t1"]);
    let running = fixture.engine.copy_tables(&copy);
    tokio::pin!(running);
    let summary = tokio::select! {
        summary = &mut running => panic!("ended first: {summary:?}"),
        () = async {
            while fixture.server.running() == 0 || !matches!(copy.status(0).state, CopyState::Done) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        } => {
            copy.cancel();
            tokio::time::timeout(Duration::from_secs(5), running).await.unwrap()
        }
    };
    assert!(matches!(summary.end, CopyEnd::Cancelled));
    assert_eq!(states(&copy), "DS");
    assert_eq!(fixture.server.open_sessions(), 0);
    let sent = fixture.sent();
    assert_eq!(sent.last().unwrap(), "ROLLBACK", "{sent:#?}");
}

/// A cancel can reach a statement that started after it was sent, which then fails with a plain
/// database error, as on PostgreSQL: the table stopped all the same.
#[tokio::test]
async fn a_cancel_that_ends_in_a_database_error_still_stops_the_table() {
    let source = vec![table("t0", ids()), table("t1", ids())];
    let fixture = Fixture::new(DbKind::Postgres, source, vec![]);
    let check = fixture.check().await.unwrap();
    fixture.server.answer(
        &qd_sql::copy_select(FROM, "t1", &[("id", "integer")], DbKind::Postgres),
        FakeAnswer::Slow(Duration::from_secs(30)),
    );
    fixture.server.set_cancel_error(database_error(
        "57014",
        "canceling statement due to user request",
    ));
    let copy = check.plan(&["t0", "t1"]);
    let running = fixture.engine.copy_tables(&copy);
    tokio::pin!(running);
    let summary = tokio::select! {
        summary = &mut running => panic!("ended first: {summary:?}"),
        () = async {
            while fixture.server.running() == 0 || !matches!(copy.status(0).state, CopyState::Done) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        } => {
            copy.cancel();
            tokio::time::timeout(Duration::from_secs(5), running).await.unwrap()
        }
    };
    assert!(matches!(summary.end, CopyEnd::Cancelled));
    assert_eq!(states(&copy), "DS", "{}", failure(&copy, 1));
    assert_eq!(fixture.server.open_sessions(), 0);
}

#[tokio::test]
async fn a_lost_connection_stops_the_copy() {
    let source = vec![table("t0", ids()), table("t1", ids()), table("t2", ids())];
    let fixture = Fixture::new(DbKind::Postgres, source, vec![]);
    let check = fixture.check().await.unwrap();
    fixture.server.answer(
        &qd_sql::copy_select(FROM, "t0", &[("id", "integer")], DbKind::Postgres),
        FakeAnswer::Lost,
    );
    fixture.server.set_most_sessions(2);
    let (copy, summary) = fixture.copy(&check, &["t0", "t1", "t2"]).await;
    match summary.end {
        CopyEnd::Failed { side, error } => {
            assert_eq!(side, Side::From);
            assert!(matches!(error, Error::ConnectionLost { .. }));
        }
        end => panic!("{end:?}"),
    }
    assert_eq!(states(&copy), "FSS");
}

#[tokio::test]
async fn foreign_keys_come_last_and_those_not_added_are_named() {
    let key = |name: &str, relation: &str, sql: &str| KeyScript {
        name: name.to_owned(),
        namespace: TO.to_owned(),
        relation: relation.to_owned(),
        sql: vec![sql.to_owned()],
    };
    let target = |name: &str, relation: &str| KeyTarget {
        name: name.to_owned(),
        namespace: FROM.to_owned(),
        relation: relation.to_owned(),
    };
    let mut orders = table("orders", ids());
    orders.script = Some(TableScript {
        columns: ids(),
        table: vec!["create table dst.orders".to_owned()],
        foreign_keys: vec![
            key("to_customers", "customers", "alter table add to_customers"),
            key("to_gone", "gone", "alter table add to_gone"),
            key("to_kept", "kept", "alter table add to_kept"),
            key("to_failed", "failed", "alter table add to_failed"),
        ],
        ..TableScript::default()
    });
    orders.facts = TableFacts {
        foreign_keys: vec![
            target("to_customers", "customers"),
            target("to_gone", "gone"),
            target("to_kept", "kept"),
            target("to_failed", "failed"),
        ],
        ..TableFacts::default()
    };
    let source = vec![
        table("customers", ids()),
        table("failed", vec![column("note", "text")]),
        orders,
    ];
    let fixture = Fixture::new(DbKind::Postgres, source, vec![table("kept", ids())]);
    fixture.rows("failed", vec![vec![Value::Text("bad".into())]]);
    fixture.server.refuse_text("bad");
    fixture.server.answer(
        "alter table add to_kept",
        FakeAnswer::Error(database_error(
            "23503",
            "insert or update violates foreign key",
        )),
    );
    let check = fixture.check().await.unwrap();
    assert_eq!(
        check.missing_keys(&["orders", "customers"]),
        [
            MissingKey {
                table: "orders".to_owned(),
                key: "to_gone".to_owned(),
                namespace: TO.to_owned(),
                relation: "gone".to_owned(),
            },
            MissingKey {
                table: "orders".to_owned(),
                key: "to_failed".to_owned(),
                namespace: TO.to_owned(),
                relation: "failed".to_owned(),
            },
        ]
    );
    assert_eq!(
        check.missing_keys(&["orders", "customers", "failed"]).len(),
        1
    );

    let copy = check.plan(&["customers", "failed", "orders"]);
    let mut stage = copy.stage();
    let summary = sendable(fixture.engine.copy_tables(&copy)).await;
    assert!(matches!(summary.end, CopyEnd::Finished));
    assert!(stage.has_changed().unwrap());
    assert_eq!(*stage.borrow_and_update(), CopyStage::ForeignKeys);
    assert_eq!(states(&copy), "DFD");
    let missing = copy.status(2).missing;
    let part = |name: &str, reason: &str| MissingPart {
        kind: PartKind::ForeignKey,
        name: name.to_owned(),
        reason: reason.to_owned(),
    };
    assert_eq!(
        missing,
        [
            part("to_gone", "gone is not there"),
            part("to_kept", "insert or update violates foreign key (23503)"),
            part("to_failed", "failed was not copied"),
        ]
    );
    // After every table's rows.
    let sent = fixture.sent();
    let added = fixture.position("alter table add to_customers");
    let last_commit = sent.iter().rposition(|sql| sql == "COMMIT").unwrap();
    assert!(added > last_commit, "{sent:#?}");
    assert!(
        !sent
            .iter()
            .any(|sql| sql.contains("to_gone") || sql.contains("to_failed"))
    );
}

#[tokio::test]
async fn an_existing_table_waits_for_the_tables_its_keys_point_at() {
    let source = vec![table("child", ids()), table("parent", ids())];
    let mut child = table("child", ids());
    child.facts = TableFacts {
        foreign_keys: vec![KeyTarget {
            name: "child_parent".to_owned(),
            namespace: TO.to_owned(),
            relation: "parent".to_owned(),
        }],
        ..TableFacts::default()
    };
    let fixture = Fixture::new(
        DbKind::Postgres,
        source,
        vec![child, table("parent", ids())],
    );
    fixture.target_rows(&[("child", false), ("parent", false)]);
    fixture.server.answer(
        &qd_sql::copy_select(FROM, "parent", &[("id", "integer")], DbKind::Postgres),
        FakeAnswer::Slow(Duration::from_millis(100)),
    );
    let check = fixture.check().await.unwrap();
    let (copy, _) = fixture.copy(&check, &["child", "parent"]).await;
    assert_eq!(states(&copy), "DD");
    let parent_rows = fixture.position("insert into \"dst\".\"parent\"");
    let child_check = fixture.exactly(&qd_sql::rows_in(TO, &["child"], DbKind::Postgres));
    assert!(parent_rows < child_check, "{:#?}", fixture.sent());
}

#[tokio::test]
async fn keys_in_a_circle_still_copy() {
    let source = vec![table("a", ids()), table("b", ids())];
    let pointing = |name: &str, at: &str| {
        let mut relation = table(name, ids());
        relation.facts = TableFacts {
            foreign_keys: vec![KeyTarget {
                name: format!("{name}_{at}"),
                namespace: TO.to_owned(),
                relation: at.to_owned(),
            }],
            ..TableFacts::default()
        };
        relation
    };
    let fixture = Fixture::new(
        DbKind::Postgres,
        source,
        vec![pointing("a", "b"), pointing("b", "a")],
    );
    fixture.target_rows(&[("a", false), ("b", false)]);
    let check = fixture.check().await.unwrap();
    let (copy, summary) = fixture.copy(&check, &["a", "b"]).await;
    assert!(matches!(summary.end, CopyEnd::Finished));
    assert_eq!(states(&copy), "DD");
}

#[tokio::test]
async fn an_index_that_fails_leaves_the_table_without_it() {
    let mut t0 = table("t0", ids());
    t0.script = Some(TableScript {
        columns: ids(),
        table: vec!["create table dst.t0".to_owned()],
        after_rows: vec![
            AfterRows {
                kind: AfterRowsKind::Index,
                name: "t0_bad".to_owned(),
                sql: "create index t0_bad".to_owned(),
            },
            AfterRows {
                kind: AfterRowsKind::Check,
                name: "t0_good".to_owned(),
                sql: "alter table add t0_good".to_owned(),
            },
        ],
        missing: vec![("t0_xml".to_owned(), "XML indexes are not copied".to_owned())],
        ..TableScript::default()
    });
    let fixture = Fixture::new(DbKind::Postgres, vec![t0], vec![]);
    fixture.server.answer(
        "create index t0_bad",
        FakeAnswer::Error(database_error("23505", "could not create unique index")),
    );
    let check = fixture.check().await.unwrap();
    let (copy, _) = fixture.copy(&check, &["t0"]).await;
    assert_eq!(states(&copy), "D");
    assert_eq!(
        copy.status(0).missing,
        [
            MissingPart {
                kind: PartKind::Index,
                name: "t0_xml".to_owned(),
                reason: "XML indexes are not copied".to_owned(),
            },
            MissingPart {
                kind: PartKind::Index,
                name: "t0_bad".to_owned(),
                reason: "could not create unique index (23505)".to_owned(),
            },
        ]
    );
    let sent = fixture.sent();
    assert_eq!(
        sent[sent.len() - 8..],
        [
            "SAVEPOINT qd_copy",
            "create index t0_bad",
            "ROLLBACK TO SAVEPOINT qd_copy",
            "RELEASE SAVEPOINT qd_copy",
            "SAVEPOINT qd_copy",
            "alter table add t0_good",
            "RELEASE SAVEPOINT qd_copy",
            "COMMIT",
        ]
    );
}

#[tokio::test]
async fn sql_server_writes_identities_and_fails_a_table_whose_transaction_ended() {
    let identity = ColumnInfo {
        auto: Some(AutoKind::Identity { always: false }),
        ..column("id", "int")
    };
    let mut t0 = table("t0", vec![identity.clone()]);
    t0.script = Some(TableScript {
        columns: vec![identity.clone()],
        table: vec!["create table dst.t0".to_owned()],
        after_rows: vec![AfterRows {
            kind: AfterRowsKind::Index,
            name: "t0_bad".to_owned(),
            sql: "create index t0_bad".to_owned(),
        }],
        ..TableScript::default()
    });
    let t1 = table("t1", vec![identity]);
    let fixture = Fixture::new(DbKind::SqlServer, vec![t0, t1], vec![]);
    // As a conversion error does, it ends the transaction.
    fixture.server.answer(
        "create index t0_bad",
        FakeAnswer::Error(database_error("245", "Conversion failed")),
    );
    let check = fixture.check().await.unwrap();
    let copy = check.plan(&["t0"]);
    sendable(fixture.engine.copy_tables(&copy)).await;
    assert_eq!(states(&copy), "F");
    assert!(failure(&copy, 0).contains("no corresponding BEGIN TRANSACTION"));
    let sent = fixture.sent();
    let on = fixture.position("SET IDENTITY_INSERT [dst].[t0] ON");
    let rows = fixture.position("insert into [dst].[t0]");
    let off = fixture.position("SET IDENTITY_INSERT [dst].[t0] OFF");
    assert!(on < rows && rows < off, "{sent:#?}");
    assert!(sent.contains(&"SAVE TRANSACTION qd_copy".to_owned()));

    let copy = check.plan(&["t1"]);
    sendable(fixture.engine.copy_tables(&copy)).await;
    assert_eq!(states(&copy), "D");
}

#[tokio::test]
async fn postgres_moves_the_sequences_of_counted_columns_on() {
    let counted = ColumnInfo {
        auto: Some(AutoKind::Identity { always: true }),
        ..column("id", "bigint")
    };
    let text = ColumnInfo {
        auto: Some(AutoKind::Serial),
        ..column("code", "text")
    };
    let mut t0 = table("t0", vec![counted.clone(), text.clone()]);
    t0.script = Some(TableScript {
        columns: vec![counted, text],
        shared: vec![SharedObject {
            exists: "select made_seq".to_owned(),
            create: "create sequence made_seq".to_owned(),
        }],
        table: vec!["create table dst.t0".to_owned()],
        ..TableScript::default()
    });
    let fixture = Fixture::new(DbKind::Postgres, vec![t0], vec![]);
    fixture.server.answer(
        "select made_seq",
        FakeAnswer::Rows {
            columns: Vec::new(),
            rows: Vec::new(),
        },
    );
    fixture.server.answer(
        "select pg_catalog.setval",
        FakeAnswer::Rows {
            columns: Vec::new(),
            rows: Vec::new(),
        },
    );
    fixture.rows("t0", vec![vec![Value::Int(5), Value::Text("a".into())]]);
    let check = fixture.check().await.unwrap();
    let (copy, _) = fixture.copy(&check, &["t0"]).await;
    assert_eq!(states(&copy), "D");
    let target = qd_driver::InsertTarget {
        schema: Some(TO.to_owned()),
        table: "t0".to_owned(),
        columns: vec!["id".to_owned(), "code".to_owned()],
    };
    let sent = fixture.sent();
    let made = fixture.position("create sequence made_seq");
    let begun = fixture.position("BEGIN");
    let moved = fixture.position(&qd_sql::advance_sequence(&target, "id"));
    let committed = fixture.position("COMMIT");
    assert!(made < begun && moved < committed, "{sent:#?}");
    let moves = sent
        .iter()
        .filter(|sql| sql.starts_with("select pg_catalog.setval"))
        .count();
    assert_eq!(moves, 1, "not the text column");
}

#[tokio::test]
async fn a_table_gone_from_the_source_fails_alone() {
    let fixture = Fixture::new(
        DbKind::Postgres,
        vec![table("t0", ids()), table("t1", ids())],
        vec![],
    );
    let check = fixture.check().await.unwrap();
    fixture.server.set_catalog(FakeCatalog {
        namespaces: vec![
            namespace(FROM, vec![table("t1", ids())]),
            namespace(TO, vec![]),
        ],
    });
    let (copy, _) = fixture.copy(&check, &["t0", "t1"]).await;
    assert_eq!(states(&copy), "FD");
    assert_eq!(failure(&copy, 0), "it is no longer in the source");
}

#[tokio::test]
async fn servers_of_another_product_or_release_are_noted() {
    let fixture = Fixture::new(DbKind::MySql, vec![table("t0", ids())], vec![]);
    let mut maria = fixture.config.clone();
    maria
        .options
        .insert("fake.product".into(), "MariaDB".into());
    let mut mysql = fixture.config.clone();
    mysql.options.insert("fake.product".into(), "MySQL".into());
    let way = CopyWay {
        from: CopySide {
            config: &mysql,
            ..fixture.way().from
        },
        to: CopySide {
            config: &maria,
            ..fixture.way().to
        },
        refused: None,
    };
    let check = fixture.engine.check_copy(way).await.unwrap();
    let release = env!("CARGO_PKG_VERSION").rsplit_once('.').unwrap().0;
    assert_eq!(
        check.servers_note().unwrap(),
        format!(
            "MySQL {release} to MariaDB {release}: some types or collations may not exist \
             there. A table the server refuses fails alone."
        )
    );
}

#[tokio::test]
async fn an_account_that_may_not_read_the_target_table_is_said_so() {
    let fixture = Fixture::new(
        DbKind::Postgres,
        vec![table("t0", ids()), table("t1", ids())],
        vec![table("t0", ids()), table("t1", ids())],
    );
    fixture.target_rows(&[("t1", false)]);
    fixture.server.answer(
        &qd_sql::rows_in(TO, &["t0", "t1"], DbKind::Postgres),
        FakeAnswer::Error(database_error("42501", "permission denied for table t0")),
    );
    fixture.server.answer(
        &qd_sql::rows_in(TO, &["t0"], DbKind::Postgres),
        FakeAnswer::Error(database_error("42501", "permission denied for table t0")),
    );
    let check = fixture.check().await.unwrap();
    assert_eq!(
        check.tables[0].state,
        TargetState::Unreadable("permission denied for table t0 (42501)".to_owned())
    );
    assert!(matches!(check.tables[1].state, TargetState::Empty { .. }));
}
