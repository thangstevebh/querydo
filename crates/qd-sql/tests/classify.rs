//! What a statement does (`classify`) and the shape of a query (`select_shape`), by dialect.

use std::fmt::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use qd_core::DbKind;
use qd_sql::{
    Class, Danger, Dialect, FalseOrigin, ReadCheck, TokenKind, TxEffect, classify, false_origin,
    only_plain_reads, select_shape, split, statement_count, tokenize,
};

const KINDS: [DbKind; 4] = DbKind::ALL;

fn render(cases: &[&str], kind: DbKind) -> String {
    let mut out = String::new();
    for sql in cases {
        let class = classify(sql, kind);
        writeln!(out, "{sql}").unwrap();
        write!(
            out,
            "  {} · {:?} · {:?}",
            class.verb, class.read, class.transaction
        )
        .unwrap();
        if let Some(danger) = &class.danger {
            write!(out, " · {danger:?}").unwrap();
        }
        writeln!(out).unwrap();
    }
    out
}

fn assert_read(cases: &[&str], kind: DbKind, read: ReadCheck) {
    for sql in cases {
        assert_eq!(classify(sql, kind).read, read, "{kind:?}: {sql}");
    }
}

const POSTGRES_READS: [&str; 34] = [
    "select 1",
    "SELECT * FROM orders WHERE id = 1",
    "select * from t for update",
    "with x as (select 1) select * from x",
    "with recursive r(n) as (select 1 union all select n + 1 from r where n < 5) select * from r",
    "with x as materialized (select 1), y as not materialized (select 2) select * from x, y",
    "values (1), (2)",
    "table orders",
    "show search_path",
    "explain select * from t",
    "explain (format json) delete from t",
    "explain verbose update t set a = 1",
    "explain (analyze false) delete from t",
    "set search_path = public",
    "SET TIME ZONE 'UTC'",
    "set default_transaction_read_only = on",
    "set session characteristics as transaction read only",
    "begin",
    "begin isolation level serializable",
    "start transaction read only",
    "commit",
    "rollback",
    "end",
    "abort",
    "savepoint a",
    "release savepoint a",
    "rollback to savepoint a",
    "declare c cursor with hold for select * from t",
    "fetch 10 from c",
    "select set_config('search_path', 'public', false)",
    "reset search_path",
    "(select 1) union (select 2)",
    "select 'delete from t' -- update t set a = 1",
    "-- only a comment",
];

/// Statements that turn read-only mode off for the ones after them, all blocked.
const POSTGRES_TURNS_OFF: [&str; 21] = [
    "SET default_transaction_read_only = off",
    "set default_transaction_read_only to default",
    "RESET default_transaction_read_only",
    "reset all",
    "discard all",
    "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE",
    "select set_config('default_transaction_read_only', 'off', false)",
    "SELECT pg_catalog.set_config('DEFAULT_TRANSACTION_READ_ONLY', 'off', false)",
    "select \"set_config\"('default_transaction_read_only', 'off', false)",
    r"select set_config(E'default_transaction_read\137only', 'off', false)",
    "select set_config(name, 'off', false) from settings",
    "select set_config('default_' || 'transaction_read_only', 'off', false)",
    "BEGIN READ WRITE",
    "START TRANSACTION READ WRITE",
    "set transaction read write",
    "set transaction_read_only = off",
    "set local default_transaction_read_only = off",
    "set session default_transaction_read_only = 'off'",
    "Set /* x */ Default_Transaction_Read_Only = False",
    "begin isolation level read committed, read write",
    "with x as (select set_config('default_transaction_read_only', 'off', false)) select * from x",
];

const POSTGRES_NOT_READS: [&str; 32] = [
    "insert into t values (1)",
    "update t set a = 1 where id = 1",
    "delete from t where id = 1",
    "with x as (delete from t returning *) select * from x",
    "with x as (insert into t values (1) returning *) select * from x",
    "create table t (a int)",
    "create temp table t (a int)",
    "create extension pgcrypto",
    "select * into t2 from t",
    "truncate t",
    "refresh materialized view mv",
    "copy t from stdin",
    "copy (select 1) to program 'true'",
    "alter role r set default_transaction_read_only = off",
    "prepare p as insert into t values (1)",
    "execute p",
    "explain analyze insert into t values (1)",
    "explain (analyze, buffers) update t set a = 1 where id = 1",
    "call p()",
    "do $$ begin perform set_config('x', 'y', false); end $$",
    "lock table t in access exclusive mode",
    "notify c",
    "listen c",
    "vacuum",
    "analyze t",
    "checkpoint",
    "alter system set work_mem = '1MB'",
    "merge into t using u on t.id = u.id when matched then delete",
    "commit prepared 'x'",
    "prepare transaction 'x'",
    "discard plans",
    "select nextval('s'); insert into t values (1)",
];

const POSTGRES_DANGER: [&str; 33] = [
    "update orders set status = 'x'",
    "UPDATE ONLY public.orders SET a = 1",
    "update \"Orders\" set a = 1",
    "update t set a = (select max(b) from u where u.id = 1)",
    "update t set a = 1 from u",
    "update t set a = 1 where current of c",
    "delete from cart_items",
    "delete from t using u",
    "DELETE /* all */ FROM t",
    "with x as (delete from t returning *) select * from x",
    "with x as (select 1) delete from t",
    "explain analyze delete from t",
    "explain delete from t",
    "drop table orders_backup",
    "drop table if exists a, b",
    "DROP MATERIALIZED VIEW IF EXISTS mv cascade",
    "drop index concurrently idx",
    "drop schema s cascade",
    "drop database d",
    "drop function f(int)",
    "truncate audit_log",
    "truncate table only a, b",
    "alter table orders drop column legacy_code",
    "alter table orders drop legacy_code",
    "alter table if exists only orders drop constraint c",
    "alter table t alter column c drop default",
    "alter table t alter column c drop not null",
    "alter table t add column c int",
    "create function f() returns void language sql as $$ delete from t $$",
    "CREATE FUNCTION f() RETURNS void LANGUAGE sql BEGIN ATOMIC delete from t; END",
    "insert into t values (1) on conflict (id) do update set a = 1",
    "select 1; delete from t",
    "delete from t where id = 1; drop table u",
];

