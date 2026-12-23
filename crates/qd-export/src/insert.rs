use std::io::{self, BufWriter, Write};
use std::num::NonZeroUsize;

use qd_core::{AutoKind, Column, ColumnInfo, DbKind, Row, Value};
use qd_engine::RowSink;
use qd_sql::{
    INSERT_BYTES, INSERT_ROWS, InsertTarget, dump_head, identity_insert, move_sequence,
    push_dump_value, rows_per_insert,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertOptions {
    pub kind: DbKind,
    pub schema: Option<String>,
    pub table: String,
    /// The columns of that table, when the shell knows it: the file then leaves out what the
    /// database computes, and keeps the numbers it hands out. `None` writes every column.
    pub table_columns: Option<Vec<ColumnInfo>>,
    /// The table's name for each column of the result; empty when the result's names are the
    /// table's.
    pub names: Vec<String>,
    /// Rows in one `INSERT` at most, fewer where the server takes fewer. `None`: as many as it
    /// takes.
    pub rows: Option<NonZeroUsize>,
    /// A comment that opens the file, kept to one line.
    pub heading: Option<String>,
}

impl InsertOptions {
    pub fn new(kind: DbKind, schema: Option<String>, table: String) -> Self {
        Self {
            kind,
            schema,
            table,
            table_columns: None,
            names: Vec::new(),
            rows: None,
            heading: None,
        }
    }

    /// What the file will hold of a result with `columns`, for the shell to say beforehand. Fails
    /// with `InvalidInput` when no `INSERT` can be written: a column without a name, a name twice,
    /// or nothing but computed columns.
    pub fn plan(&self, columns: &[Column]) -> io::Result<InsertPlan> {
        let mut plan = InsertPlan::default();
        for (index, column) in columns.iter().enumerate() {
            let name = self.names.get(index).unwrap_or(&column.name);
            if name.is_empty() {
                return Err(invalid(format!(
                    "column {} of the result has no name to insert into",
                    index + 1
                )));
            }
            let known = self.known(name);
            if known.is_some_and(|known| known.is_computed(self.kind)) {
                plan.computed.push(name.clone());
                continue;
            }
            // SQL Server compares names by the collation of the database, so it has the last word.
            let twice = |taken: &InsertColumn| match self.kind {
                DbKind::SqlServer => taken.name == *name,
                _ => self.same(&taken.name, name),
            };
            if plan.columns.iter().any(twice) {
                return Err(invalid(format!(
                    "two columns of the result are named {name}, and an INSERT takes each once"
                )));
            }
            plan.columns.push(InsertColumn {
                index,
                name: name.clone(),
                auto: known.and_then(|known| known.auto),
            });
        }
        if plan.columns.is_empty() {
            return Err(invalid(
                "the result has no column an INSERT can write".to_owned(),
            ));
        }
        Ok(plan)
    }

    /// The columns of a known table the file leaves out, as the database computes them.
    pub fn computed(&self) -> Vec<&str> {
        self.table_columns
            .iter()
            .flatten()
            .filter(|column| column.is_computed(self.kind))
            .map(|column| column.name.as_str())
            .collect()
    }

    fn known(&self, name: &str) -> Option<&ColumnInfo> {
        let columns = self.table_columns.as_deref()?;
        let exact = columns.iter().find(|column| column.name == name);
        exact.or_else(|| columns.iter().find(|column| self.same(&column.name, name)))
    }

    fn same(&self, a: &str, b: &str) -> bool {
        a == b || (self.kind != DbKind::Postgres && a.eq_ignore_ascii_case(b))
    }
}

/// What the file does to keep the numbers of a column the database hands out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepsNumbers {
    /// Nothing more: the database goes on from the largest.
    Plain,
    /// Ends by moving the column's sequence past the largest.
    MovesSequence,
    /// The same, and the `INSERT` says `OVERRIDING SYSTEM VALUE`.
    Overrides,
    /// Turns `IDENTITY_INSERT` on around the statements.
    IdentityInsert,
}

