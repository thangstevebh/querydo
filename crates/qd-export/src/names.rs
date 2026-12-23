use std::collections::HashSet;

use qd_sql::TableQuery;
use unicode_normalization::UnicodeNormalization;

/// A disk takes 255 bytes in a name; the rest is for the number, the extension and the ending of
/// the temporary file.
const LONGEST: usize = 200;

/// The name of the file of each table, in order: the table's, or `<schema>.<table>` when they come
/// from more than one schema, then `.` and `extension`. A character file names cannot have becomes
/// `_`, and a name the disk of a Mac takes for one already used gets ` 2`.
pub fn table_file_names(tables: &[TableQuery], extension: &str) -> Vec<String> {
    let schemas: HashSet<_> = tables.iter().map(|table| &table.namespace).collect();
    let mut used = HashSet::new();
    tables
        .iter()
        .map(|table| {
            let base = match &table.namespace {
                Some(schema) if schemas.len() > 1 => format!("{schema}.{}", table.relation),
                _ => table.relation.clone(),
            };
            let base = file_name(&base);
            let mut name = cut(&base, LONGEST).to_owned();
            let mut number = 2;
            while !used.insert(fold(&name)) {
                name = format!("{} {number}", cut(&base, LONGEST));
                number += 1;
            }
            format!("{name}.{extension}")
        })
        .collect()
}

/// What no system takes in a file name, and what Windows does not, as the files travel.
fn file_name(text: &str) -> String {
    let mut name: String = text
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    if name.starts_with('.') {
        name.replace_range(..1, "_");
    }
    if name.trim().is_empty() {
        name = "_".to_owned();
    }
    name
}

fn cut(text: &str, bytes: usize) -> &str {
    &text[..text.floor_char_boundary(bytes)]
}

/// Equal for two names that a disk ignoring case, and how an accent is written, takes for one.
fn fold(name: &str) -> String {
    let upper: String = name.nfd().flat_map(char::to_uppercase).collect();
    upper.to_lowercase().nfc().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(tables: &[(&str, &str)]) -> Vec<String> {
        let tables: Vec<_> = tables
            .iter()
            .map(|(schema, table)| TableQuery {
                namespace: Some((*schema).to_owned()),
                relation: (*table).to_owned(),
                ..TableQuery::default()
            })
            .collect();
        table_file_names(&tables, "csv")
    }

    #[test]
    fn one_schema_needs_no_name() {
        assert_eq!(
            names(&[("public", "orders"), ("public", "items")]),
            ["orders.csv", "items.csv"]
        );
        assert_eq!(
            names(&[("public", "orders"), ("sales", "orders")]),
            ["public.orders.csv", "sales.orders.csv"]
        );
        let bare = TableQuery {
            relation: "orders".to_owned(),
            ..TableQuery::default()
        };
        assert_eq!(table_file_names(&[bare], "sql"), ["orders.sql"]);
    }

    #[test]
    fn characters_a_file_name_cannot_have() {
        for (table, name) in [
            ("a/b", "a_b.csv"),
            ("a\\b:c*d?e\"f<g>h|i", "a_b_c_d_e_f_g_h_i.csv"),
            ("a\nb\0c", "a_b_c.csv"),
            ("..", "_..csv"),
            (".hidden", "_hidden.csv"),
            ("../../etc", "_._.._etc.csv"),
            ("", "_.csv"),
            ("  ", "_.csv"),
            ("říz káva", "říz káva.csv"),
            ("orders.2026", "orders.2026.csv"),
        ] {
            assert_eq!(names(&[("s", table)]), [name], "{table:?}");
        }
    }

    #[test]
    fn names_the_disk_takes_for_one() {
        assert_eq!(
            names(&[("s", "orders"), ("s", "Orders"), ("s", "ORDERS")]),
            ["orders.csv", "Orders 2.csv", "ORDERS 3.csv"]
        );
        assert_eq!(
            names(&[("s", "orders"), ("s", "Orders"), ("s", "orders 2")]),
            ["orders.csv", "Orders 2.csv", "orders 2 2.csv"]
        );
        assert_eq!(
            names(&[("s", "a/b"), ("s", "a:b")]),
            ["a_b.csv", "a_b 2.csv"]
        );
        for (one, other) in [("é", "e\u{301}"), ("É", "e\u{301}"), ("ς", "σ"), ("Ø", "ø")] {
            let both = names(&[("s", one), ("s", other)]);
            assert_eq!(both[1], format!("{other} 2.csv"), "{one} and {other}");
        }
    }

    #[test]
    fn long_names_are_cut_and_stay_apart() {
        let long = "ø".repeat(180);
        let (one, other) = (format!("{long}a"), format!("{long}b"));
        let both = names(&[("s", &one), ("s", &other)]);
        assert_eq!(both[0], format!("{}.csv", "ø".repeat(100)));
        assert_eq!(both[1], format!("{} 2.csv", "ø".repeat(100)));
    }
}