const POSTGRES_TRANSACTIONS: [&str; 14] = [
    "begin",
    "commit and chain",
    "rollback to a",
    "vacuum full t",
    "create index concurrently i on t (a)",
    "create unique index concurrently i on t (a)",
    "reindex table concurrently t",
    "reindex database d",
    "create database x",
    "alter system set work_mem = '1MB'",
    "discard all",
    "set transaction isolation level serializable",
    "refresh materialized view concurrently mv",
    "create index i on t (a)",
];

const MYSQL_READS: [&str; 30] = [
    "select 1",
    "select * from t into @x",
    "show tables",
    "describe t",
    "desc t",
    "explain select 1",
    "explain format=json delete from t",
    "use shop",
    "set names utf8mb4",
    "set @a = 1",
    "set autocommit = 0",
    "set session sql_mode = ''",
    "set @@session.sql_mode = 'ANSI'",
    "set session transaction read only",
    "set session transaction isolation level read committed",
    "set transaction isolation level serializable",
    "set transaction_read_only = 1",
    "begin",
    "begin work",
    "start transaction",
    "start transaction read only, with consistent snapshot",
    "commit",
    "rollback work to savepoint a",
    "savepoint a",
    "release savepoint a",
    "table t",
    "with x as (select 1) select * from x",
    "/*!40101 SET NAMES utf8mb4 */",
    "/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */",
    "analyze format=json select 1",
];

/// As above, for MySQL 8.4 and 8.0, MariaDB 11.8 and 10.11.
const MYSQL_TURNS_OFF: [&str; 25] = [
    "SET SESSION TRANSACTION READ WRITE",
    "set transaction read write",
    "SET transaction_read_only = off",
    "set @@session.transaction_read_only = 0",
    "set @@transaction_read_only = DEFAULT",
    "SET SESSION tx_read_only = 0",
    "set tx_read_only = OFF",
    "set @@tx_read_only := 0",
    "START TRANSACTION READ WRITE",
    "/*! set session transaction read write */",
    "/*!80000 SET transaction_read_only = 0 */",
    "/*M!100100 set tx_read_only=0 */",
    "SET STATEMENT tx_read_only = 0 FOR INSERT INTO t VALUES (1)",
    "set statement transaction_read_only=0 for select 1",
    "set sql_mode = '', transaction_read_only = 0",
    "set statement max_statement_time=1, tx_read_only=OFF for update t set a = 1",
    "set session_track_system_variables = ''",
    "SET SESSION session_track_system_variables = 'autocommit'",
    "set @@session.session_track_system_variables = ''",
    "set local session_track_transaction_info = OFF",
    "set @@session_track_state_change = 1",
    "set `session_track_system_variables` = ''",
    "set names utf8mb4, session_track_system_variables = ''",
    "/*!80000 set session_track_system_variables = '' */",
    "SET STATEMENT session_track_system_variables = '' FOR SELECT 1",
];

const MYSQL_NOT_READS: [&str; 34] = [
    "insert into t values (1)",
    "replace into t values (1)",
    "update t set a = 1 where id = 1",
    "delete from t where id = 1",
    "insert into t select * from u",
    "create table t (a int)",
    "create temporary table t (a int)",
    "alter table t add c int",
    "create index i on t (a)",
    "rename table a to b",
    "truncate t",
    "drop table t",
    "call p()",
    "lock tables t write",
    "optimize table t",
    "select * from t into outfile '/tmp/x'",
    "select * into dumpfile '/tmp/x' from t",
    "prepare s from 'set session transaction read write'",
    "execute s",
    "do 0",
    "set global max_connections = 10",
    "set persist sql_mode = ''",
    "set @@global.sql_mode = ''",
    "set password = 'x'",
    "analyze table t",
    "explain analyze delete from t",
    "analyze delete from t",
    "set statement max_statement_time = 1 for delete from t",
    "handler t open",
    "kill 5",
    "load data infile 'x' into table t",
    "xa start 'x'",
    "grant select on shop.* to u",
    "set default role all to u",
];

const MYSQL_DANGER: [&str; 20] = [
    "delete from cart_items",
    "DELETE LOW_PRIORITY QUICK FROM t LIMIT 10",
    "delete t1, t2 from t1 join t2 on t1.id = t2.id",
    "delete from t1 using t1 join t2 on t1.id = t2.id",
    "update t1 join t2 on t1.id = t2.id set t1.a = t2.a",
    "update low_priority ignore t set a = 1 order by id limit 1",
    "update `orders` set a = 1",
    "with x as (select 1) delete from t",
    "drop temporary table if exists t",
    "drop database d",
    "drop prepare s",
    "alter table orders drop column legacy_code",
    "alter table t drop primary key",
    "alter table t drop foreign key fk",
    "alter table t drop index i",
    "alter table t drop partition p1",
    "truncate table audit_log",
    "/*! delete from t */",
    "set statement max_statement_time = 1 for delete from t",
    "create procedure p() begin delete from t; end",
];

const MYSQL_TRANSACTIONS: [&str; 15] = [
    "create table t (a int)",
    "create temporary table t (a int)",
    "drop temporary table t",
    "lock tables t read",
    "unlock tables",
    "set autocommit = 1",
    "set autocommit = 0",
    "set autocommit=ON",
    "begin",
    "start transaction",
    "start replica",
    "load data infile 'x' into table t",
    "grant select on shop.* to u",
    "analyze table t",
    "rename table a to b",
];

const SQLITE_READS: [&str; 16] = [
    "select 1",
    "select * from t",
    "with x as (select 1) select * from x",
    "values (1)",
    "explain select 1",
    "explain query plan delete from t",
    "pragma table_info(t)",
    "pragma query_only = 0",
    "begin",
    "begin immediate transaction",
    "commit",
    "end transaction",
    "rollback",
    "savepoint a",
    "release a",
    "rollback to a",
];

const SQLITE_NOT_READS: [&str; 16] = [
    "insert into t values (1)",
    "insert or replace into t values (1)",
    "update t set a = 1 where id = 1",
    "delete from t where id = 1",
    "create table t (a int)",
    "create temp table t (a int)",
    "attach 'other.db' as o",
    "detach o",
    "vacuum",
    "vacuum into '/tmp/x.db'",
    "analyze",
    "reindex",
    "drop table t",
    "replace into t values (1)",
    "set x = 1",
    "show tables",
];

const SQLITE_DANGER: [&str; 7] = [
    "delete from t",
    "update or replace t set a = 1",
    "update [order items] set a = 1",
    "drop table if exists t",
    "drop trigger tr",
    "alter table t drop column c",
    "create trigger tr after insert on t begin delete from u; end",
];

