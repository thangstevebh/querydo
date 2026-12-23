//! The foreign keys of the relation a grid shows, and the keys of other relations that point at it:
//! which cells lead to another table, and the WHERE text that opens it there.

use std::rc::Rc;

use gpui_kit::SharedString;
use qd_core::{Column, DbKind, KeyKind, Reference, RelationDetails, Value};
use qd_engine::{KeyMatch, match_filter};

/// What a grid knows of the keys of the relation its rows come from.
#[derive(Clone, Default)]
pub enum Links {
    /// The rows come from no one relation: a result that can't be edited.
    #[default]
    Unknown,
    Reading,
    Ready(Rc<KeyLinks>),
    /// The keys could not be read: no cell leads anywhere.
    Failed(SharedString),
}

impl Links {
    pub fn ready(&self) -> Option<&KeyLinks> {
        match self {
            Self::Ready(links) => Some(links),
            _ => None,
        }
    }
}

/// One way from a row to rows of another relation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub namespace: String,
    pub relation: String,
    /// Columns of the result, in the key's order.
    pub cols: Vec<usize>,
    /// The matching columns of the other relation, in the same order.
    pub columns: Vec<String>,
}

/// What a grid knows of the keys of the relation it shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyLinks {
    pub kind: DbKind,
    /// The relation's own foreign keys: to the row each one points at.
    pub out: Vec<Link>,
    /// Keys of other relations that point at this one: to the rows that point at a row.
    pub back: Vec<Link>,
    /// Why the keys that point at the relation are not known.
    pub back_failed: Option<SharedString>,
}

impl KeyLinks {
    /// `columns` names, for each column of the result, the column of the relation it shows. A
    /// key the result does not show whole leads nowhere.
    pub fn new(
        kind: DbKind,
        columns: &[Option<&str>],
        details: Option<&RelationDetails>,
        references: Option<&[Reference]>,
    ) -> Self {
        let place = |names: &[String]| -> Option<Vec<usize>> {
            names
                .iter()
                .map(|name| {
                    columns
                        .iter()
                        .position(|shown| *shown == Some(name.as_str()))
                })
                .collect()
        };
        let out = details
            .map(|details| details.keys.as_slice())
            .unwrap_or_default()
            .iter()
            .filter_map(|key| match &key.kind {
                KeyKind::Foreign {
                    namespace,
                    relation,
                    columns,
                    ..
                } if key.columns.len() == columns.len() => Some(Link {
                    namespace: namespace.clone(),
                    relation: relation.clone(),
                    cols: place(&key.columns)?,
                    columns: columns.clone(),
                }),
                _ => None,
            })
            .collect();
        let back = references
            .unwrap_or_default()
            .iter()
            .filter(|reference| reference.columns.len() == reference.referenced.len())
            .filter_map(|reference| {
                Some(Link {
                    namespace: reference.namespace.clone(),
                    relation: reference.relation.clone(),
                    cols: place(&reference.referenced)?,
                    columns: reference.columns.clone(),
                })
            })
            .collect();
        Self {
            kind,
            out,
            back,
            back_failed: None,
        }
    }

    /// `col` is part of a foreign key: its values have a dashed line.
    pub fn is_key(&self, col: usize) -> bool {
        self.out.iter().any(|link| link.cols.contains(&col))
    }

    /// The foreign keys `col` is part of.
    pub fn at(&self, col: usize) -> Vec<&Link> {
        self.out
            .iter()
            .filter(|link| link.cols.contains(&col))
            .collect()
    }
}

/// Where a cell leads by the foreign keys of its column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ways {
    /// Its column is part of no foreign key.
    None,
    /// A value of the key was changed and not saved: it may not be valid yet.
    Edited,
    /// A value of every key is NULL: no row matches.
    Null,
    Keys(Vec<Way>),
}

/// A key and the WHERE text it gives for a row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Way {
    pub link: Link,
    pub condition: String,
}

impl Link {
    /// The WHERE text of the other relation for a row whose values `cell` gives by column of
    /// the result; `None` when one of them is NULL, which matches no row (`MATCH SIMPLE`).
    pub fn condition(
        &self,
        cell: impl Fn(usize) -> Option<Value>,
        columns: &[Column],
        kind: DbKind,
    ) -> Option<String> {
        let values: Vec<Value> = self
            .cols
            .iter()
            .map(|&col| cell(col))
            .collect::<Option<_>>()?;
        let key: Vec<KeyMatch<'_>> = self
            .cols
            .iter()
            .zip(&self.columns)
            .zip(&values)
            .map(|((&col, column), value)| KeyMatch {
                column,
                type_name: columns
                    .get(col)
                    .map_or("", |column| column.type_name.as_str()),
                value,
            })
            .collect();
        match_filter(&key, kind)
    }

