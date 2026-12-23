use qd_core::{ColumnInfo, DbKind};
use qd_engine::InsertTarget;

/// Which column of the table each column of the file goes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnMap {
    /// Names of the file's columns: its header, or `Column 1`, `Column 2`…
    labels: Vec<String>,
    /// File column and table column, in the order of the file.
    pairs: Vec<(usize, String)>,
    /// For each of `pairs`: the table column is a MySQL `FLOAT`, whose largest value needs other
    /// text.
    floats: Vec<bool>,
    defaulted: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MapError {
    #[error("no column of the file goes to a column of the table")]
    NoColumns,
    /// Cells are text; a binary column takes none.
    #[error("{column} is a binary column ({type_name}); querydo does not import into it")]
    Binary { column: String, type_name: String },
    #[error("two columns of the file go to {column}")]
    Twice { column: String },
    #[error("{column} is not a column of the table")]
    Unknown { column: String },
}

impl ColumnMap {
    /// By name: the table column of the same name, else the one that differs only in case.
    /// A file column with no such column, or whose column an earlier one took, is skipped.
    pub fn by_name(
        header: &[String],
        table: &[ColumnInfo],
        kind: DbKind,
    ) -> Result<Self, MapError> {
        Self::chosen(header.to_vec(), &name_choices(header, table), table, kind)
    }

    /// Without a header: the file's columns go to the table's in order; columns past the
    /// table's last are skipped.
    pub fn by_position(
        file_columns: usize,
        table: &[ColumnInfo],
        kind: DbKind,
    ) -> Result<Self, MapError> {
        Self::chosen(
            labels(file_columns),
            &position_choices(file_columns, table),
            table,
            kind,
        )
    }

    /// The table column for each column of the file, `None` to skip it, as the user chose.
    pub fn chosen(
        labels: Vec<String>,
        choices: &[Option<String>],
        table: &[ColumnInfo],
        kind: DbKind,
    ) -> Result<Self, MapError> {
        let mut pairs: Vec<(usize, String)> = Vec::new();
        let mut floats = Vec::new();
        for (index, choice) in choices.iter().enumerate() {
            let Some(name) = choice else {
                continue;
            };
            let Some(column) = table.iter().find(|column| column.name == *name) else {
                return Err(MapError::Unknown {
                    column: name.clone(),
                });
            };
            if pairs.iter().any(|(_, taken)| taken == name) {
                return Err(MapError::Twice {
                    column: name.clone(),
                });
            }
            if is_binary(kind, &column.type_name) {
                return Err(MapError::Binary {
                    column: name.clone(),
                    type_name: column.type_name.clone(),
                });
            }
            pairs.push((index, name.clone()));
            floats.push(qd_sql::is_float_type(&column.type_name, kind));
        }
        if pairs.is_empty() {
            return Err(MapError::NoColumns);
        }
        let defaulted = table
            .iter()
            .filter(|column| !pairs.iter().any(|(_, name)| *name == column.name))
            .map(|column| column.name.clone())
            .collect();
        let mut labels = labels;
        labels.resize_with(choices.len(), String::new);
        Ok(Self {
            labels,
            pairs,
            floats,
            defaulted,
        })
    }

    /// Cells in each record of the file.
    pub fn file_columns(&self) -> usize {
        self.labels.len()
    }

    /// The table column each file column goes to; `None` for one skipped.
    pub fn choices(&self) -> Vec<Option<&str>> {
        let mut out = vec![None; self.labels.len()];
        for (index, name) in &self.pairs {
            out[*index] = Some(name.as_str());
        }
        out
    }

    /// The file's columns that are not imported, by label, with a warning.
    pub fn skipped(&self) -> Vec<&str> {
        self.choices()
            .iter()
            .zip(&self.labels)
            .filter(|(choice, _)| choice.is_none())
            .map(|(_, label)| label.as_str())
            .collect()
    }

    /// The table's columns not in the file: the server gives them their default.
    pub fn defaulted(&self) -> &[String] {
        &self.defaulted
    }

    pub fn target(&self, schema: Option<String>, table: String) -> InsertTarget {
        InsertTarget {
            schema,
            table,
            columns: self.pairs.iter().map(|(_, name)| name.clone()).collect(),
        }
    }

    /// The file column of each column of [`target`](Self::target), in order.
    pub(crate) fn sources(&self) -> Vec<usize> {
        self.pairs.iter().map(|(index, _)| *index).collect()
    }

    /// Whether each column of [`target`](Self::target) is a MySQL `FLOAT`.
    pub(crate) fn floats(&self) -> Vec<bool> {
        self.floats.clone()
    }
}

/// The choices [`ColumnMap::by_name`] makes, before they are checked: the import dialog shows them
/// even when one goes to a binary column, so the user can skip it.
pub fn name_choices(header: &[String], table: &[ColumnInfo]) -> Vec<Option<String>> {
    let mut taken: Vec<&str> = Vec::new();
    header
        .iter()
        .map(|name| {
            let found = table
                .iter()
                .find(|column| column.name == *name)
                .or_else(|| {
                    let mut same = table.iter().filter(|c| c.name.eq_ignore_ascii_case(name));
                    same.next().filter(|_| same.next().is_none())
                })
                .map(|column| column.name.as_str())
                .filter(|column| !taken.contains(column))?;
            taken.push(found);
            Some(found.to_owned())
        })
        .collect()
}

/// The choices [`ColumnMap::by_position`] makes, before they are checked.
pub fn position_choices(file_columns: usize, table: &[ColumnInfo]) -> Vec<Option<String>> {
    (0..file_columns)
        .map(|index| table.get(index).map(|column| column.name.clone()))
        .collect()
}

/// `Column 1`, `Column 2`… for a file without a header, as the import dialog names them.
pub fn labels(count: usize) -> Vec<String> {
    (1..=count).map(|n| format!("Column {n}")).collect()
}

/// A column the catalog names with a binary type: cells of text do not go into it.
pub fn is_binary(kind: DbKind, type_name: &str) -> bool {
    let lower = type_name.to_ascii_lowercase();
    let base = lower
        .split(['(', ' '])
        .next()
        .unwrap_or_default()
        .trim_end_matches("[]");
    match kind {
        DbKind::Postgres => base == "bytea",
        DbKind::MySql => matches!(
            base,
            "bit"
                | "binary"
                | "varbinary"
                | "tinyblob"
                | "blob"
                | "mediumblob"
                | "longblob"
                | "vector"
                | "geometry"
                | "point"
                | "linestring"
                | "polygon"
                | "multipoint"
                | "multilinestring"
                | "multipolygon"
                | "geometrycollection"
                | "geomcollection"
        ),
        DbKind::Sqlite => lower.contains("blob"),
        DbKind::SqlServer => {
            matches!(
                base,
                "binary"
                    | "varbinary"
                    | "image"
                    | "timestamp"
                    | "rowversion"
                    | "hierarchyid"
                    | "geometry"
                    | "geography"
            ) || base.contains('.')
        }
    }
}