impl KeepsNumbers {
    pub fn of(auto: AutoKind, kind: DbKind) -> Self {
        match (kind, auto) {
            (DbKind::Postgres, AutoKind::Identity { always: true }) => Self::Overrides,
            (DbKind::Postgres, _) => Self::MovesSequence,
            (DbKind::SqlServer, _) => Self::IdentityInsert,
            (DbKind::MySql | DbKind::Sqlite, _) => Self::Plain,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InsertPlan {
    /// The columns written, in order.
    pub columns: Vec<InsertColumn>,
    /// The names of those left out, which the database computes.
    pub computed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertColumn {
    /// In the result.
    pub index: usize,
    pub name: String,
    /// How the database hands out the column's numbers, which the file keeps.
    pub auto: Option<AutoKind>,
}

impl InsertPlan {
    /// PostgreSQL takes values for a `GENERATED ALWAYS AS IDENTITY` column only with
    /// `OVERRIDING SYSTEM VALUE`.
    pub fn overrides(&self) -> bool {
        let always = Some(AutoKind::Identity { always: true });
        self.columns.iter().any(|column| column.auto == always)
    }
}

/// Writes `INSERT` statements for one table. The shell runs them with whatever transaction it
/// likes: there is no `BEGIN`, no `COMMIT`. The last line counts the rows, so a file without it was
/// cut short.
pub struct InsertSink<W: Write> {
    out: BufWriter<W>,
    options: InsertOptions,
    target: InsertTarget,
    columns: Vec<InsertColumn>,
    /// The server's type of each of `columns`.
    types: Vec<String>,
    head: String,
    /// Rows one statement takes.
    most: usize,
    total: u64,
    statement: Size,
    /// Since the last `GO`.
    batch: Size,
    keeps_zero: bool,
    scratch: String,
}

#[derive(Default)]
struct Size {
    rows: usize,
    bytes: usize,
}

impl Size {
    fn add(&mut self, bytes: usize) {
        self.rows += 1;
        self.bytes += bytes;
    }
}

impl<W: Write> InsertSink<W> {
    pub fn new(writer: W, options: InsertOptions) -> Self {
        Self {
            out: BufWriter::with_capacity(64 << 10, writer),
            target: InsertTarget {
                schema: options.schema.clone(),
                table: options.table.clone(),
                columns: Vec::new(),
            },
            options,
            columns: Vec::new(),
            types: Vec::new(),
            head: String::new(),
            most: 1,
            total: 0,
            statement: Size::default(),
            batch: Size::default(),
            keeps_zero: false,
            scratch: String::new(),
        }
    }

    fn is_sqlserver(&self) -> bool {
        self.options.kind == DbKind::SqlServer
    }

    fn has_identity(&self) -> bool {
        self.columns
            .iter()
            .any(|column| matches!(column.auto, Some(AutoKind::Identity { .. })))
    }

    fn row(&mut self, row: &Row) -> io::Result<()> {
        if !self.keeps_zero && self.hands_out_for_zero(row) {
            self.end_statement()?;
            self.out.write_all(
                b"SET @qd_sql_mode = @@sql_mode;\n\
                  SET sql_mode = concat(@@sql_mode, ',NO_AUTO_VALUE_ON_ZERO');\n",
            )?;
            self.keeps_zero = true;
        }
        self.scratch.clear();
        self.scratch.push('(');
        for (column, type_name) in self.columns.iter().zip(&self.types) {
            if self.scratch.len() > 1 {
                self.scratch.push_str(", ");
            }
            let value = row.get(column.index).unwrap_or(&Value::Null);
            push_dump_value(&mut self.scratch, value, type_name, self.options.kind);
        }
        self.scratch.push(')');

        let bytes = self.scratch.len() + 4;
        if self.statement.rows == self.most || self.statement.bytes + bytes > INSERT_BYTES {
            self.end_statement()?;
        }
        if self.statement.rows > 0 {
            self.out.write_all(b",\n  ")?;
        } else {
            self.out.write_all(self.head.as_bytes())?;
            self.out
                .write_all(if self.most == 1 { b" " } else { b"\n  " })?;
        }
        self.out.write_all(self.scratch.as_bytes())?;
        self.statement.add(bytes);
        self.batch.add(bytes);
        self.total += 1;
        Ok(())
    }

    /// MySQL and MariaDB give a 0 in an `AUTO_INCREMENT` column the next number instead.
    fn hands_out_for_zero(&self, row: &Row) -> bool {
        self.options.kind == DbKind::MySql
            && self.columns.iter().any(|column| {
                column.auto == Some(AutoKind::AutoIncrement)
                    && matches!(row.get(column.index), Some(Value::Int(0) | Value::UInt(0)))
            })
    }

    fn end_statement(&mut self) -> io::Result<()> {
        if self.statement.rows == 0 {
            return Ok(());
        }
        self.statement = Size::default();
        self.out.write_all(b";\n")?;
        // `sqlcmd` and SSMS send everything up to a `GO` at once.
        let full = self.options.rows.is_none()
            || self.batch.rows >= INSERT_ROWS
            || self.batch.bytes >= INSERT_BYTES;
        if full { self.go() } else { Ok(()) }
    }

    fn go(&mut self) -> io::Result<()> {
        self.batch = Size::default();
        if self.is_sqlserver() {
            self.out.write_all(b"GO\n")?;
        }
        Ok(())
    }
}

impl<W: Write + Send> RowSink for InsertSink<W> {
    fn begin(&mut self, columns: &[Column]) -> io::Result<()> {
        let plan = self.options.plan(columns)?;
        let kind = self.options.kind;
        let overrides = kind == DbKind::Postgres && plan.overrides();
        self.target.columns = plan.columns.iter().map(|c| c.name.clone()).collect();
        self.types = plan
            .columns
            .iter()
            .map(|column| columns[column.index].type_name.clone())
            .collect();
        self.head = dump_head(&self.target, overrides, kind);
        self.most = rows_per_insert(kind, plan.columns.len());
        if let Some(rows) = self.options.rows {
            self.most = self.most.min(rows.get());
        }
        self.columns = plan.columns;
        if let Some(heading) = &self.options.heading {
            let line: String = heading
                .chars()
                .map(|c| if is_line_break(c) { ' ' } else { c })
                .collect();
            writeln!(self.out, "-- {line}")?;
        }
        if kind == DbKind::MySql {
            // `mysql` and `mariadb` read a file in the character set of the locale.
            self.out.write_all(b"SET NAMES utf8mb4;\n")?;
        }
        if self.is_sqlserver() && self.has_identity() {
            writeln!(self.out, "{};", identity_insert(&self.target, true))?;
            self.go()?;
        }
        Ok(())
    }

    fn rows(&mut self, rows: &[Row]) -> io::Result<()> {
        for row in rows {
            self.row(row)?;
        }
        // Once per batch, so a reader at the other end of a pipe sees rows as they arrive.
        self.out.flush()
    }

    fn finish(&mut self) -> io::Result<()> {
        self.end_statement()?;
        if self.batch.rows > 0 {
            self.go()?;
        }
        match self.options.kind {
            DbKind::SqlServer if self.has_identity() => {
                writeln!(self.out, "{};", identity_insert(&self.target, false))?;
                self.go()?;
            }
            DbKind::Postgres if self.total > 0 => {
                for column in &self.columns {
                    if let Some(AutoKind::Identity { .. } | AutoKind::Serial) = column.auto {
                        writeln!(self.out, "{};", move_sequence(&self.target, &column.name))?;
                    }
                }
            }
            DbKind::MySql if self.keeps_zero => {
                self.out.write_all(b"SET sql_mode = @qd_sql_mode;\n")?;
            }
            _ => {}
        }
        let rows = if self.total == 1 { "row" } else { "rows" };
        writeln!(self.out, "-- {} {rows}", thousands(self.total))?;
        self.out.flush()
    }
}

/// What a client or server may take as the end of a `--` comment.
fn is_line_break(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

fn thousands(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use qd_core::Generated;

    fn column(name: &str, type_name: &str) -> Column {
        Column {
            name: name.to_owned(),
            type_name: type_name.to_owned(),
            nullable: None,
            origin: None,
        }
    }

    fn columns(names: &[&str]) -> Vec<Column> {
        names.iter().map(|name| column(name, "text")).collect()
    }

    fn info(name: &str, type_name: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.to_owned(),
            type_name: type_name.to_owned(),
            nullable: true,
            default: None,
            comment: None,
            primary_key: false,
            length: None,
            precision: None,
            scale: None,
            auto: None,
            generated: None,
            collation: None,
        }
    }

    fn auto(name: &str, auto: AutoKind) -> ColumnInfo {
        ColumnInfo {
            auto: Some(auto),
            ..info(name, "bigint")
        }
    }

    fn computed(name: &str) -> ColumnInfo {
        ColumnInfo {
            generated: Some(Generated {
                expression: None,
                stored: true,
            }),
            ..info(name, "bigint")
        }
    }

    fn options(kind: DbKind) -> InsertOptions {
        InsertOptions::new(kind, None, "t".to_owned())
    }

    fn one_row(kind: DbKind) -> InsertOptions {
        InsertOptions {
            rows: NonZeroUsize::new(1),
            ..options(kind)
        }
    }

    fn known(kind: DbKind, table_columns: Vec<ColumnInfo>) -> InsertOptions {
        InsertOptions {
            table_columns: Some(table_columns),
            ..options(kind)
        }
    }

    fn numbers(range: std::ops::Range<i64>) -> Vec<Row> {
        range.map(|n| vec![Value::Int(n)]).collect()
    }

    fn write(options: InsertOptions, columns: &[Column], batches: &[Vec<Row>]) -> String {
        let mut out = Vec::new();
        {
            let mut sink = InsertSink::new(&mut out, options);
            sink.begin(columns).unwrap();
            for batch in batches {
                sink.rows(batch).unwrap();
            }
            sink.finish().unwrap();
        }
        String::from_utf8(out).unwrap()
    }

    fn rows_of_each(sql: &str) -> Vec<usize> {
        sql.split("INSERT INTO")
            .skip(1)
            .map(|statement| {
                let end = statement.find(";\n").expect("a whole statement");
                statement[..end].matches("\n  (").count()
            })
            .collect()
    }

    #[test]
    fn a_file() {
        let options = InsertOptions {
            schema: Some("public".to_owned()),
            table: "orders".to_owned(),
            heading: Some("public.orders of shop, 2026-12-06 10:00:00 +07:00".to_owned()),
            ..options(DbKind::Postgres)
        };
        let rows = vec![
            vec![Value::Int(1), Value::Text("it's".to_owned())],
            vec![Value::Int(2), Value::Null],
        ];
        assert_eq!(
            write(options, &columns(&["id", "status"]), &[rows]),
            "-- public.orders of shop, 2026-12-06 10:00:00 +07:00\n\
             INSERT INTO \"public\".\"orders\" (\"id\", \"status\") VALUES\n  \
             (1, 'it''s'),\n  (2, NULL);\n\
             -- 2 rows\n"
        );
    }

    #[test]
    fn no_rows() {
        let known = |kind| {
            let options = known(kind, vec![auto("id", AutoKind::Identity { always: true })]);
            write(options, &columns(&["id"]), &[])
        };
        assert_eq!(known(DbKind::Postgres), "-- 0 rows\n");
        assert_eq!(known(DbKind::MySql), "SET NAMES utf8mb4;\n-- 0 rows\n");
        assert_eq!(
            known(DbKind::SqlServer),
            "SET IDENTITY_INSERT [t] ON;\nGO\nSET IDENTITY_INSERT [t] OFF;\nGO\n-- 0 rows\n"
        );
    }

    #[test]
    fn one_row_per_statement() {
        assert_eq!(
            write(
                one_row(DbKind::MySql),
                &columns(&["n"]),
                &[numbers(0..1), numbers(1..2)]
            ),
            "SET NAMES utf8mb4;\n\
             INSERT INTO `t` (`n`) VALUES (0);\nINSERT INTO `t` (`n`) VALUES (1);\n-- 2 rows\n"
        );
    }

    #[test]
    fn a_statement_takes_as_many_rows_as_the_server() {
        let count = |kind, names: &[&str], batches: &[Vec<Row>]| {
            rows_of_each(&write(options(kind), &columns(names), batches))
        };
        // The batches of the server do not show in the file.
        let batches: Vec<Vec<Row>> = (0..25).map(|n| numbers(n * 100..(n + 1) * 100)).collect();
        for kind in DbKind::ALL {
            assert_eq!(count(kind, &["n"], &batches), [1000, 1000, 500], "{kind:?}");
        }
        assert_eq!(count(DbKind::Postgres, &["n"], &[numbers(0..1000)]), [1000]);
        let names: Vec<String> = (0..300).map(|n| format!("c{n}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let wide: Vec<Row> = (0..7).map(|_| vec![Value::Null; 300]).collect();
        assert_eq!(
            count(DbKind::SqlServer, &names, std::slice::from_ref(&wide)),
            [3, 3, 1]
        );
        assert_eq!(count(DbKind::Postgres, &names, &[wide]), [7]);
    }

    #[test]
    fn rows_asks_for_fewer_not_more() {
        let count = |rows, total| {
            let options = InsertOptions {
                rows: NonZeroUsize::new(rows),
                ..options(DbKind::Postgres)
            };
            rows_of_each(&write(options, &columns(&["n"]), &[numbers(0..total)]))
        };
        assert_eq!(count(3, 7), [3, 3, 1]);
        assert_eq!(count(5000, 1500), [1000, 500]);
    }

    #[test]
    fn a_statement_ends_before_4_mib() {
        let mib = |n: usize| vec![Value::Text("x".repeat(n << 20))];
        let rows = vec![mib(1), mib(1), mib(1), mib(1), mib(9), mib(1)];
        let sql = write(options(DbKind::Postgres), &columns(&["t"]), &[rows]);
        assert_eq!(rows_of_each(&sql), [3, 1, 1, 1]);
    }

    /// One batch per statement, or per 1,000 rows with a statement for each.
    #[test]
    fn sql_server_runs_in_batches() {
        let sql = write(
            options(DbKind::SqlServer),
            &columns(&["n"]),
            &[numbers(0..1500)],
        );
        let batches: Vec<&str> = sql.split("GO\n").collect();
        assert_eq!(batches.len(), 3);
        assert!(batches[0].starts_with("INSERT") && batches[0].ends_with(";\n"));
        assert!(batches[1].starts_with("INSERT") && batches[1].ends_with(";\n"));
        assert_eq!(batches[2], "-- 1,500 rows\n");

        let sql = write(
            one_row(DbKind::SqlServer),
            &columns(&["n"]),
            &[numbers(0..2000), numbers(2000..2001)],
        );
        let statements: Vec<usize> = sql
            .split("GO\n")
            .map(|batch| batch.matches("INSERT INTO").count())
            .collect();
        assert_eq!(statements, [1000, 1000, 1, 0]);

        let long = vec![vec![Value::Text("x".repeat(3 << 20))]; 3];
        let sql = write(one_row(DbKind::SqlServer), &columns(&["t"]), &[long]);
        assert_eq!(sql.matches("GO\n").count(), 2);

        for kind in [DbKind::Postgres, DbKind::MySql, DbKind::Sqlite] {
            let sql = write(options(kind), &columns(&["n"]), &[numbers(0..1500)]);
            assert!(!sql.contains("GO"), "{kind:?}");
        }
    }

    #[test]
    fn the_heading_stays_a_comment() {
        let heading = "a\nDROP TABLE t;\r\u{85}b\u{2028}c\u{2029}d\0e\tf";
        let options = InsertOptions {
            heading: Some(heading.to_owned()),
            ..options(DbKind::Postgres)
        };
        let sql = write(options, &columns(&["n"]), &[numbers(0..1)]);
        let first = sql.lines().next().unwrap();
        assert_eq!(first, "-- a DROP TABLE t;  b c d e f");
        assert!(sql.lines().nth(1).unwrap().starts_with("INSERT"));
    }

    #[test]
    fn computed_columns_are_left_out_of_a_known_table() {
        let table = vec![info("a", "int"), computed("b"), info("c", "int")];
        let options = known(DbKind::Postgres, table);
        let result = columns(&["c", "b", "a"]);
        let plan = options.plan(&result).unwrap();
        assert_eq!(plan.computed, ["b"]);
        assert_eq!(
            plan.columns
                .iter()
                .map(|column| (column.index, column.name.as_str()))
                .collect::<Vec<_>>(),
            [(0, "c"), (2, "a")]
        );
        let row = vec![Value::Int(3), Value::Int(2), Value::Int(1)];
        assert_eq!(
            write(options, &result, &[vec![row.clone()]]),
            "INSERT INTO \"t\" (\"c\", \"a\") VALUES\n  (3, 1);\n-- 1 row\n"
        );
        assert_eq!(
            write(self::options(DbKind::Postgres), &result, &[vec![row]]),
            "INSERT INTO \"t\" (\"c\", \"b\", \"a\") VALUES\n  (3, 2, 1);\n-- 1 row\n"
        );
    }

    #[test]
    fn a_rowversion_is_computed_on_sql_server_only() {
        let table = || vec![info("a", "int"), info("v", "timestamp")];
        let computed = |kind| {
            let plan = known(kind, table()).plan(&columns(&["a", "v"])).unwrap();
            plan.computed
        };
        assert_eq!(computed(DbKind::SqlServer), ["v"]);
        assert_eq!(computed(DbKind::MySql), [""; 0]);
        assert_eq!(computed(DbKind::Postgres), [""; 0]);
    }

    /// The type that shapes a value is its own column's, also behind one left out.
    #[test]
    fn a_column_left_out_does_not_shift_the_types() {
        let options = known(
            DbKind::SqlServer,
            vec![computed("a"), info("d", "datetime")],
        );
        let result = [column("a", "int"), column("d", "datetime")];
        let row = vec![
            Value::Int(1),
            Value::Timestamp("2024-01-02 10:00:00".to_owned()),
        ];
        let sql = write(options, &result, &[vec![row]]);
        assert!(sql.contains("(N'2024-01-02T10:00:00')"), "{sql}");
    }

    #[test]
    fn a_result_column_goes_by_the_name_of_the_table() {
        let options = InsertOptions {
            names: vec!["id".to_owned(), "total".to_owned()],
            ..known(
                DbKind::Postgres,
                vec![auto("id", AutoKind::Serial), computed("total")],
            )
        };
        let row = vec![Value::Int(1), Value::Int(2)];
        let sql = write(options, &columns(&["number", "sum"]), &[vec![row]]);
        assert!(sql.starts_with("INSERT INTO \"t\" (\"id\") VALUES\n  (1);\n"));
    }

    #[test]
    fn names_compare_as_the_server_compares_them() {
        let plan = |kind, result: &[&str]| {
            let table = vec![info("a", "int"), computed("Total")];
            known(kind, table).plan(&columns(result))
        };
        for kind in [DbKind::MySql, DbKind::Sqlite, DbKind::SqlServer] {
            assert_eq!(plan(kind, &["a", "TOTAL"]).unwrap().computed, ["TOTAL"]);
            assert_eq!(plan(kind, &["a", "A"]).is_err(), kind != DbKind::SqlServer);
            assert!(plan(kind, &["a", "a"]).is_err());
        }
        let postgres = plan(DbKind::Postgres, &["a", "A", "total"]).unwrap();
        assert_eq!(postgres.computed, [""; 0]);
        assert_eq!(postgres.columns.len(), 3);
    }

    #[test]
    fn a_result_no_insert_can_write() {
        let refused = |options: InsertOptions, result: &[&str]| {
            let error = options.plan(&columns(result)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            let mut out = Vec::new();
            let mut sink = InsertSink::new(&mut out, options);
            let begun = sink.begin(&columns(result)).unwrap_err();
            drop(sink);
            assert_eq!(begun.to_string(), error.to_string());
            assert!(out.is_empty());
            error.to_string()
        };
        assert_eq!(
            refused(options(DbKind::SqlServer), &["a", ""]),
            "column 2 of the result has no name to insert into"
        );
        assert_eq!(
            refused(options(DbKind::Postgres), &["id", "name", "id"]),
            "two columns of the result are named id, and an INSERT takes each once"
        );
        let nothing = "the result has no column an INSERT can write";
        assert_eq!(refused(options(DbKind::Postgres), &[]), nothing);
        assert_eq!(
            refused(known(DbKind::Sqlite, vec![computed("a")]), &["a"]),
            nothing
        );
    }

    #[test]
    fn postgres_takes_the_numbers_and_moves_the_sequence() {
        let table = |auto_kind| vec![auto("id", auto_kind), info("n", "int")];
        let sql = |auto_kind, names: &[&str]| {
            let row: Row = names.iter().map(|_| Value::Int(7)).collect();
            let options = known(DbKind::Postgres, table(auto_kind));
            write(options, &columns(names), &[vec![row]])
        };
        let setval = "SELECT setval(pg_get_serial_sequence('\"t\"', 'id'), greatest(max(\"id\"), \
                      1), coalesce(max(\"id\"), 0) > 0) FROM \"t\";\n-- 1 row\n";
        let always = AutoKind::Identity { always: true };
        let by_default = AutoKind::Identity { always: false };
        for (auto_kind, overriding) in [
            (always, true),
            (by_default, false),
            (AutoKind::Serial, false),
        ] {
            let sql = sql(auto_kind, &["id", "n"]);
            assert_eq!(
                sql.contains("(\"id\", \"n\") OVERRIDING SYSTEM VALUE VALUES\n"),
                overriding,
                "{sql}"
            );
            assert!(sql.ends_with(setval), "{sql}");
        }
        let without = sql(always, &["n"]);
        assert!(!without.contains("OVERRIDING") && !without.contains("setval"));
    }

    #[test]
    fn sql_server_turns_identity_insert_on_and_off() {
        let identity = AutoKind::Identity { always: false };
        let table = vec![auto("id", identity), info("n", "int")];
        let options = known(DbKind::SqlServer, table);
        let row = vec![Value::Int(7), Value::Int(8)];
        assert_eq!(
            write(options.clone(), &columns(&["id", "n"]), &[vec![row]]),
            "SET IDENTITY_INSERT [t] ON;\nGO\n\
             INSERT INTO [t] ([id], [n]) VALUES\n  (7, 8);\nGO\n\
             SET IDENTITY_INSERT [t] OFF;\nGO\n-- 1 row\n"
        );
        let without = write(options, &columns(&["n"]), &[numbers(0..1)]);
        assert!(!without.contains("IDENTITY"), "{without}");
    }

    #[test]
    fn mysql_keeps_a_zero_it_would_number() {
        let sql = |auto_kind, batches: &[Vec<Row>]| {
            let options = known(DbKind::MySql, vec![auto("id", auto_kind)]);
            write(options, &columns(&["id"]), batches)
        };
        let number = AutoKind::AutoIncrement;
        assert_eq!(
            sql(number, &[numbers(3..4), numbers(-1..2), numbers(0..1)]),
            "SET NAMES utf8mb4;\nINSERT INTO `t` (`id`) VALUES\n  (3),\n  (-1);\n\
             SET @qd_sql_mode = @@sql_mode;\n\
             SET sql_mode = concat(@@sql_mode, ',NO_AUTO_VALUE_ON_ZERO');\n\
             INSERT INTO `t` (`id`) VALUES\n  (0),\n  (1),\n  (0);\n\
             SET sql_mode = @qd_sql_mode;\n-- 5 rows\n"
        );
        let unsigned = sql(number, &[vec![vec![Value::UInt(0)]]]);
        assert!(unsigned.contains(";\nSET @qd_sql_mode"), "{unsigned}");
        assert!(!sql(number, &[numbers(1..5)]).contains("sql_mode"));
        let plain = write(options(DbKind::MySql), &columns(&["id"]), &[numbers(0..1)]);
        assert!(!plain.contains("sql_mode"));
    }

    #[test]
    fn a_short_row_is_filled_with_null() {
        let sql = write(
            options(DbKind::Sqlite),
            &columns(&["a", "b"]),
            &[vec![vec![Value::Int(1)]]],
        );
        assert!(sql.contains("(1, NULL)"), "{sql}");
    }

    #[test]
    fn the_last_line_counts() {
        for (number, text) in [
            (0, "0"),
            (999, "999"),
            (1_000, "1,000"),
            (1_204_331, "1,204,331"),
        ] {
            assert_eq!(thousands(number), text);
        }
    }

    /// Without the last line, a file cut short would read as a whole one.
    #[test]
    fn a_failed_write_has_no_last_line() {
        struct Full(Vec<u8>, usize);
        impl Write for Full {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if self.0.len() + buf.len() > self.1 {
                    return Err(io::ErrorKind::StorageFull.into());
                }
                self.0.extend_from_slice(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut sink = InsertSink::new(Full(Vec::new(), 100), options(DbKind::Postgres));
        sink.begin(&columns(&["n"])).unwrap();
        sink.rows(&numbers(0..2)).unwrap();
        let error = sink.rows(&numbers(0..1000)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        let (full, _) = sink.out.into_parts();
        let written = String::from_utf8(full.0).unwrap();
        assert!(written.starts_with("INSERT"), "{written}");
        assert!(!written.contains("--"), "{written}");
    }
}
