use qd_core::DbKind;

use crate::edit::{
    CellValue, base_type, float_condition, is_float, is_plain_number, literal, quoted,
    value_literal,
};

/// What Filter… asks of a column. `NULL` meets [`Comparison::Null`] alone, as in any `WHERE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Comparison {
    Null,
    NotNull,
    True,
    False,
    /// The empty string, which is not `NULL`.
    Empty,
    NotEmpty,
    Text {
        op: TextOp,
        text: String,
        match_case: bool,
    },
    /// Of a number, a date or a time.
    Value {
        op: ValueOp,
        value: CellValue,
    },
    /// Both ends belong.
    Between {
        low: CellValue,
        high: CellValue,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextOp {
    Equals,
    NotEquals,
    Contains,
    NotContains,
    StartsWith,
    EndsWith,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueOp {
    Equals,
    NotEquals,
    Greater,
    AtLeast,
    Less,
    AtMost,
}

/// `comparison` of `column` as the text of a `WHERE`, for [`add_condition`](crate::add_condition).
/// `type_name` is the server's name for the column's type.
///
/// Without `match_case`, PostgreSQL and SQLite are told to ignore case (SQLite that of ASCII
/// letters alone); on MySQL, MariaDB and SQL Server the column's collation decides, which ignores
/// it unless the table says otherwise.
pub fn condition(column: &str, type_name: &str, comparison: &Comparison, kind: DbKind) -> String {
    let name = quoted(column, kind);
    match comparison {
        Comparison::Null => format!("{name} is null"),
        Comparison::NotNull => format!("{name} is not null"),
        Comparison::True if kind == DbKind::SqlServer => format!("{name} = 1"),
        Comparison::False if kind == DbKind::SqlServer => format!("{name} = 0"),
        Comparison::True => format!("{name} is true"),
        Comparison::False => format!("{name} is false"),
        Comparison::Empty => format!("{} = ''", as_text(&name, type_name, kind)),
        Comparison::NotEmpty => format!("{} <> ''", as_text(&name, type_name, kind)),
        Comparison::Text {
            op,
            text,
            match_case,
        } => text_condition(&name, type_name, *op, text, *match_case, kind),
        Comparison::Value { op, value } => value_condition(&name, type_name, *op, value, kind),
        Comparison::Between { low, high } => {
            let low = compared(low, type_name, kind);
            let high = compared(high, type_name, kind);
            format!("{name} between {low} and {high}")
        }
    }
}

fn value_condition(
    name: &str,
    type_name: &str,
    op: ValueOp,
    value: &CellValue,
    kind: DbKind,
) -> String {
    if is_float(type_name, kind) && op == ValueOp::Equals {
        return float_condition(name, value, kind);
    }
    if is_float(type_name, kind) && op == ValueOp::NotEquals {
        return format!("not ({})", float_condition(name, value, kind));
    }
    let sign = match op {
        ValueOp::Equals => "=",
        ValueOp::NotEquals => "<>",
        ValueOp::Greater => ">",
        ValueOp::AtLeast => ">=",
        ValueOp::Less => "<",
        ValueOp::AtMost => "<=",
    };
    format!("{name} {sign} {}", compared(value, type_name, kind))
}

/// A number is bare, but read at the precision of a column of single floats: `0.1` is a double
/// or a decimal, which no such column equals.
pub(crate) fn compared(value: &CellValue, type_name: &str, kind: DbKind) -> String {
    let (CellValue::Number(text) | CellValue::Float(text)) = value else {
        return literal(value, type_name, kind);
    };
    if !is_plain_number(text) {
        return value_literal(text, kind);
    }
    match (kind, base_type(type_name).as_str()) {
        (DbKind::Postgres, "float4" | "real") => value_literal(text, kind),
        (DbKind::MySql, "float") => format!("cast({text} as float)"),
        (DbKind::SqlServer, "real") => format!("cast({text} as real)"),
        _ => text.clone(),
    }
}

fn text_condition(
    name: &str,
    type_name: &str,
    op: TextOp,
    text: &str,
    match_case: bool,
    kind: DbKind,
) -> String {
    let (sign, like) = match op {
        TextOp::Equals => ("=", false),
        TextOp::NotEquals => ("<>", false),
        _ => ("", true),
    };
    let column = text_column(name, type_name, match_case, kind);
    if like {
        return pattern_condition(&column, op, text, match_case, kind);
    }
    let value = value_literal(text, kind);
    match (kind, base_type(type_name).as_str()) {
        // Compared as what it is, so its index finds it.
        (DbKind::Postgres, "uuid") | (DbKind::SqlServer, "uniqueidentifier") => {
            format!("{name} {sign} {value}")
        }
        (DbKind::Postgres, _) if !match_case => format!("lower({column}) {sign} lower({value})"),
        (DbKind::Sqlite, _) if !match_case => format!("{column} {sign} {value} collate nocase"),
        _ => format!("{column} {sign} {value}"),
    }
}

fn pattern_condition(
    column: &str,
    op: TextOp,
    text: &str,
    match_case: bool,
    kind: DbKind,
) -> String {
    let not = if op == TextOp::NotContains {
        "not "
    } else {
        ""
    };
    // SQLite's `LIKE` ignores the case of ASCII letters, its `GLOB` does not.
    if kind == DbKind::Sqlite && match_case {
        let body: String = text
            .chars()
            .map(|c| match c {
                '*' | '?' | '[' => format!("[{c}]"),
                c => c.to_string(),
            })
            .collect();
        let pattern = value_literal(&around(op, &body, '*'), kind);
        return format!("{column} {not}glob {pattern}");
    }
    let special = |c: char| match c {
        '%' | '_' => true,
        '\\' => matches!(kind, DbKind::Postgres | DbKind::MySql),
        '[' => kind == DbKind::SqlServer,
        _ => false,
    };
    let (body, escape) = if text.contains(special) {
        let mut body = String::with_capacity(text.len() + 4);
        for c in text.chars() {
            if special(c) || c == '!' {
                body.push('!');
            }
            body.push(c);
        }
        (body, " escape '!'")
    } else {
        (text.to_owned(), "")
    };
    let like = match kind {
        DbKind::Postgres if !match_case => "ilike",
        _ => "like",
    };
    let pattern = value_literal(&around(op, &body, '%'), kind);
    format!("{column} {not}{like} {pattern}{escape}")
}

fn around(op: TextOp, body: &str, any: char) -> String {
    match op {
        TextOp::StartsWith => format!("{body}{any}"),
        TextOp::EndsWith => format!("{any}{body}"),
        _ => format!("{any}{body}{any}"),
    }
}

/// The column as the text compared, with its case kept when `match_case`.
fn text_column(name: &str, type_name: &str, match_case: bool, kind: DbKind) -> String {
    match kind {
        DbKind::MySql if match_case => format!("cast({name} as char) collate utf8mb4_bin"),
        DbKind::SqlServer if match_case => {
            format!("cast({name} as nvarchar(max)) collate Latin1_General_100_BIN2")
        }
        _ => as_text(name, type_name, kind),
    }
}

fn as_text(name: &str, type_name: &str, kind: DbKind) -> String {
    let base = base_type(type_name);
    match kind {
        DbKind::Postgres => match base.as_str() {
            "text" | "varchar" | "character varying" | "bpchar" | "char" | "character" | "name"
            | "citext" => name.to_owned(),
            _ => format!("{name}::text"),
        },
        DbKind::MySql if base == "json" => format!("cast({name} as char)"),
        DbKind::SqlServer => match base.as_str() {
            "char" | "varchar" | "nchar" | "nvarchar" | "sysname" => name.to_owned(),
            _ => format!("cast({name} as nvarchar(max))"),
        },
        _ => name.to_owned(),
    }
}