const SQLSERVER_READS: [&str; 36] = [
    "select 1",
    "SELECT TOP (10) * FROM dbo.orders WITH (NOLOCK) WHERE id = 1",
    "select @x = count(*) from t",
    "with x as (select 1 as a) select * from x",
    "select a from t union all select b from u",
    "select * from t order by a offset 10 rows fetch next 5 rows only",
    "select name from sys.tables for xml path('')",
    "select case when a = 1 then 'x' else 'y' end from t",
    "select 1\nselect 2",
    "set nocount on",
    "set transaction isolation level snapshot",
    "SET @x = (select max(id) from t)",
    "declare @x int = 1",
    "declare @t table (a int)",
    "declare c cursor local fast_forward for select a from t",
    "declare c cursor for select a from t for update of a",
    "declare c cursor for select a from t open c fetch next from c into @a",
    "open c",
    "close c",
    "deallocate c",
    "begin tran",
    "BEGIN TRANSACTION t1 WITH MARK 'm'",
    "commit",
    "commit tran",
    "rollback transaction",
    "save tran s1",
    "print 'hello'",
    "raiserror ('x', 16, 1)",
    "throw 50000, 'x', 1",
    "waitfor delay '00:00:01'",
    "use qd_test",
    "if exists (select 1 from t) select 1 else select 2",
    "while @i < 10 begin set @i += 1 end",
    "begin try select 1 end try begin catch select error_message() end catch",
    "begin select 1; select 2; end",
    "SELECT [delete], \"update\" FROM [exec]",
];

const SQLSERVER_NOT_READS: [&str; 33] = [
    "insert into t values (1)",
    "insert t select * from u",
    "insert into t exec p",
    "update t set a = 1 where id = 1",
    "update statistics t",
    "delete from t where id = 1",
    "merge t using u on t.id = u.id when matched then update set a = u.a",
    "exec p",
    "execute sp_executesql N'select 1'",
    "exec ('select 1')",
    "select * into #t from u",
    "select a into dbo.copy from t",
    "with x as (select 1 as a) select * into #t from x",
    "create table t (a int)",
    "create or alter procedure p as select 1",
    "alter database current set read_only",
    "grant select on t to u",
    "backup database qd_test to disk = 'x.bak'",
    "dbcc checkdb",
    "kill 53",
    "bulk insert t from 'x.csv'",
    "waitfor (receive top (1) * from q)",
    "begin dialog conversation @h from service s to service 't'",
    "end conversation @h",
    "select 1 delete from t where id = 1",
    "select 1\ninsert into t values (1)",
    "select 1 union select 2 merge t using u on 1 = 0 when not matched then insert values (1)",
    "if 1 = 1 delete from t where id = 1",
    "begin select 1; delete from t where id = 1; end",
    "while 1 = 1 begin update t set a = 1 where id = 1 end",
    "begin try insert into t values (1) end try begin catch select 1 end catch",
    "select a from t where id = 1 disable trigger tr on t",
    "select 1 exec p",
];

const SQLSERVER_DANGER: [&str; 16] = [
    "delete from t",
    "delete t",
    "DELETE TOP (10) FROM dbo.[order items]",
    "delete a from t as a join u on a.id = u.id",
    "update t set a = 1",
    "update top (5) dbo.t set a = 1",
    "update a set x = 1 from t as a join u on a.id = u.id",
    "drop table if exists t",
    "drop proc p",
    "truncate table [audit log]",
    "alter table t drop column c",
    "alter table t drop constraint ck",
    "select 1 delete from t",
    "if @x = 1 delete from t",
    "delete from t where id = 1 delete from u",
    "begin try drop table t end try begin catch end catch",
];

const SQLSERVER_TRANSACTIONS: [&str; 14] = [
    "begin transaction",
    "begin distributed transaction",
    "begin",
    "commit work",
    "rollback tran",
    "save transaction s1",
    "create database x",
    "alter database x set single_user",
    "drop database x",
    "backup log x to disk = 'x.trn'",
    "restore database x from disk = 'x.bak'",
    "reconfigure",
    "create table t (a int)",
    "begin tran update t set a = 1 where id = 1 commit",
];

#[test]
fn postgres() {
    let kind = DbKind::Postgres;
    assert_read(&POSTGRES_READS, kind, ReadCheck::Reads);
    assert_read(&POSTGRES_TURNS_OFF, kind, ReadCheck::TurnsOffReadOnly);
    assert_read(&POSTGRES_NOT_READS, kind, ReadCheck::NotARead);
    let all = [
        &POSTGRES_READS[..],
        &POSTGRES_TURNS_OFF,
        &POSTGRES_NOT_READS,
        &POSTGRES_DANGER,
        &POSTGRES_TRANSACTIONS,
    ]
    .concat();
    insta::assert_snapshot!(render(&all, kind));
}

#[test]
fn mysql() {
    let kind = DbKind::MySql;
    assert_read(&MYSQL_READS, kind, ReadCheck::Reads);
    assert_read(&MYSQL_TURNS_OFF, kind, ReadCheck::TurnsOffReadOnly);
    assert_read(&MYSQL_NOT_READS, kind, ReadCheck::NotARead);
    let all = [
        &MYSQL_READS[..],
        &MYSQL_TURNS_OFF,
        &MYSQL_NOT_READS,
        &MYSQL_DANGER,
        &MYSQL_TRANSACTIONS,
    ]
    .concat();
    insta::assert_snapshot!(render(&all, kind));
}

#[test]
fn sqlite() {
    let kind = DbKind::Sqlite;
    assert_read(&SQLITE_READS, kind, ReadCheck::Reads);
    assert_read(&SQLITE_NOT_READS, kind, ReadCheck::NotARead);
    let all = [&SQLITE_READS[..], &SQLITE_NOT_READS, &SQLITE_DANGER].concat();
    insta::assert_snapshot!(render(&all, kind));
}

/// Only the statement layer guards a read-only SQL Server connection, so statements that T-SQL runs
/// without `;` between them are read one by one.
#[test]
fn sqlserver() {
    let kind = DbKind::SqlServer;
    assert_read(&SQLSERVER_READS, kind, ReadCheck::Reads);
    assert_read(&SQLSERVER_NOT_READS, kind, ReadCheck::NotARead);
    for sql in SQLSERVER_DANGER {
        assert!(classify(sql, kind).danger.is_some(), "{sql}");
        assert_eq!(classify(sql, kind).read, ReadCheck::NotARead, "{sql}");
    }
    let all = [
        &SQLSERVER_READS[..],
        &SQLSERVER_NOT_READS,
        &SQLSERVER_DANGER,
        &SQLSERVER_TRANSACTIONS,
    ]
    .concat();
    insta::assert_snapshot!(render(&all, kind));
}

