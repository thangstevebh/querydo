//! [`Session::check`]: the server reads a statement without running it. Statements in each
//! database's own syntax, errors with their place, names the server does not have, and writes that
//! change nothing, on a session and on a read-only one.

use std::time::{Duration, Instant};

use qd_core::{Checked, Row, Unchecked};

use super::{Target, connect, select_count};
use crate::{Session, read_rows};

/// The table the statements name. Made by [`Checks::setup`] with three rows, dropped after.
pub const TABLE: &str = "qd_check_t";

/// What one database's checks are.
pub struct Checks {
    /// Leaves [`TABLE`] with `id` and `amount` columns and three rows, and no `qd_check_new`.
    pub setup: Vec<String>,
    pub teardown: Vec<String>,
    /// Each statement and what its check gives.
    pub cases: Vec<(String, Expect)>,
    /// Statements that would write rows or change objects, with what their check gives: once
    /// checked, [`Checks::state`] reads the same.
    pub writes: Vec<(String, Expect)>,
    /// Queries whose rows show the table's rows and the catalog around it.
    pub state: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expect {
    Fine,
    /// An error that is not about a missing name, at this character (from 1), or with no place.
    Error(Option<u32>),
    /// An error about a name the server does not have.
    Missing,
    Unchecked(Unchecked),
}

impl Expect {
    fn assert(&self, sql: &str, checked: &Checked) {
        let met = match (self, checked) {
            (Self::Fine, Checked::Fine) => true,
            (
                Self::Error(at),
                Checked::Problem {
                    error,
                    missing_name: false,
                },
            ) => {
                assert_eq!(error.position, *at, "the place of {error:?} in {sql}");
                assert!(error.code.is_some(), "no code in {error:?}");
                true
            }
            (
                Self::Missing,
                Checked::Problem {
                    missing_name: true, ..
                },
            ) => true,
            (Self::Unchecked(wanted), Checked::Unchecked(got)) => wanted == got,
            _ => false,
        };
        assert!(met, "{sql}\nexpected {self:?}, got {checked:?}");
    }
}

/// Each statement gets what [`Checks::cases`] says and the session runs the next statement; the
/// writes change nothing, on a session and on a read-only one where the driver opens one.
pub async fn check_reads_without_running(target: &dyn Target) {
    let mut session = connect(target).await;
    let Some(checks) = target.checks(session.server()) else {
        session.close().await.expect("close");
        return;
    };
    let product = session.server().product.clone();
    run_all(session.as_mut(), &checks.setup).await;
    let before = state(session.as_mut(), &checks).await;
    let mut slowest = Duration::ZERO;
    for (sql, expect) in checks.cases.iter().chain(&checks.writes) {
        slowest = slowest.max(check(session.as_mut(), sql, expect).await);
        assert_eq!(
            select_count(session.as_mut(), target, 1).await,
            1,
            "the session after checking {sql}"
        );
    }
    assert_eq!(
        state(session.as_mut(), &checks).await,
        before,
        "a check changed something"
    );

    // A server may refuse a write on a read-only session as it reads it (MySQL 1792), so only
    // the call and what it leaves are checked here.
    let mut config = target.config();
    config.read_only = true;
    let secret = target.secret();
    if let Ok(mut read_only) = target.driver().connect(&config, secret.as_ref()).await {
        for (sql, _) in &checks.writes {
            read_only
                .check(sql)
                .await
                .unwrap_or_else(|error| panic!("check {sql} on a read-only session: {error}"));
        }
        read_only.close().await.expect("close");
        assert_eq!(
            state(session.as_mut(), &checks).await,
            before,
            "a check on a read-only session changed something"
        );
    }
    eprintln!(
        "{product}: {} checks, the slowest took {slowest:?}",
        checks.cases.len() + checks.writes.len()
    );
    run_all(session.as_mut(), &checks.teardown).await;
    session.close().await.expect("close");
}

async fn check(session: &mut dyn Session, sql: &str, expect: &Expect) -> Duration {
    let started = Instant::now();
    let checked = session
        .check(sql)
        .await
        .unwrap_or_else(|error| panic!("check {sql}: {error}"));
    let took = started.elapsed();
    expect.assert(sql, &checked);
    took
}

async fn state(session: &mut dyn Session, checks: &Checks) -> Vec<Vec<Row>> {
    let mut rows = Vec::new();
    for sql in &checks.state {
        let read = read_rows(session, sql).await;
        rows.push(read.unwrap_or_else(|error| panic!("{error}\n{sql}")));
    }
    rows
}

async fn run_all(session: &mut dyn Session, statements: &[String]) {
    for sql in statements {
        read_rows(session, sql)
            .await
            .unwrap_or_else(|error| panic!("{error}\n{sql}"));
    }
}

/// `(statement, expect)` pairs from string slices.
pub fn pairs(list: &[(&str, Expect)]) -> Vec<(String, Expect)> {
    list.iter()
        .map(|(sql, expect)| ((*sql).to_owned(), expect.clone()))
        .collect()
}
