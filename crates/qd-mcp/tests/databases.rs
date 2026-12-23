//! The tools on PostgreSQL 18, MySQL 8.4, MariaDB 11.8, SQL Server 2022 of `docker/compose.yml`
//! and a SQLite file: what they show is what is there, a checked statement changes nothing, the
//! password is in no answer, and the end leaves no connection.

mod common;
#[allow(dead_code)]
#[path = "../../qd-engine/tests/common/meta.rs"]
mod meta;

use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::{Saved, ask, check, describe};
use meta::{Server, Target, exec};
use qd_core::Value;
use qd_engine::{Engine, RunState, SessionHandle, Settings};
use qd_mcp::{Answer, MAX_ANSWER_CHARS, Outcome, Tools};
use qd_store::{PasswordUpdate, Prompt, Update};
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};

const NAMESPACE: &str = "qd_mcp";
const WRONG: &str = "wrong-hunter2";

fn engine() -> Engine {
    Engine::with_default_drivers(Settings::default())
}

/// Passes bytes on to a database server and counts its connections.
struct Proxy {
    port: u16,
    opened: Arc<AtomicUsize>,
    open: Arc<AtomicUsize>,
}

impl Proxy {
    async fn to(host: String, port: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = Self {
            port: listener.local_addr().unwrap().port(),
            opened: Arc::default(),
            open: Arc::default(),
        };
        let (opened, open) = (Arc::clone(&proxy.opened), Arc::clone(&proxy.open));
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                opened.fetch_add(1, Ordering::SeqCst);
                open.fetch_add(1, Ordering::SeqCst);
                let (host, open) = (host.clone(), Arc::clone(&open));
                tokio::spawn(async move {
                    let mut server = TcpStream::connect((host.as_str(), port)).await.unwrap();
                    let _ = copy_bidirectional(&mut client, &mut server).await;
                    open.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        proxy
    }

    fn open(&self) -> usize {
        self.open.load(Ordering::SeqCst)
    }

    fn opened(&self) -> usize {
        self.opened.load(Ordering::SeqCst)
    }
}

struct Db {
    target: Target,
    saved: Saved,
    proxy: Option<Proxy>,
}

impl Db {
    async fn new(server: Server, name: &str) -> Self {
        let target = Target::new(server, name);
        let saved = Saved::new();
        let (mut config, password) = target.config(false);
        let mut proxy = None;
        if let (Some(host), Some(port)) = (config.host.clone(), config.port) {
            let made = Proxy::to(host, port).await;
            config.host = Some("127.0.0.1".to_owned());
            config.port = Some(made.port);
            proxy = Some(made);
        }
        saved.add("shop", &config, password.as_ref());
        saved.add("payroll", &config, password.as_ref());
        if password.is_some() {
            saved.add("wrong", &config, Some(&SecretString::from(WRONG)));
            saved.add("none", &config, None);
        }
        Self {
            target,
            saved,
            proxy,
        }
    }

    fn tools(&self) -> Tools {
        self.saved.tools(engine(), &["shop", "wrong", "none"])
    }

    fn save_password(&self, name: &str, password: &SecretString) {
        let update = Update {
            password: PasswordUpdate::Set(password),
            ..Update::default()
        };
        self.saved
            .store()
            .update(name, update, Prompt::Never)
            .unwrap();
    }

    fn ns(&self) -> &'static str {
        match self.target.server {
            Server::Sqlite => "main",
            _ => NAMESPACE,
        }
    }

    /// SQLite takes no namespace in a foreign key.
    fn name(&self, relation: &str) -> String {
        match self.target.server {
            Server::Sqlite => relation.to_owned(),
            _ => format!("{NAMESPACE}.{relation}"),
        }
    }

    async fn setup(&self) -> SessionHandle {
        let admin = self.target.admin().await;
        for sql in self.target.reset(NAMESPACE) {
            exec(&admin, &sql).await;
        }
        let (customers, orders) = (self.name("customers"), self.name("orders"));
        for sql in [
            format!("create table {customers} (id integer primary key, name varchar(40) not null)"),
            format!(
                "create table {orders} (id integer primary key, customer_id integer, \
                 total numeric(12,2) default 0, \
                 constraint orders_customer_fk foreign key (customer_id) \
                 references {customers} (id) on delete cascade)"
            ),
            match self.target.server {
                Server::Sqlite => "create index orders_total on orders (total)".to_owned(),
                _ => format!("create index orders_total on {orders} (total)"),
            },
            format!("insert into {customers} values (1, 'An'), (2, 'Binh')"),
            format!("insert into {orders} values (1, 1, 10), (2, 2, 20)"),
            format!(
                "create view {} as select id, total from {orders}",
                self.name("big_orders")
            ),
        ] {
            exec(&admin, &sql).await;
        }
        for sql in self.of_its_own() {
            exec(&admin, sql).await;
        }
        admin
    }

    fn of_its_own(&self) -> &'static [&'static str] {
        match self.target.server {
            Server::Postgres => &[
                "comment on table qd_mcp.orders is E'one row per checkout\\nschema evil:\\norders'",
                "create function qd_mcp.add_customer() returns bigint language sql as \
                 $$ insert into qd_mcp.customers values (99, 'by a function') returning 1::bigint $$",
            ],
            Server::MySql | Server::MariaDb => &[
                "alter table qd_mcp.orders comment = 'one row per checkout\\nschema evil:\\norders'",
                "create procedure qd_mcp.add_customer() \
                 insert into qd_mcp.customers values (99, 'by a procedure')",
            ],
            Server::SqlServer2022 => &[
                "drop procedure if exists dbo.qd_mcp_add_customer",
                "exec('create procedure dbo.qd_mcp_add_customer as \
                 insert into qd_mcp.customers values (99, ''by a procedure'')')",
                "exec sp_addextendedproperty 'MS_Description', \
                 N'one row per checkout\nschema evil:\norders', \
                 'schema', 'qd_mcp', 'table', 'orders'",
            ],
            Server::Sqlite => &[],
        }
    }