/// What the SQL Server driver counts to tell a lone `SELECT`, which returns one result set,
/// from text that runs more than one statement.
#[test]
fn statement_counts() {
    let sqlserver = |sql: &str| statement_count(sql, DbKind::SqlServer);
    assert_eq!(sqlserver("select 1"), 1);
    assert_eq!(sqlserver("select 1;"), 1);
    assert_eq!(sqlserver("-- only a comment"), 0);
    assert_eq!(sqlserver("select a from t union all select b from u"), 1);
    assert_eq!(
        sqlserver("select (select 1) as x where exists (select 2)"),
        1
    );
    assert_eq!(sqlserver("with c as (select 1 as a) select a from c"), 1);
    assert_eq!(
        sqlserver("select case when 1 = 1 then 'a' else 'b' end as x"),
        1
    );
    assert_eq!(sqlserver("select 1 select 2"), 2);
    assert_eq!(sqlserver("select 1; select 2"), 2);
    assert_eq!(sqlserver("select 1\ngo\nselect 2"), 2);
    assert_eq!(sqlserver("declare @x int = 1 select @x"), 2);
    assert_eq!(sqlserver("insert into t select 1"), 1);
    assert!(sqlserver("if 1 = 1 select 1 else select 2") > 1);
    assert_eq!(statement_count("select 1; select 2", DbKind::Postgres), 2);
    assert_eq!(statement_count("select 1 select 2", DbKind::Postgres), 1);
}

/// The servers end a number at the first letter that is not part of it, so the word after it
/// counts. Each of these runs on the test servers of `docker/compose.yml`.
#[test]
fn a_word_glued_to_a_number_is_a_word() {
    for number in [
        "1", "1.", "1.5", "1e", "1e5", "1.e+", "$1", "$1.5", "$.", "€", "¤1", "£2",
    ] {
        for rest in ["update t set n = 9", "drop table t", "truncate table t"] {
            let sql = format!("select {number}{rest}");
            let class = classify(&sql, DbKind::SqlServer);
            assert_eq!(class.read, ReadCheck::NotARead, "{sql}");
            assert_eq!(statement_count(&sql, DbKind::SqlServer), 2, "{sql}");
        }
    }
    let hex = classify("select 0x1update t set n = 9", DbKind::SqlServer);
    assert_eq!(hex.read, ReadCheck::NotARead);
    assert_eq!(
        classify("select 1delete from t", DbKind::SqlServer).danger,
        classify("delete from t", DbKind::SqlServer).danger
    );
    for (sql, count) in [
        ("select $action, 1 as n", 1),
        ("select 0xdeadbeef as n", 1),
        ("select 1e5 as n, 1.5e-3 as m", 1),
    ] {
        assert_eq!(statement_count(sql, DbKind::SqlServer), count, "{sql}");
        assert_eq!(classify(sql, DbKind::SqlServer).read, ReadCheck::Reads);
    }
}

#[test]
fn numbers_end_where_the_server_ends_them() {
    use DbKind::{MySql, Postgres, SqlServer, Sqlite};
    let numbers = |sql: &str, kind| -> Vec<String> {
        tokenize(sql, kind)
            .into_iter()
            .filter(|token| token.kind == TokenKind::Number)
            .map(|token| sql[token.range].to_owned())
            .collect()
    };
    for kind in KINDS {
        for number in ["0", "42", "1.5", "1.", "1e5", "1.5E-3", "1e+10", "0x1F"] {
            assert_eq!(numbers(number, kind), [number], "{kind:?}");
            let list = format!("({number},{number})");
            assert_eq!(numbers(&list, kind), [number, number], "{kind:?}");
        }
        for (sql, first) in [("1.for", "1."), ("1.5for", "1.5"), ("1e5for", "1e5")] {
            assert_eq!(numbers(sql, kind), [first], "{kind:?}");
            let last = tokenize(sql, kind).pop().unwrap();
            assert_eq!((last.kind, &sql[last.range]), (TokenKind::Word, "for"));
        }
    }
    for kind in [Postgres, Sqlite, SqlServer] {
        assert_eq!(numbers("1for", kind), ["1"], "{kind:?}");
    }
    // A name of MySQL may start with a digit.
    assert_eq!(numbers("1st_col", MySql), ["1st_col"]);
    assert_eq!(numbers("1st.2nd", MySql), ["1st", "2nd"]);
    assert_eq!(
        numbers("1_000 + 0b101 + 0o17", Postgres),
        ["1_000", "0b101", "0o17"]
    );
    assert_eq!(numbers("1else", SqlServer), ["1e"]);
    assert_eq!(numbers("1else", Postgres), ["1"]);
    assert_eq!(numbers("$1.50 £2 $identity", SqlServer), ["$1.50", "£2"]);
}

/// Every word that cuts T-SQL text into statements is reserved: none of them is a bare name.
#[test]
fn sqlserver_statement_words_are_reserved() {
    let kind = DbKind::SqlServer;
    for sql in [
        "select 1 alter table t add a int",
        "select 1 backup database x to disk = 'x'",
        "select 1 bulk insert t from 'x'",
        "select 1 checkpoint",
        "select 1 dbcc checkdb",
        "select 1 deny select on t to u",
        "select 1 grant select on t to u",
        "select 1 kill 53",
        "select 1 readtext t.c @p 0 1",
        "select 1 reconfigure",
        "select 1 restore database x from disk = 'x'",
        "select 1 revert",
        "select 1 revoke select on t from u",
        "select 1 setuser",
        "select 1 shutdown",
        "select 1 updatetext t.c @p 0 0 'x'",
        "select 1 writetext t.c @p 'x'",
        "select 1 enable trigger tr on t",
        "select 1 move conversation @h to @g",
        "select 1 send on conversation @h",
        "select 1 get conversation group @g from q",
        "select 1 receive top (1) * from q",
    ] {
        assert_eq!(classify(sql, kind).read, ReadCheck::NotARead, "{sql}");
    }
    for word in [
        "ALTER",
        "BACKUP",
        "BEGIN",
        "BREAK",
        "BULK",
        "CHECKPOINT",
        "CLOSE",
        "COMMIT",
        "CONTINUE",
        "CREATE",
        "DBCC",
        "DEALLOCATE",
        "DECLARE",
        "DELETE",
        "DENY",
        "DROP",
        "ELSE",
        "END",
        "EXEC",
        "EXECUTE",
        "FETCH",
        "GOTO",
        "GRANT",
        "IF",
        "INSERT",
        "KILL",
        "MERGE",
        "OPEN",
        "PRINT",
        "RAISERROR",
        "READTEXT",
        "RECONFIGURE",
        "RESTORE",
        "RETURN",
        "REVERT",
        "REVOKE",
        "ROLLBACK",
        "SAVE",
        "SELECT",
        "SET",
        "SETUSER",
        "SHUTDOWN",
        "TRUNCATE",
        "UPDATE",
        "UPDATETEXT",
        "USE",
        "WAITFOR",
        "WHILE",
        "WRITETEXT",
    ] {
        assert!(qd_sql::is_reserved(word, kind), "{word}");
    }
    for name in [
        "move", "send", "get", "receive", "enable", "disable", "throw",
    ] {
        let sql = format!("select a {name} from {name}");
        assert_eq!(classify(&sql, kind).read, ReadCheck::Reads, "{sql}");
    }
}