    /// Some value of the key in the row is NULL.
    pub fn has_null(&self, cell: impl Fn(usize) -> Option<Value>) -> bool {
        self.cols
            .iter()
            .any(|&col| matches!(cell(col), None | Some(Value::Null)))
    }

    /// `customer_id, address_id → id, customer_id`, with the result's names on the left.
    pub fn columns_text(&self, columns: &[Column]) -> String {
        let here: Vec<&str> = self
            .cols
            .iter()
            .map(|&col| columns.get(col).map_or("", |column| column.name.as_str()))
            .collect();
        format!("{} → {}", here.join(", "), self.columns.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qd_core::KeyInfo;

    fn column(name: &str, type_name: &str) -> Column {
        Column {
            name: name.into(),
            type_name: type_name.into(),
            nullable: None,
            origin: None,
        }
    }

    fn foreign(columns: &[&str], relation: &str, target: &[&str]) -> KeyInfo {
        KeyInfo {
            name: None,
            kind: KeyKind::Foreign {
                namespace: "public".into(),
                relation: relation.into(),
                columns: target.iter().map(|&name| name.into()).collect(),
                on_delete: None,
                on_update: None,
                deferrable: None,
                enforced: None,
                validated: None,
            },
            columns: columns.iter().map(|&name| name.into()).collect(),
        }
    }

    fn details(keys: Vec<KeyInfo>) -> RelationDetails {
        RelationDetails {
            columns: Vec::new(),
            indexes: Vec::new(),
            keys,
        }
    }

    fn reference(relation: &str, columns: &[&str], referenced: &[&str]) -> Reference {
        Reference {
            name: None,
            namespace: "public".into(),
            relation: relation.into(),
            columns: columns.iter().map(|&name| name.into()).collect(),
            referenced: referenced.iter().map(|&name| name.into()).collect(),
            on_delete: None,
            on_update: None,
        }
    }

    #[test]
    fn keys_lead_from_the_columns_the_result_shows() {
        let shown = [Some("id"), Some("customer_id"), None, Some("address_id")];
        let details = details(vec![
            KeyInfo {
                name: None,
                kind: KeyKind::Primary,
                columns: vec!["id".into()],
            },
            foreign(&["customer_id"], "customers", &["id"]),
            foreign(
                &["customer_id", "address_id"],
                "addresses",
                &["customer_id", "id"],
            ),
            // `note_id` is not in the result: its key leads nowhere.
            foreign(&["note_id"], "notes", &["id"]),
        ]);
        let links = KeyLinks::new(DbKind::Postgres, &shown, Some(&details), None);
        assert_eq!(links.out.len(), 2);
        assert_eq!(links.out[1].cols, [1, 3]);
        assert_eq!(links.out[1].columns, ["customer_id", "id"]);
        assert!(links.is_key(1) && links.is_key(3));
        assert!(!links.is_key(0) && !links.is_key(2));
        assert_eq!(links.at(1).len(), 2);
        assert_eq!(links.at(3).len(), 1);
        assert!(links.back.is_empty());
    }

    #[test]
    fn references_lead_back_from_the_columns_they_point_at() {
        let shown = [Some("id"), Some("status")];
        let references = [
            reference("order_items", &["order_id"], &["id"]),
            reference("audits", &["order_status"], &["missing"]),
        ];
        let links = KeyLinks::new(DbKind::Postgres, &shown, None, Some(&references));
        assert!(links.out.is_empty());
        assert_eq!(
            links.back,
            [Link {
                namespace: "public".into(),
                relation: "order_items".into(),
                cols: vec![0],
                columns: vec!["order_id".into()],
            }]
        );
    }

    #[test]
    fn a_condition_needs_every_value_of_the_key() {
        let columns = [
            column("id", "int4"),
            column("customer_id", "int4"),
            column("code", "text"),
        ];
        let link = Link {
            namespace: "public".into(),
            relation: "addresses".into(),
            cols: vec![1, 2],
            columns: vec!["customer_id".into(), "code".into()],
        };
        let row = [Value::Int(7), Value::Int(42), Value::Text("o'k".into())];
        let cell = |col: usize| row.get(col).cloned();
        assert_eq!(
            link.condition(cell, &columns, DbKind::Postgres).as_deref(),
            Some("\"customer_id\" = 42 and \"code\" = 'o''k'")
        );
        assert!(!link.has_null(cell));
        assert_eq!(
            link.columns_text(&columns),
            "customer_id, code → customer_id, code"
        );

        let null = [Value::Int(7), Value::Null, Value::Text("a".into())];
        let cell = |col: usize| null.get(col).cloned();
        assert_eq!(link.condition(cell, &columns, DbKind::Postgres), None);
        assert!(link.has_null(cell));
    }
}
