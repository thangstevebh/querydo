//! Matching the file's columns to the table's.

use qd_core::{ColumnInfo, DbKind};
use qd_import::{ColumnMap, MapError, is_binary, labels, name_choices, position_choices};

fn column(name: &str, type_name: &str) -> ColumnInfo {
    ColumnInfo {
        name: name.to_owned(),
        type_name: type_name.to_owned(),
        nullable: true,
        default: None,
        comment: None,
        primary_key: false,
        ..ColumnInfo::default()
    }
}

fn orders() -> Vec<ColumnInfo> {
    vec![
        column("id", "bigint"),
        column("customer_id", "integer"),
        column("status", "text"),
        column("amount", "numeric(12,2)"),
        column("created_at", "timestamp with time zone"),
        column("updated_at", "timestamp with time zone"),
    ]
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn by_name_whatever_the_case_and_the_order() {
    let header = names(&[
        "id",
        "customer_id",
        "status",
        "amount",
        "created_at",
        "note",
    ]);
    let map = ColumnMap::by_name(&header, &orders(), DbKind::Postgres).unwrap();
    assert_eq!(map.file_columns(), 6);
    assert_eq!(
        map.choices(),
        [
            Some("id"),
            Some("customer_id"),
            Some("status"),
            Some("amount"),
            Some("created_at"),
            None
        ]
    );
    assert_eq!(map.skipped(), ["note"]);
    assert_eq!(map.defaulted(), ["updated_at"]);
    let target = map.target(Some("public".to_owned()), "orders".to_owned());
    assert_eq!(target.schema.as_deref(), Some("public"));
    assert_eq!(target.table, "orders");
    assert_eq!(
        target.columns,
        ["id", "customer_id", "status", "amount", "created_at"]
    );
}

#[test]
fn by_name_ignores_case_and_keeps_the_file_order() {
    let header = names(&["AMOUNT", "Status", "ID"]);
    let map = ColumnMap::by_name(&header, &orders(), DbKind::Postgres).unwrap();
    assert_eq!(
        map.target(None, "orders".to_owned()).columns,
        ["amount", "status", "id"]
    );
}

#[test]
fn exact_case_first_when_names_differ_only_in_case() {
    let table = vec![column("Name", "text"), column("name", "text")];
    let map = ColumnMap::by_name(&names(&["name", "Name"]), &table, DbKind::Postgres).unwrap();
    assert_eq!(map.choices(), [Some("name"), Some("Name")]);
    // Neither is exact, and two differ only in case: skipped.
    let map = ColumnMap::by_name(&names(&["NAME", "name"]), &table, DbKind::Postgres).unwrap();
    assert_eq!(map.choices(), [None, Some("name")]);
}

#[test]
fn a_second_file_column_for_the_same_table_column_is_skipped() {
    let map =
        ColumnMap::by_name(&names(&["id", "ID", "status"]), &orders(), DbKind::Postgres).unwrap();
    assert_eq!(map.choices(), [Some("id"), None, Some("status")]);
    assert_eq!(map.skipped(), ["ID"]);
}

#[test]
fn nothing_matches() {
    let error = ColumnMap::by_name(&names(&["a", "b"]), &orders(), DbKind::Postgres).unwrap_err();
    assert_eq!(error, MapError::NoColumns);
    let error = ColumnMap::by_name(&[], &orders(), DbKind::Postgres).unwrap_err();
    assert_eq!(error, MapError::NoColumns);
    let error = ColumnMap::by_position(0, &orders(), DbKind::Postgres).unwrap_err();
    assert_eq!(error, MapError::NoColumns);
    let error = ColumnMap::by_position(3, &[], DbKind::Postgres).unwrap_err();
    assert_eq!(error, MapError::NoColumns);
}

#[test]
fn by_position_without_a_header() {
    let map = ColumnMap::by_position(3, &orders(), DbKind::Postgres).unwrap();
    assert_eq!(
        map.choices(),
        [Some("id"), Some("customer_id"), Some("status")]
    );
    assert_eq!(map.defaulted(), ["amount", "created_at", "updated_at"]);
    let table = vec![column("a", "int"), column("b", "int")];
    let map = ColumnMap::by_position(4, &table, DbKind::Postgres).unwrap();
    assert_eq!(map.choices(), [Some("a"), Some("b"), None, None]);
    assert_eq!(map.skipped(), ["Column 3", "Column 4"]);
    assert_eq!(labels(2), ["Column 1", "Column 2"]);
}

#[test]
fn chosen_by_the_user() {
    let map = ColumnMap::chosen(
        names(&["x", "y", "z"]),
        &[Some("status".to_owned()), None, Some("id".to_owned())],
        &orders(),
        DbKind::Postgres,
    )
    .unwrap();
    assert_eq!(
        map.target(None, "orders".to_owned()).columns,
        ["status", "id"]
    );
    assert_eq!(map.skipped(), ["y"]);
    let twice = ColumnMap::chosen(
        names(&["x", "y"]),
        &[Some("id".to_owned()), Some("id".to_owned())],
        &orders(),
        DbKind::Postgres,
    );
    assert_eq!(
        twice.unwrap_err(),
        MapError::Twice {
            column: "id".to_owned()
        }
    );
    let unknown = ColumnMap::chosen(
        names(&["x"]),
        &[Some("ID".to_owned())],
        &orders(),
        DbKind::Postgres,
    );
    assert_eq!(
        unknown.unwrap_err(),
        MapError::Unknown {
            column: "ID".to_owned()
        }
    );
}

#[test]
fn a_binary_column_is_refused_before_anything_runs() {
    let table = vec![column("id", "int"), column("photo", "bytea")];
    let error = ColumnMap::by_name(&names(&["id", "photo"]), &table, DbKind::Postgres).unwrap_err();
    assert_eq!(
        error,
        MapError::Binary {
            column: "photo".to_owned(),
            type_name: "bytea".to_owned()
        }
    );
    assert_eq!(
        error.to_string(),
        "photo is a binary column (bytea); querydo does not import into it"
    );
    // Not in the file: it gets its default.
    let map = ColumnMap::by_name(&names(&["id"]), &table, DbKind::Postgres).unwrap();
    assert_eq!(map.defaulted(), ["photo"]);
}

#[test]
fn the_choices_come_before_the_checks() {
    let table = vec![
        column("id", "int"),
        column("photo", "bytea"),
        column("Note", "text"),
    ];
    let header = names(&["ID", "photo", "note", "id", "extra"]);
    // The dialog shows a binary column chosen so the user can skip it; by_name refuses it.
    assert_eq!(
        name_choices(&header, &table),
        [
            Some("id".to_owned()),
            Some("photo".to_owned()),
            Some("Note".to_owned()),
            None,
            None
        ]
    );
    assert!(matches!(
        ColumnMap::by_name(&header, &table, DbKind::Postgres),
        Err(MapError::Binary { .. })
    ));
    let mut choices = name_choices(&header, &table);
    choices[1] = None;
    let map = ColumnMap::chosen(header.clone(), &choices, &table, DbKind::Postgres).unwrap();
    assert_eq!(map.skipped(), ["photo", "id", "extra"]);
    assert_eq!(map.defaulted(), ["photo"]);

    assert_eq!(
        position_choices(4, &table),
        [
            Some("id".to_owned()),
            Some("photo".to_owned()),
            Some("Note".to_owned()),
            None
        ]
    );
    assert_eq!(position_choices(0, &table), Vec::<Option<String>>::new());
    assert_eq!(name_choices(&[], &table), Vec::<Option<String>>::new());
}

#[test]
fn binary_types_by_database() {
    let cases = [
        (DbKind::Postgres, "bytea", true),
        (DbKind::Postgres, "bytea[]", true),
        (DbKind::Postgres, "text", false),
        (DbKind::Postgres, "bit varying(8)", false),
        (DbKind::MySql, "varbinary(16)", true),
        (DbKind::MySql, "binary(16)", true),
        (DbKind::MySql, "bit(1)", true),
        (DbKind::MySql, "longblob", true),
        (DbKind::MySql, "point", true),
        (DbKind::MySql, "vector(3)", true),
        (DbKind::MySql, "varchar(40)", false),
        (DbKind::MySql, "bigint unsigned", false),
        (DbKind::MySql, "json", false),
        (DbKind::Sqlite, "BLOB", true),
        (DbKind::Sqlite, "blob", true),
        (DbKind::Sqlite, "", false),
        (DbKind::Sqlite, "INTEGER", false),
        (DbKind::SqlServer, "varbinary(max)", true),
        (DbKind::SqlServer, "binary(8)", true),
        (DbKind::SqlServer, "image", true),
        (DbKind::SqlServer, "timestamp", true),
        (DbKind::SqlServer, "rowversion", true),
        (DbKind::SqlServer, "hierarchyid", true),
        (DbKind::SqlServer, "geography", true),
        (DbKind::SqlServer, "dbo.my_clr_type", true),
        (DbKind::SqlServer, "nvarchar(max)", false),
        (DbKind::SqlServer, "decimal(12,2)", false),
        (DbKind::SqlServer, "uniqueidentifier", false),
        (DbKind::SqlServer, "sql_variant", false),
    ];
    for (kind, type_name, binary) in cases {
        assert_eq!(is_binary(kind, type_name), binary, "{kind:?} {type_name}");
    }
}