fn danger(sql: &str, kind: DbKind) -> Option<Danger> {
    classify(sql, kind).danger
}

#[test]
fn dangerous_statements_name_what_they_act_on() {
    let pg = DbKind::Postgres;
    assert_eq!(
        danger("update orders set status = 'x'", pg),
        Some(Danger::UpdateWithoutWhere {
            table: Some("orders".into())
        })
    );
    assert_eq!(
        danger("UPDATE ONLY Public.\"Orders\" SET a = 1", pg),
        Some(Danger::UpdateWithoutWhere {
            table: Some("public.Orders".into())
        })
    );
    assert_eq!(
        danger("drop table if exists a, b", pg),
        Some(Danger::Drop {
            object: "TABLE".into(),
            name: None
        })
    );
    assert_eq!(
        danger("DROP MATERIALIZED VIEW IF EXISTS mv cascade", pg),
        Some(Danger::Drop {
            object: "MATERIALIZED VIEW".into(),
            name: Some("mv".into())
        })
    );
    assert_eq!(
        danger("alter table orders drop column legacy_code", pg),
        Some(Danger::AlterDrop {
            object: "TABLE".into(),
            name: Some("orders".into()),
            dropped: "COLUMN".into()
        })
    );
    assert_eq!(
        danger("alter table t drop primary key", DbKind::MySql),
        Some(Danger::AlterDrop {
            object: "TABLE".into(),
            name: Some("t".into()),
            dropped: "PRIMARY KEY".into()
        })
    );
    assert_eq!(
        danger(
            "delete t1, t2 from t1 join t2 on t1.id = t2.id",
            DbKind::MySql
        ),
        Some(Danger::DeleteWithoutWhere { table: None })
    );
    assert_eq!(
        danger("truncate audit_log", pg),
        Some(Danger::Truncate {
            table: Some("audit_log".into())
        })
    );
    let ms = DbKind::SqlServer;
    let table = |name: &str| Some(name.to_owned());
    for (sql, expected) in [
        ("delete t", Danger::DeleteWithoutWhere { table: table("t") }),
        (
            "DELETE TOP (10) PERCENT FROM dbo.[order items]",
            Danger::DeleteWithoutWhere {
                table: table("dbo.order items"),
            },
        ),
        (
            "delete a from t as a join u on a.id = u.id",
            Danger::DeleteWithoutWhere { table: None },
        ),
        (
            "update top (5) dbo.t set a = 1",
            Danger::UpdateWithoutWhere {
                table: table("dbo.t"),
            },
        ),
        (
            "update [a]]b] set x = 1",
            Danger::UpdateWithoutWhere {
                table: table("a]b"),
            },
        ),
        (
            "update a set x = 1 from t as a join u on a.id = u.id",
            Danger::UpdateWithoutWhere { table: None },
        ),
        (
            "drop table if exists t",
            Danger::Drop {
                object: "TABLE".into(),
                name: table("t"),
            },
        ),
        (
            "alter table t drop column if exists c",
            Danger::AlterDrop {
                object: "TABLE".into(),
                name: table("t"),
                dropped: "COLUMN".into(),
            },
        ),
        (
            "drop table t if exists (select 1 from u) delete from u",
            Danger::Drop {
                object: "TABLE".into(),
                name: table("t"),
            },
        ),
        (
            "drop proc dbo.p",
            Danger::Drop {
                object: "PROC".into(),
                name: table("dbo.p"),
            },
        ),
        (
            "select 1 delete from t where id = 1 delete from u",
            Danger::DeleteWithoutWhere { table: table("u") },
        ),
        (
            "if @x = 1 truncate table t",
            Danger::Truncate { table: table("t") },
        ),
    ] {
        assert_eq!(danger(sql, ms), Some(expected), "{sql}");
    }
    for sql in [
        "create procedure p as delete from t",
        "create or alter trigger tr on t after insert as delete from u",
        "update t set a = 1 where id = 1 select 1",
        "delete from t where current of c",
        "merge t using u on t.id = u.id when matched then delete",
        "update statistics t",
    ] {
        assert_eq!(danger(sql, ms), None, "{sql}");
    }
    for kind in KINDS {
        assert_eq!(danger("delete from t where id = 1", kind), None, "{kind:?}");
        assert_eq!(
            danger("update t set a = 1 where true", kind),
            None,
            "{kind:?}"
        );
        assert_eq!(danger("select 'drop table t'", kind), None, "{kind:?}");
        assert_eq!(danger("insert into t values ('delete from t')", kind), None);
    }
}

/// The words the app's dialog and `qd` put before each statement.
#[test]
fn dangers_have_titles() {
    let pg = DbKind::Postgres;
    let title = |sql: &str, kind| danger(sql, kind).map(|danger| danger.title());
    for (sql, expected) in [
        ("update orders set status = 'x'", "UPDATE without WHERE"),
        ("delete from cart_items", "DELETE without WHERE"),
        ("drop table orders_backup_2025", "DROP TABLE"),
        ("DROP MATERIALIZED VIEW mv", "DROP MATERIALIZED VIEW"),
        ("drop index i", "DROP INDEX"),
        ("truncate audit_log", "TRUNCATE"),
        (
            "alter table orders drop column legacy_code",
            "ALTER TABLE … DROP",
        ),
    ] {
        assert_eq!(title(sql, pg).as_deref(), Some(expected), "{sql}");
    }
    let unnamed = Danger::Drop {
        object: String::new(),
        name: None,
    };
    assert_eq!(unnamed.title(), "DROP");
    let unnamed = Danger::AlterDrop {
        object: String::new(),
        name: None,
        dropped: "COLUMN".into(),
    };
    assert_eq!(unnamed.title(), "ALTER … DROP");
}