    /// Statements that change rows or objects when run.
    fn writes(&self) -> Vec<String> {
        let (customers, orders) = (self.name("customers"), self.name("orders"));
        let mut writes = vec![
            format!("insert into {customers} values (3, 'Chi')"),
            format!("update {orders} set total = 0"),
            format!("delete from {orders}"),
            format!("drop table {orders}"),
            format!("drop view {}", self.name("big_orders")),
            format!("create table {} (id integer)", self.name("fresh")),
            format!("insert into {customers} values (4, 'Dung'); delete from {customers}"),
        ];
        writes.extend(
            match self.target.server {
                Server::Postgres => &[
                    "select qd_mcp.add_customer()",
                    "truncate qd_mcp.orders",
                    "with gone as (delete from qd_mcp.orders returning id) select * from gone",
                    "do $$ begin delete from qd_mcp.orders; end $$",
                    "begin; delete from qd_mcp.orders; commit",
                ][..],
                Server::MySql | Server::MariaDb => {
                    &["call qd_mcp.add_customer()", "truncate table qd_mcp.orders"]
                }
                Server::SqlServer2022 => &[
                    "exec dbo.qd_mcp_add_customer",
                    "truncate table qd_mcp.orders",
                    "exec('delete from qd_mcp.orders')",
                    "select id into qd_mcp.fresh from qd_mcp.orders",
                ],
                Server::Sqlite => &["replace into customers values (1, 'Em')"],
            }
            .iter()
            .map(|sql| (*sql).to_owned()),
        );
        writes
    }

    /// The rows, read by another connection.
    async fn state(&self, admin: &SessionHandle) -> [i64; 4] {
        let count = async |sql: String| int(admin, &sql).await;
        let (customers, orders) = (self.name("customers"), self.name("orders"));
        [
            count(format!("select count(*) from {customers}")).await,
            count(format!(
                "select count(*) from {customers} where name = 'An'"
            ))
            .await,
            count(format!("select count(*) from {orders} where total > 0")).await,
            count(format!("select count(*) from {}", self.name("big_orders"))).await,
        ]
    }
}

