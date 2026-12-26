//! `[connections.links]` of a MongoDB connection: `"shop.orders.customer_id" = "shop.customers"`.

use std::fmt;
use std::str::FromStr;

use qd_core::CollectionName;

/// `customer_id` of the documents in `shop.orders`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LinkedKey {
    pub collection: CollectionName,
    /// `["address", "city"]` for a key inside an object; never empty.
    pub path: Vec<String>,
}

/// The value at `key` is the `_id` of a document in `to`. MongoDB has no foreign keys, so only the
/// user can say so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub key: LinkedKey,
    pub to: CollectionName,
}

/// The names with a dot between two. A name that has a dot itself goes in quotes, so that the key
/// `sku` of `orders.items` is not taken for `items.sku` of `orders`.
impl fmt::Display for LinkedKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names = [&self.collection.database, &self.collection.collection];
        for (index, name) in names.into_iter().chain(&self.path).enumerate() {
            if index > 0 {
                f.write_str(".")?;
            }
            if name.is_empty() || name.contains(['.', '"']) {
                write!(f, "{}", serde_json::Value::from(name.as_str()))?;
            } else {
                f.write_str(name)?;
            }
        }
        Ok(())
    }
}

impl FromStr for LinkedKey {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        let mut names = names(text).ok_or(())?.into_iter();
        let database = names.next().ok_or(())?;
        let collection = names.next().ok_or(())?;
        let path: Vec<String> = names.collect();
        if path.is_empty() {
            return Err(());
        }
        Ok(Self {
            collection: CollectionName::new(database, collection),
            path,
        })
    }
}

fn names(mut text: &str) -> Option<Vec<String>> {
    let mut names = Vec::new();
    loop {
        let (name, rest) = if text.starts_with('"') {
            let mut quoted = serde_json::Deserializer::from_str(text).into_iter::<String>();
            let name = quoted.next()?.ok()?;
            (name, &text[quoted.byte_offset()..])
        } else {
            let (name, rest) = text.split_at(text.find('.').unwrap_or(text.len()));
            if name.is_empty() || name.contains('"') {
                return None;
            }
            (name.to_owned(), rest)
        };
        names.push(name);
        if rest.is_empty() {
            return Some(names);
        }
        text = rest.strip_prefix('.')?;
    }
}

/// As MongoDB names a collection: the database has no dot, the collection may.
pub(crate) fn collection_named(text: &str) -> Option<CollectionName> {
    let (database, collection) = text.split_once('.')?;
    (!database.is_empty() && !collection.is_empty())
        .then(|| CollectionName::new(database, collection))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(database: &str, collection: &str, path: &[&str]) -> LinkedKey {
        LinkedKey {
            collection: CollectionName::new(database, collection),
            path: path.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    #[test]
    fn a_linked_key_reads_back_as_it_is_written() {
        for (key, text) in [
            (
                key("shop", "orders", &["customer_id"]),
                "shop.orders.customer_id",
            ),
            (
                key("shop", "orders", &["items", "sku"]),
                "shop.orders.items.sku",
            ),
            (
                key("shop", "orders.items", &["sku"]),
                r#"shop."orders.items".sku"#,
            ),
            (key("shop", "orders", &["a.b"]), r#"shop.orders."a.b""#),
            (
                key("shop", "or\"ders", &["a", "b: \\c"]),
                r#"shop."or\"ders".a.b: \c"#,
            ),
            (
                key("shop", "caf\u{e9} noir", &["", "a"]),
                "shop.caf\u{e9} noir.\"\".a",
            ),
        ] {
            assert_eq!(key.to_string(), text);
            assert_eq!(text.parse(), Ok(key), "{text}");
        }
    }

    #[test]
    fn names_that_break_off_are_no_key() {
        for text in [
            "",
            "shop",
            "shop.orders",
            "shop.orders.",
            ".orders.a",
            "shop..a",
            r#"shop.orders."a"#,
            r#"shop.orders."a"b"#,
            r#"shop.orders.a"b""#,
            r#"shop.orders."\q""#,
        ] {
            assert_eq!(text.parse::<LinkedKey>(), Err(()), "{text}");
        }
    }

    #[test]
    fn the_collection_pointed_to_may_have_a_dot_in_its_name() {
        assert_eq!(
            collection_named("shop.orders.items"),
            Some(CollectionName::new("shop", "orders.items"))
        );
        for text in ["", "shop", "shop.", ".customers"] {
            assert_eq!(collection_named(text), None, "{text}");
        }
    }
}