#[test]
fn transaction_effects() {
    let effect = |sql, kind| classify(sql, kind).transaction;
    for kind in [DbKind::Postgres, DbKind::MySql, DbKind::Sqlite] {
        assert_eq!(effect("begin", kind), TxEffect::Begins, "{kind:?}");
        assert_eq!(effect("commit", kind), TxEffect::Ends, "{kind:?}");
        assert_eq!(effect("rollback", kind), TxEffect::Ends, "{kind:?}");
        assert_eq!(effect("savepoint a", kind), TxEffect::Savepoint, "{kind:?}");
        assert_eq!(effect("rollback to savepoint a", kind), TxEffect::Savepoint);
        assert_eq!(effect("select 1", kind), TxEffect::Other, "{kind:?}");
    }
    let pg = DbKind::Postgres;
    assert_eq!(effect("vacuum", pg), TxEffect::NoTransaction);
    assert_eq!(
        effect("create index concurrently i on t (a)", pg),
        TxEffect::NoTransaction
    );
    assert_eq!(effect("create database x", pg), TxEffect::NoTransaction);
    assert_eq!(effect("create index i on t (a)", pg), TxEffect::Other);
    assert_eq!(effect("create table t (a int)", pg), TxEffect::Other);
    assert_eq!(
        effect("set transaction read only", pg),
        TxEffect::SetsNextTransaction
    );
    let my = DbKind::MySql;
    assert_eq!(
        effect("create table t (a int)", my),
        TxEffect::ImplicitCommit
    );
    assert_eq!(
        effect("create temporary table t (a int)", my),
        TxEffect::Other
    );
    assert_eq!(effect("set autocommit = 1", my), TxEffect::ImplicitCommit);
    assert_eq!(effect("set autocommit = 0", my), TxEffect::Other);
    assert_eq!(effect("lock tables t write", my), TxEffect::ImplicitCommit);
    let lite = DbKind::Sqlite;
    assert_eq!(effect("vacuum", lite), TxEffect::NoTransaction);
    assert_eq!(
        effect("pragma journal_mode = wal", lite),
        TxEffect::NoTransaction
    );
    assert_eq!(effect("create table t (a int)", lite), TxEffect::Other);
    let ms = DbKind::SqlServer;
    for (sql, expected) in [
        ("begin tran", TxEffect::Begins),
        ("BEGIN TRANSACTION", TxEffect::Begins),
        ("begin distributed tran", TxEffect::Begins),
        ("begin", TxEffect::Other),
        (
            "begin try select 1 end try begin catch end catch",
            TxEffect::Other,
        ),
        ("commit", TxEffect::Ends),
        ("commit transaction", TxEffect::Ends),
        ("rollback", TxEffect::Ends),
        ("rollback tran", TxEffect::Ends),
        ("save tran s1", TxEffect::Savepoint),
        ("end", TxEffect::Other),
        ("create database x", TxEffect::NoTransaction),
        ("alter database x set single_user", TxEffect::NoTransaction),
        ("backup database x to disk = 'x'", TxEffect::NoTransaction),
        (
            "restore database x from disk = 'x'",
            TxEffect::NoTransaction,
        ),
        ("reconfigure", TxEffect::NoTransaction),
        ("create table t (a int)", TxEffect::Other),
        ("select 1", TxEffect::Other),
        ("select 1 begin tran", TxEffect::Begins),
    ] {
        assert_eq!(effect(sql, ms), expected, "{sql}");
    }
}

#[test]
fn the_verb_names_what_would_run() {
    let verb = |sql, kind| classify(sql, kind).verb;
    assert_eq!(
        verb("  -- note\n Update t set a = 1", DbKind::Postgres),
        "UPDATE"
    );
    assert_eq!(verb("/*!40101 SET NAMES utf8 */", DbKind::MySql), "SET");
    assert_eq!(
        verb(
            "with x as (delete from t returning *) select * from x",
            DbKind::Postgres
        ),
        "DELETE"
    );
    assert_eq!(
        verb("with x as (select 1) select * from x", DbKind::Postgres),
        "SELECT"
    );
    assert_eq!(
        verb(
            "set statement max_statement_time=1 for insert into t values (1)",
            DbKind::MySql
        ),
        "INSERT"
    );
    assert_eq!(verb("((select 1))", DbKind::Sqlite), "SELECT");
    assert_eq!(verb("", DbKind::Sqlite), "");
    assert_eq!(
        verb("select 1; insert into t values (1)", DbKind::Sqlite),
        "INSERT"
    );
    let ms = DbKind::SqlServer;
    assert_eq!(verb("select 1 delete from t", ms), "DELETE");
    assert_eq!(
        verb("if exists (select 1 from t) delete from t where a = 1", ms),
        "DELETE"
    );
    assert_eq!(verb("begin tran", ms), "BEGIN");
    assert_eq!(verb("with x as (select 1 a) select * from x", ms), "SELECT");
    assert_eq!(
        verb("create procedure p as begin delete from t end", ms),
        "CREATE"
    );
}

/// Case and comments between words change nothing.
#[test]
fn case_and_comments_between_words_change_nothing() {
    let groups: [(DbKind, &[&[&str]]); 4] = [
        (
            DbKind::Postgres,
            &[
                &POSTGRES_READS,
                &POSTGRES_TURNS_OFF,
                &POSTGRES_NOT_READS,
                &POSTGRES_DANGER,
                &POSTGRES_TRANSACTIONS,
            ],
        ),
        (
            DbKind::MySql,
            &[
                &MYSQL_READS,
                &MYSQL_TURNS_OFF,
                &MYSQL_NOT_READS,
                &MYSQL_DANGER,
                &MYSQL_TRANSACTIONS,
            ],
        ),
        (
            DbKind::Sqlite,
            &[&SQLITE_READS, &SQLITE_NOT_READS, &SQLITE_DANGER],
        ),
        (
            DbKind::SqlServer,
            &[
                &SQLSERVER_READS,
                &SQLSERVER_NOT_READS,
                &SQLSERVER_DANGER,
                &SQLSERVER_TRANSACTIONS,
            ],
        ),
    ];
    for (kind, lists) in groups {
        for sql in lists.iter().flat_map(|list| list.iter()) {
            let variant = shuffled(sql, kind);
            let (a, b) = (classify(sql, kind), classify(&variant, kind));
            assert_eq!(a.read, b.read, "{kind:?}: {sql} / {variant}");
            assert_eq!(a.transaction, b.transaction, "{kind:?}: {sql} / {variant}");
            assert_eq!(
                a.danger.as_ref().map(std::mem::discriminant),
                b.danger.as_ref().map(std::mem::discriminant),
                "{kind:?}: {sql} / {variant}"
            );
            assert_eq!(a.verb, b.verb, "{kind:?}: {sql} / {variant}");
        }
    }
}