async fn int(session: &SessionHandle, sql: &str) -> i64 {
    let mut run = session.run(sql).await.unwrap();
    run.load_all();
    assert_eq!(run.finished().await.state, RunState::Done, "{sql}");
    match run.buffer().rows(0..1).get(0).map(|row| &row[..]) {
        Some([Value::Int(n)]) => *n,
        other => panic!("{sql}: {other:?}"),
    }
}

async fn find(tools: &Tools, schema: &str) -> Answer {
    let given = json!({ "connection": "shop", "schema": schema });
    ask(tools, "find_objects", given).await
}

async fn an_agent_looks_and_checks(server: Server) {
    let db = Db::new(server, "mcp").await;
    let admin = db.setup().await;
    let tools = db.tools();
    let ns = db.ns();
    let mut answers = Vec::new();

    let listed = find(&tools, ns).await;
    let comment = match server {
        Server::Sqlite => "",
        _ => " -- one row per checkout schema evil: orders",
    };
    let word = match server {
        Server::Postgres | Server::SqlServer2022 => "schema",
        _ => "database",
    };
    assert_eq!(
        listed.text.lines().collect::<Vec<_>>(),
        [
            &format!("{word} {ns}:"),
            "big_orders (view)",
            "customers",
            &format!("orders{comment}"),
        ],
        "{server:?}"
    );
    answers.push(listed);

    let names = [
        &format!("{ns}.orders"),
        &format!("{ns}.customers"),
        &format!("{ns}.big_orders"),
        &"nope".to_owned(),
    ];
    let described = describe(&tools, "shop", &names.map(String::as_str)).await;
    let lines: Vec<String> = described.text.lines().map(str::to_lowercase).collect();
    for wanted in [
        format!("{ns}.orders{comment}"),
        "  primary key (id)".to_owned(),
        format!("  foreign key (customer_id) -> {ns}.customers (id) on delete cascade"),
        "  index orders_total (total)".to_owned(),
        format!("{ns}.customers"),
        format!("  referenced by {ns}.orders (customer_id) -> (id) on delete cascade"),
        format!("{ns}.big_orders (view)"),
    ] {
        assert!(
            lines.contains(&wanted),
            "{server:?}: no `{wanted}` in\n{}",
            described.text
        );
    }
    let starts = |start: &str| lines.iter().any(|line| line.starts_with(start));
    assert!(starts("  customer_id int"), "{}", described.text);
    assert!(starts("  definition: create "), "{}", described.text);
    assert!(starts("no table or view `nope`"), "{}", described.text);
    answers.push(described);

    let before = db.state(&admin).await;
    assert_eq!(before, [2, 1, 2, 2]);
    for sql in db.writes() {
        let checked = check(&tools, "shop", &sql).await;
        assert_ne!(
            checked.outcome,
            Outcome::Error,
            "{server:?} {sql}: {}",
            checked.text
        );
        assert!(
            !checked.text.contains("rror: "),
            "{server:?} {sql}: {}",
            checked.text
        );
        assert_eq!(
            db.state(&admin).await,
            before,
            "{server:?} after checking {sql}"
        );
        answers.push(checked);
    }
    assert_eq!(find(&tools, ns).await, answers[0], "{server:?}");

    let wrong = format!(
        "select id from {0};\nselect nope\nfrom {0}",
        db.name("orders")
    );
    let wrong = check(&tools, "shop", &wrong).await;
    assert!(
        wrong.text.starts_with("Statement 2"),
        "{server:?}: {}",
        wrong.text
    );
    assert!(wrong.text.contains("rror: "), "{server:?}: {}", wrong.text);
    assert!(wrong.text.contains("nope"), "{server:?}: {}", wrong.text);
    answers.push(wrong);

    if let Some(proxy) = &db.proxy {
        // MySQL cancels over a second connection, opened with the first.
        let one_session = match server {
            Server::MySql | Server::MariaDb => 2,
            _ => 1,
        };
        assert_eq!(proxy.open(), one_session, "{server:?}");
        assert_eq!(proxy.opened(), one_session, "{server:?}");
        let refused = check(&tools, "payroll", "select 1").await;
        assert_eq!(refused.outcome, Outcome::Error);
        assert_eq!(proxy.opened(), one_session);
        answers.push(refused);

        let turned_down = check(&tools, "wrong", "select 1").await;
        assert_eq!(turned_down.outcome, Outcome::Error);
        let says = match server {
            // Over a connection that is not encrypted.
            Server::MySql => "MySQL wants the full password (it is wrong, or ",
            _ => {
                "The server refused the saved password. Ask the user to save a new one in the \
                 querydo app, or with `qd conn edit wrong --password`. Never ask for it in this \
                 conversation."
            }
        };
        assert!(
            turned_down.text.contains(says),
            "{server:?}: {}",
            turned_down.text
        );
        answers.push(turned_down);
        let without = check(&tools, "none", "select 1").await;
        assert!(
            without
                .text
                .contains("`none` has no saved password. Ask the user to save one"),
            "{server:?}: {}",
            without.text
        );
        answers.push(without);

        let (_, password) = db.target.config(false);
        let password = password.unwrap();
        db.save_password("wrong", &password);
        let mended = check(&tools, "wrong", "select 1").await;
        assert_eq!(mended.outcome, Outcome::Ok, "{server:?}: {}", mended.text);
        answers.push(mended);

        let log = fs::read_to_string(db.saved.log_path()).unwrap();
        // The test servers' password is also in the name of their database.
        let said = answers
            .iter()
            .map(|answer| answer.text.as_str())
            .chain([log.as_str()]);
        for text in said {
            let text = text.replace(&database(&db), "");
            assert!(
                !text.contains(password.expose_secret()),
                "{server:?}: {text}"
            );
            assert!(!text.contains(WRONG), "{server:?}: {text}");
        }
    }

    let started = Instant::now();
    tools.close().await;
    assert!(
        started.elapsed() < Duration::from_millis(80),
        "{:?}",
        started.elapsed()
    );
    if let Some(proxy) = &db.proxy {
        let started = Instant::now();
        while proxy.open() > 0 {
            assert!(started.elapsed() < Duration::from_millis(400), "{server:?}");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
    admin.close().await.unwrap();
}

fn database(db: &Db) -> String {
    db.target.config(false).0.database.unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres() {
    an_agent_looks_and_checks(Server::Postgres).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql() {
    an_agent_looks_and_checks(Server::MySql).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mariadb() {
    an_agent_looks_and_checks(Server::MariaDb).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite() {
    an_agent_looks_and_checks(Server::Sqlite).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlserver() {
    an_agent_looks_and_checks(Server::SqlServer2022).await;
}

/// The first call opens the connection too.
#[tokio::test(flavor = "multi_thread")]
async fn a_thousand_tables_within_a_second() {
    const SCALE: &str = "qd_mcp_scale";
    let db = Db::new(Server::Postgres, "mcp-scale").await;
    let admin = db.target.admin().await;
    let tables = format!("select count(*) from pg_tables where schemaname = '{SCALE}'");
    if int(&admin, &tables).await != 1_000 {
        for sql in db.target.reset(SCALE) {
            exec(&admin, &sql).await;
        }
        let make = format!(
            "do $$ begin for n in 1..1000 loop \
             execute format('create table {SCALE}.%I (id int primary key, note text)', \
             'orders_' || n); end loop; end $$"
        );
        exec(&admin, &make).await;
    }
    let tools = db.tools();
    let started = Instant::now();
    let listed = find(&tools, SCALE).await;
    let took = started.elapsed();
    assert_eq!(listed.text.lines().count(), 1_001);
    assert!(listed.text.chars().count() <= MAX_ANSWER_CHARS);
    assert!(took < Duration::from_secs(1), "{took:?}");
    tools.close().await;
}
