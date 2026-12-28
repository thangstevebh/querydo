//! Making and dropping a collection or a view: how `mongosh` says it, which names there can be, and
//! what the server says of it.

use qd_core::{CollectionName, CollectionRefusal};

use crate::catalog::OF_THE_SERVER;
use crate::edit::named;
use crate::index::reason;
use crate::notation::typed::push_text;
use crate::wire::Refusal;

/// The databases that the server keeps for itself.
const NOT_THE_USERS: [&str; 3] = ["admin", "config", "local"];
/// Of `shop.orders`, in bytes.
const LONGEST: usize = 255;

/// `db.createCollection('returns')`, or a sentence on why there can be no such collection.
pub(crate) fn create(name: &CollectionName) -> Result<String, String> {
    let CollectionName {
        database,
        collection,
    } = name;
    of_the_user(database, "makes no collections")?;
    if collection.is_empty() {
        return Err("Name this collection.".into());
    }
    if collection.contains('$') {
        return Err("The name of a collection can't have a $ in it.".into());
    }
    if collection.contains('\0') {
        return Err("The name of a collection can't have a zero byte in it.".into());
    }
    if collection.starts_with('.') {
        return Err("The name of a collection can't start with a dot.".into());
    }
    not_of_the_server(collection)?;
    let long = name.to_string().len();
    if long > LONGEST {
        return Err(format!(
            "This name is too long: {database}. and the name are {long} bytes together, and \
             MongoDB takes {LONGEST}."
        ));
    }
    let mut text = String::from("db.createCollection(");
    push_text(&mut text, collection);
    text.push(')');
    Ok(text)
}

/// `db.orders.drop()`, or a sentence on why this one is never dropped.
pub(crate) fn drop(name: &CollectionName) -> Result<String, String> {
    of_the_user(&name.database, "drops nothing")?;
    not_of_the_server(&name.collection)?;
    if name.collection.is_empty() {
        return Err("A collection without a name can't be dropped.".into());
    }
    Ok(format!("{}.drop()", named(&name.collection)))
}

fn of_the_user(database: &str, does: &str) -> Result<(), String> {
    match NOT_THE_USERS.contains(&database) {
        true => Err(format!(
            "querydo {does} in {database}, which MongoDB keeps for itself."
        )),
        false => Ok(()),
    }
}

fn not_of_the_server(collection: &str) -> Result<(), String> {
    match collection.starts_with(OF_THE_SERVER) {
        true => Err(format!(
            "MongoDB keeps names that start with {OF_THE_SERVER} for itself."
        )),
        false => Ok(()),
    }
}

pub(crate) fn refused(refusal: &Refusal) -> CollectionRefusal {
    match refusal.code {
        Refusal::OTHER_COLLECTION | Refusal::NAMESPACE_NOT_FOUND => CollectionRefusal::Replaced,
        Refusal::NAMESPACE_EXISTS => CollectionRefusal::Taken,
        Refusal::TIME_IS_UP | Refusal::LOCK_TIMEOUT | Refusal::WRITE_CONFLICT => {
            CollectionRefusal::Busy
        }
        Refusal::UNAUTHORIZED => CollectionRefusal::NotAllowed,
        _ => CollectionRefusal::Other(reason(refusal.message())),
    }
}

#[cfg(test)]
mod tests {
    use bson::{RawDocument, doc};

    use super::*;

    fn at(database: &str, collection: &str) -> CollectionName {
        CollectionName::new(database, collection)
    }

    #[test]
    fn a_command_says_what_is_sent() {
        let created = |name| create(&at("shop", name)).unwrap();
        assert_eq!(created("returns"), "db.createCollection('returns')");
        assert_eq!(created("it's"), r"db.createCollection('it\'s')");
        let dropped = |name| drop(&at("shop", name)).unwrap();
        assert_eq!(dropped("orders"), "db.orders.drop()");
        assert_eq!(
            dropped("daily-orders"),
            "db.getCollection('daily-orders').drop()"
        );
        // A function of the shell has this name.
        assert_eq!(dropped("stats"), "db.getCollection('stats').drop()");
    }

    #[test]
    fn a_name_that_the_server_refuses_is_refused_here() {
        let wrong = |name: &str| create(&at("shop", name)).unwrap_err();
        assert_eq!(wrong(""), "Name this collection.");
        for name in ["$", "a$b", "orders$"] {
            assert_eq!(
                wrong(name),
                "The name of a collection can't have a $ in it."
            );
        }
        assert_eq!(
            wrong(".a"),
            "The name of a collection can't start with a dot."
        );
        assert_eq!(
            wrong("a\0b"),
            "The name of a collection can't have a zero byte in it."
        );
        assert_eq!(
            wrong("system.views"),
            "MongoDB keeps names that start with system. for itself."
        );
        for name in ["a.", "a..b", "a b", "systems", "system", "*", "1", "ß"] {
            create(&at("shop", name)).unwrap();
        }
        // Counted in bytes, and with the database.
        create(&at("shop", &"x".repeat(250))).unwrap();
        create(&at("shop", &"ß".repeat(125))).unwrap();
        assert_eq!(
            wrong(&"ß".repeat(126)),
            "This name is too long: shop. and the name are 257 bytes together, and MongoDB takes \
             255."
        );
    }

    #[test]
    fn what_the_server_keeps_for_itself_is_left_alone() {
        for database in ["admin", "config", "local"] {
            assert_eq!(
                create(&at(database, "a")).unwrap_err(),
                format!(
                    "querydo makes no collections in {database}, which MongoDB keeps for itself."
                )
            );
            assert_eq!(
                drop(&at(database, "a")).unwrap_err(),
                format!("querydo drops nothing in {database}, which MongoDB keeps for itself.")
            );
        }
        for name in ["system.views", "system.buckets.visits", ""] {
            assert!(drop(&at("shop", name)).is_err(), "{name}");
        }
    }

    #[test]
    fn a_refusal_says_why() {
        let said = |code: i32, message: &str| {
            let answer = doc! { "ok": 0.0, "code": code, "errmsg": message }.to_vec();
            let answer = answer.unwrap();
            refused(&Refusal::of(RawDocument::from_bytes(&answer).unwrap()).unwrap())
        };
        assert_eq!(said(361, "UUID"), CollectionRefusal::Replaced);
        assert_eq!(said(48, "exists"), CollectionRefusal::Taken);
        for code in [50, 24, 112] {
            assert_eq!(said(code, "wait"), CollectionRefusal::Busy);
        }
        // The command follows, with all that is in it.
        let not_allowed = "not authorized on shop to execute command { drop: \"orders\" }";
        assert_eq!(said(13, not_allowed), CollectionRefusal::NotAllowed);
        assert_eq!(
            said(20, "can't drop it."),
            CollectionRefusal::Other("can't drop it".into())
        );
    }
}