/// Words in swapped case, a block comment between every two tokens. MySQL executable comments
/// are kept as they are: the server reads what is inside them.
fn shuffled(sql: &str, kind: DbKind) -> String {
    let mut out = String::new();
    for token in tokenize(sql, kind) {
        let text = &sql[token.range.clone()];
        match token.kind {
            TokenKind::Word => out.extend(text.chars().map(|c| {
                if c.is_ascii_lowercase() {
                    c.to_ascii_uppercase()
                } else {
                    c.to_ascii_lowercase()
                }
            })),
            TokenKind::Whitespace => {}
            _ => out.push_str(text),
        }
        if token.kind != TokenKind::Whitespace {
            out.push_str(" /* c */ ");
        }
    }
    out
}

fn dialect(path: &Path) -> DbKind {
    match path
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
    {
        Some("postgres") => DbKind::Postgres,
        Some("mysql") => DbKind::MySql,
        Some("sqlite") => DbKind::Sqlite,
        Some("sqlserver") => DbKind::SqlServer,
        other => panic!("no dialect for folder {other:?}"),
    }
}

/// Half-written SQL: every prefix of every sample and every case classifies without failing, and so
/// does each statement the samples split into.
#[test]
fn every_prefix_classifies() {
    insta::glob!("cases/**/*.sql", |path| {
        let text = std::fs::read_to_string(path).unwrap();
        let kind = dialect(path);
        for statement in split(&text, kind) {
            classify(statement.text(&text), kind);
            select_shape(statement.text(&text), kind);
        }
        for end in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
            classify(&text[..end], kind);
            select_shape(&text[..end], kind);
        }
    });
    let cases = [
        &POSTGRES_TURNS_OFF[..],
        &POSTGRES_DANGER,
        &MYSQL_TURNS_OFF,
        &MYSQL_DANGER,
        &SQLITE_DANGER,
        &SQLSERVER_NOT_READS,
        &SQLSERVER_DANGER,
    ]
    .concat();
    for sql in cases {
        for kind in KINDS {
            for end in (0..=sql.len()).filter(|&i| sql.is_char_boundary(i)) {
                classify(&sql[..end], kind);
                select_shape(&sql[..end], kind);
            }
        }
    }
}

/// The shortest of three runs.
fn fastest(run: impl Fn()) -> Duration {
    (0..3)
        .map(|_| {
            let start = Instant::now();
            run();
            start.elapsed()
        })
        .min()
        .unwrap_or_default()
}

/// Above this, a statement four times as large took more than linear time.
const MAX_GROWTH: f64 = 10.0;

/// How much longer a statement four times as large takes: about 4 when the time grows with the
/// size, about 16 when it grows with its square. Timed against a floor so a machine under load
/// does not turn a few milliseconds into a ratio, and measured again when above `MAX_GROWTH`:
/// load can slow one run, but not make quadratic work look linear.
fn growth(make: impl Fn(usize) -> String, run: impl Fn(&str)) -> f64 {
    let (small, large) = (make(2_000), make(8_000));
    let floor = Duration::from_millis(5);
    let mut best = f64::MAX;
    for _ in 0..3 {
        let small_time = fastest(|| run(&small)).max(floor);
        let large_time = fastest(|| run(&large));
        best = best.min(large_time.as_secs_f64() / small_time.as_secs_f64());
        if best < MAX_GROWTH {
            break;
        }
    }
    best
}

type Maker = fn(usize) -> String;

fn in_list(n: usize) -> String {
    let numbers: Vec<String> = (0..n).map(|n| n.to_string()).collect();
    format!("select * from t where id in ({})", numbers.join(", "))
}

fn parentheses(n: usize) -> String {
    format!("{}select 1{}", "(".repeat(n), ")".repeat(n))
}

fn open_parentheses(n: usize) -> String {
    "(".repeat(n)
}

fn ctes(n: usize) -> String {
    let ctes: Vec<String> = (0..n).map(|n| format!("c{n} as (select {n})")).collect();
    format!("with {} select 1", ctes.join(", "))
}

fn nested_ctes(n: usize) -> String {
    format!(
        "{}select 1{}",
        "with x as (".repeat(n),
        ") select 1".repeat(n)
    )
}

/// Large and deeply nested statements take time in proportion to their size.
#[test]
fn large_statements_stay_linear() {
    let makers: [(&str, Maker); 5] = [
        ("in list", in_list),
        ("parentheses", parentheses),
        ("open parentheses", open_parentheses),
        ("ctes", ctes),
        ("nested ctes", nested_ctes),
    ];
    for kind in KINDS {
        for (name, make) in makers {
            let ratio = growth(make, |sql| {
                classify(sql, kind);
            });
            assert!(
                ratio < MAX_GROWTH,
                "classify, {name}, {kind:?}: {ratio:.1}x"
            );
            let ratio = growth(make, |sql| {
                select_shape(sql, kind);
            });
            assert!(
                ratio < MAX_GROWTH,
                "select_shape, {name}, {kind:?}: {ratio:.1}x"
            );
        }
    }
    assert_eq!(
        classify(&nested_ctes(100), DbKind::Postgres).read,
        ReadCheck::NotARead
    );
    assert_eq!(
        classify(&ctes(100), DbKind::Postgres).read,
        ReadCheck::Reads
    );
}

fn shape(sql: &str, kind: DbKind) -> String {
    let shape = select_shape(sql, kind);
    let mut flags = Vec::new();
    if shape.select {
        flags.push("select");
    }
    if shape.set_operation {
        flags.push("set operation");
    }
    if shape.nested_set_operation {
        flags.push("nested set operation");
    }
    if shape.ctes {
        flags.push("ctes");
    }
    if shape.derived_tables {
        flags.push("derived tables");
    }
    let relations: Vec<String> = shape
        .relations
        .iter()
        .map(|relation| match &relation.namespace {
            Some(namespace) => format!("{namespace}.{}", relation.name),
            None => relation.name.clone(),
        })
        .collect();
    format!("{} · {}", flags.join(", "), relations.join(" "))
}

#[test]
fn select_shapes() {
    let cases = [
        "select * from orders",
        "select o.id, c.email from orders o join customers c on c.id = o.customer_id",
        "with c as (select * from t) select * from c",
        "select * from (select * from t) s",
        "select * from t, (select 1) x",
        "select * from a join b on a.id = b.id, (select 1) x",
        "select * from t join lateral (select 1) x on true",
        "select id from t union all select id from u",
        "select * from (select id from t union select id from u) s",
        "(select 1) union (select 2)",
        "((select * from t))",
        "select * from t where id in (select id from u union select id from v)",
        "select * from t where exists (with x as (select 1) select * from x)",
        "update t set a = 1",
        "select extract(year from at) from t",
        "select * from t order by (select 1)",
        "select * from unnest(array[1, 2]) u",
        "values (1)",
        "with x as (delete from t returning *) select * from x",
        "select * from t1 straight_join (select 1) x",
        "select",
        "",
    ];
    let mut out = String::new();
    for sql in cases {
        writeln!(out, "{sql}\n  {}", shape(sql, DbKind::Postgres)).unwrap();
    }
    insta::assert_snapshot!(out);
}

#[test]
fn class_of_nothing() {
    for kind in KINDS {
        assert_eq!(
            classify("  /* nothing */ ", kind),
            Class {
                verb: String::new(),
                danger: None,
                read: ReadCheck::Reads,
                transaction: TxEffect::Other,
            }
        );
    }
}

fn assert_plain(cases: &[&str], kind: DbKind, plain: bool) {
    for sql in cases {
        assert_eq!(only_plain_reads(sql, kind), plain, "{kind:?}: {sql}");
    }
}

#[test]
fn plain_reads_leave_the_session_as_it_was() {
    let everywhere = [
        "",
        "-- a note",
        "select 1",
        "SELECT id, status FROM orders WHERE id > 10 ORDER BY id",
        "with x as (select 1 as a) select a from x",
        "select 1; select 2",
    ];
    for kind in KINDS {
        assert_plain(&everywhere, kind, true);
        assert_plain(
            &[
                "insert into t values (1)",
                "update t set a = 1 where id = 1",
                "delete from t where id = 1",
                "create table t (a int)",
                "begin",
                "commit",
                "select 1; insert into t values (1)",
                "drop table t",
            ],
            kind,
            false,
        );
    }
    assert_plain(
        &[
            "show search_path",
            "explain select 1",
            "explain (costs off) select 1",
            "values (1), (2)",
            "table orders",
            "select now()",
            "select * from orders for update",
        ],
        DbKind::Postgres,
        true,
    );
    assert_plain(
        &[
            "set search_path to app",
            "SET LOCAL statement_timeout = 0",
            "reset all",
            "discard all",
            "select set_config('search_path', 'app', false)",
            "select * into orders_copy from orders",
            "declare c cursor for select 1",
            "fetch next from c",
            "with d as (delete from t returning *) select * from d",
            "explain analyze delete from t",
            "prepare p as select 1",
            "listen jobs",
            "call refresh()",
            "do $$ begin end $$",
            "lock table t",
            "create temp table t (a int)",
            "select 1; set search_path to app",
        ],
        DbKind::Postgres,
        false,
    );
    assert_plain(
        &[
            "show tables",
            "describe orders",
            "desc orders",
            "explain select 1",
            "/*!40101 select 1 */",
            "select @x",
            "SET STATEMENT max_statement_time = 1 FOR select 1",
        ],
        DbKind::MySql,
        true,
    );
    assert_plain(
        &[
            "use app",
            "set @x = 1",
            "set names utf8mb4",
            "/*!40101 SET NAMES utf8 */",
            "select @x := 1",
            "select 1 into @x",
            "select * from t into outfile '/tmp/x'",
            "call refresh()",
            "create temporary table t (a int)",
            "lock tables t read",
            "handler t open",
        ],
        DbKind::MySql,
        false,
    );
    assert_plain(
        &["explain query plan select 1", "values (1)"],
        DbKind::Sqlite,
        true,
    );
    assert_plain(
        &[
            "pragma foreign_keys = on",
            "pragma table_info(t)",
            "attach database 'x.db' as x",
            "detach x",
            "create temp table t (a int)",
        ],
        DbKind::Sqlite,
        false,
    );
    assert_plain(
        &[
            "select 1 select 2",
            "with x as (select 1 as a) select a from x",
            "select top 10 * from orders",
        ],
        DbKind::SqlServer,
        true,
    );
    assert_plain(
        &[
            "use app",
            "set nocount on",
            "declare @x int",
            "select 1 set nocount on",
            "select 1 use app",
            "select * into #t from orders",
            "create table #t (a int)",
            "exec sp_who",
            "select 1; exec refresh",
            "begin tran",
        ],
        DbKind::SqlServer,
        false,
    );
}

#[test]
fn false_origins_by_dialect() {
    let of = |operator: &str| {
        Some(FalseOrigin::SetOperation {
            operator: operator.to_owned(),
        })
    };
    let cte = "with c as (select id from t) select id from c";
    let derived = "select id from (select id from t) d";
    let nested = "select id from (select id from t except select id from u) d";
    for dialect in Dialect::ALL {
        let kind = dialect.kind();
        let origin = |sql: &str| false_origin(&select_shape(sql, kind), sql, dialect);
        assert_eq!(origin("select id from t"), None, "{dialect:?}");
        assert_eq!(
            origin("select id from t where s = 'union'"),
            None,
            "{dialect:?}"
        );
        assert_eq!(
            origin("select id from t /* except */ Intersect select id from u"),
            of("INTERSECT"),
            "{dialect:?}"
        );
        let maria = dialect == Dialect::MariaDb;
        assert_eq!(
            origin(cte),
            maria.then_some(FalseOrigin::Cte),
            "{dialect:?}"
        );
        assert_eq!(
            origin(derived),
            maria.then_some(FalseOrigin::DerivedTable),
            "{dialect:?}"
        );
        let inside = match dialect {
            Dialect::Sqlite => of("EXCEPT"),
            Dialect::MariaDb => Some(FalseOrigin::DerivedTable),
            _ => None,
        };
        assert_eq!(origin(nested), inside, "{dialect:?}");
    }
}
