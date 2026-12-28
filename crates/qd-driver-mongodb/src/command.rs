//! Every command querydo sends to MongoDB. The list is closed: all of them log in, read, or stop a
//! read of querydo's own, and no function takes a command by name.

use bson::raw::{BindRawBsonRef, CString};
use bson::spec::BinarySubtype;
use bson::{Binary, RawBson, RawBsonRef, RawDocument, RawDocumentBuf, rawdoc};
use qd_core::{CollectionName, DocumentOrder, Error, Result};

use crate::stages::Pipeline;

pub(crate) enum Command<'a> {
    /// `hello`: who the server is, which one is the primary, and how `user` of `database` may log in.
    Hello {
        login: Option<(&'a str, &'a str)>,
    },
    /// `hello` again, for the time of the server: a connection may say who it is only once.
    Time,
    SaslStart {
        database: &'a str,
        mechanism: &'static str,
        payload: Vec<u8>,
    },
    SaslContinue {
        database: &'a str,
        conversation: i64,
        payload: Vec<u8>,
    },
    /// The user of the client certificate the connection has shown.
    Authenticate {
        user: Option<&'a str>,
    },
    ListDatabases,
    ListCollections {
        database: &'a str,
        /// All that a user without the right to list may ask for.
        names_only: bool,
    },
    ListIndexes(&'a CollectionName),
    /// The commands of the user's own that make an index of this collection now.
    Building(&'a CollectionName),
    Find(&'a Find<'a>),
    Aggregate(&'a Aggregate<'a>),
    GetMore {
        name: &'a CollectionName,
        cursor: i64,
        batch: i64,
        /// Of the command that opened the cursor: see [`Command::may_go_on`].
        may_go_on: bool,
    },
    KillCursors {
        name: &'a CollectionName,
        cursor: i64,
    },
    /// The number the server keeps, without `filter`; the documents that pass it, with.
    Count {
        name: &'a CollectionName,
        /// See [`Find::view`].
        view: bool,
        filter: Option<&'a RawDocument>,
    },
    /// How a command would run, which it does not.
    Explain(Explained<'a>),
    /// What the server is running for this connection of the user's own.
    Running {
        connection: i64,
    },
    /// Stops a command that [`Running`](Self::Running) gave.
    KillOp(i64),
}

pub(crate) struct Find<'a> {
    pub name: &'a CollectionName,
    /// The name is known to be of a view.
    pub view: bool,
    pub filter: Option<&'a RawDocument>,
    pub order: &'a [DocumentOrder],
    pub limit: Option<i64>,
    pub batch: i64,
    pub disk: bool,
}

pub(crate) struct Aggregate<'a> {
    pub name: &'a CollectionName,
    /// See [`Find::view`].
    pub view: bool,
    pub pipeline: Pipeline,
    pub batch: i64,
    pub disk: bool,
}

pub(crate) enum Explained<'a> {
    Find(&'a Find<'a>),
    Aggregate(&'a Aggregate<'a>),
    /// Nothing at all, for the server's version, which comes with every answer to `explain`.
    Nothing,
}

const ADMIN: &str = "admin";
const EXTERNAL: &str = "$external";

impl Command<'_> {
    pub fn document(&self, secondary: bool) -> Result<RawDocumentBuf> {
        let (mut document, database) = match self {
            Self::Hello { login } => {
                let mut hello = rawdoc! { "hello": 1, "client": client() };
                if let Some((database, user)) = login {
                    put(
                        &mut hello,
                        "saslSupportedMechs",
                        format!("{database}.{user}"),
                    )?;
                }
                (hello, ADMIN)
            }
            Self::Time => (rawdoc! { "hello": 1 }, ADMIN),
            Self::SaslStart {
                database,
                mechanism,
                payload,
            } => (
                rawdoc! {
                    "saslStart": 1,
                    "mechanism": *mechanism,
                    "payload": binary(payload),
                    "options": { "skipEmptyExchange": true },
                },
                *database,
            ),
            Self::SaslContinue {
                database,
                conversation,
                payload,
            } => (
                rawdoc! {
                    "saslContinue": 1,
                    "conversationId": i32::try_from(*conversation).unwrap_or(1),
                    "payload": binary(payload),
                },
                *database,
            ),
            Self::Authenticate { user } => {
                let mut login = rawdoc! { "authenticate": 1, "mechanism": "MONGODB-X509" };
                if let Some(user) = user {
                    put(&mut login, "user", *user)?;
                }
                (login, EXTERNAL)
            }
            Self::ListDatabases => (rawdoc! { "listDatabases": 1, "nameOnly": true }, ADMIN),
            Self::ListCollections {
                database,
                names_only,
            } => {
                let mut list = rawdoc! { "listCollections": 1, "cursor": {} };
                if *names_only {
                    put(&mut list, "nameOnly", true)?;
                    put(&mut list, "authorizedCollections", true)?;
                }
                (list, *database)
            }
            Self::ListIndexes(name) => (
                rawdoc! { "listIndexes": name.collection.as_str(), "cursor": {} },
                name.database.as_str(),
            ),
            Self::Building(name) => (
                rawdoc! {
                    "aggregate": 1,
                    "pipeline": [
                        { "$currentOp": { "allUsers": false } },
                        { "$match": {
                            "ns": name.to_string(),
                            "command.createIndexes": name.collection.as_str(),
                        } },
                        { "$project": {
                            "command.indexes.name": 1, "msg": 1, "progress": 1,
                            "microsecs_running": 1,
                        } },
                    ],
                    "cursor": {},
                },
                ADMIN,
            ),
            Self::Find(find) => (find.document()?, find.name.database.as_str()),
            Self::Aggregate(aggregate) => (aggregate.document()?, aggregate.name.database.as_str()),
            Self::GetMore {
                name,
                cursor,
                batch,
                ..
            } => (
                rawdoc! {
                    "getMore": *cursor,
                    "collection": name.collection.as_str(),
                    "batchSize": *batch,
                },
                name.database.as_str(),
            ),
            Self::KillCursors { name, cursor } => (
                rawdoc! {
                    "killCursors": name.collection.as_str(),
                    "cursors": [*cursor],
                },
                name.database.as_str(),
            ),
            Self::Count { name, filter, .. } => {
                let mut count = rawdoc! { "count": name.collection.as_str() };
                if let Some(filter) = filter {
                    put(&mut count, "query", *filter)?;
                }
                (count, name.database.as_str())
            }
            Self::Explain(explained) => {
                let (command, database) = match explained {
                    Explained::Find(find) => (find.document()?, find.name.database.as_str()),
                    Explained::Aggregate(aggregate) => {
                        (aggregate.document()?, aggregate.name.database.as_str())
                    }
                    Explained::Nothing => (
                        rawdoc! { "aggregate": 1, "pipeline": [{ "$documents": [] }], "cursor": {} },
                        ADMIN,
                    ),
                };
                (
                    rawdoc! { "explain": command, "verbosity": "queryPlanner" },
                    database,
                )
            }
            Self::Running { connection } => (
                rawdoc! {
                    "aggregate": 1,
                    "pipeline": [
                        { "$currentOp": { "allUsers": false } },
                        { "$match": { "connectionId": *connection } },
                        { "$project": { "opid": 1 } },
                    ],
                    "cursor": {},
                },
                ADMIN,
            ),
            Self::KillOp(op) => (rawdoc! { "killOp": 1, "op": *op }, ADMIN),
        };
        put(&mut document, "$db", database)?;
        if secondary {
            let preference = rawdoc! { "mode": "primaryPreferred" };
            put(&mut document, "$readPreference", preference)?;
        }
        Ok(document)
    }

    /// Sent twice, it does the same: all but the next batch, which would leave one out.
    pub fn repeats(&self) -> bool {
        !matches!(self, Self::GetMore { .. })
    }

    /// Whether the server may go on with it after the connection has closed. Most do with functions
    /// of the user's, and stop everything else, `$where` too. A view may have such functions in
    /// its own pipeline, which the command does not show.
    pub fn may_go_on(&self) -> bool {
        match self {
            Self::Find(find) | Self::Explain(Explained::Find(find)) => {
                find.view || find.filter.is_some_and(|filter| has_function(filter, 0))
            }
            Self::Aggregate(aggregate) | Self::Explain(Explained::Aggregate(aggregate)) => {
                let mut stages = aggregate.pipeline.array().into_iter().flatten();
                aggregate.view || stages.any(|stage| has_function_in(stage, 0))
            }
            Self::Count { view, filter, .. } => {
                *view || filter.is_some_and(|filter| has_function(filter, 0))
            }
            Self::GetMore { may_go_on, .. } => *may_go_on,
            _ => false,
        }
    }
}

fn has_function(document: &RawDocument, level: usize) -> bool {
    level < 100
        && document.iter().flatten().any(|(key, value)| {
            matches!(key.as_str(), "$function" | "$accumulator")
                || has_function_in(value, level + 1)
        })
}

fn has_function_in(value: RawBsonRef<'_>, level: usize) -> bool {
    match value {
        RawBsonRef::Document(inner) => has_function(inner, level),
        RawBsonRef::Array(items) => {
            level < 100
                && items
                    .into_iter()
                    .flatten()
                    .any(|item| has_function_in(item, level + 1))
        }
        _ => false,
    }
}

impl Find<'_> {
    fn document(&self) -> Result<RawDocumentBuf> {
        let mut find = rawdoc! { "find": self.name.collection.as_str() };
        if let Some(filter) = self.filter {
            put(&mut find, "filter", filter)?;
        }
        if !self.order.is_empty() {
            put(&mut find, "sort", order(self.order)?)?;
        }
        if let Some(limit) = self.limit {
            put(&mut find, "limit", limit)?;
        }
        put(&mut find, "batchSize", self.batch)?;
        if self.disk {
            put(&mut find, "allowDiskUse", true)?;
        }
        Ok(find)
    }
}

impl Aggregate<'_> {
    fn document(&self) -> Result<RawDocumentBuf> {
        let mut aggregate = rawdoc! { "aggregate": self.name.collection.as_str() };
        put(&mut aggregate, "pipeline", self.pipeline.array())?;
        put(
            &mut aggregate,
            "cursor",
            rawdoc! { "batchSize": self.batch },
        )?;
        if self.disk {
            put(&mut aggregate, "allowDiskUse", true)?;
        }
        Ok(aggregate)
    }
}

/// The server takes a path with dots only, so a key with a dot in its name cannot be named.
fn order(order: &[DocumentOrder]) -> Result<RawDocumentBuf> {
    let mut sort = RawDocumentBuf::new();
    for key in order {
        if let Some(name) = key.path.iter().find(|name| name.contains('.')) {
            return Err(Error::Unsupported(format!(
                "sorting by `{name}`: MongoDB reads a dot in a name as a key inside an object"
            )));
        }
        put(
            &mut sort,
            &key.path.join("."),
            if key.descending { -1 } else { 1 },
        )?;
    }
    Ok(sort)
}

fn put(document: &mut RawDocumentBuf, key: &str, value: impl BindRawBsonRef) -> Result<()> {
    let key = CString::try_from(key)
        .map_err(|_| Error::Unsupported("a key with a zero byte in its name".into()))?;
    document.append(key, value);
    Ok(())
}

fn binary(payload: &[u8]) -> RawBson {
    RawBson::Binary(Binary {
        subtype: BinarySubtype::Generic,
        bytes: payload.to_vec(),
    })
}

/// How the connection names itself in the server's log and in its list of running commands.
fn client() -> RawDocumentBuf {
    let os = match std::env::consts::OS {
        "macos" => "Darwin",
        "linux" => "Linux",
        other => other,
    };
    rawdoc! {
        "application": { "name": "querydo" },
        "driver": { "name": "querydo", "version": env!("CARGO_PKG_VERSION") },
        "os": { "type": os },
    }
}

#[cfg(test)]
mod tests {
    use bson::Document;
    use qd_core::DocumentBytes;

    use super::*;

    fn sent(command: &Command<'_>) -> Document {
        Document::try_from(command.document(false).unwrap()).unwrap()
    }

    fn name() -> CollectionName {
        CollectionName::new("shop", "orders")
    }

    #[test]
    fn find_leaves_out_what_was_not_asked() {
        let name = name();
        let plain = Find {
            name: &name,
            view: false,
            filter: None,
            order: &[],
            limit: None,
            batch: 200,
            disk: false,
        };
        assert_eq!(
            sent(&Command::Find(&plain)).to_string(),
            r#"{ "find": "orders", "batchSize": 200, "$db": "shop" }"#
        );
        let filter = rawdoc! { "status": "paid" };
        let order = [
            DocumentOrder {
                path: vec!["address".into(), "city".into()],
                descending: true,
            },
            DocumentOrder {
                path: vec!["_id".into()],
                descending: false,
            },
        ];
        let full = Find {
            filter: Some(&filter),
            order: &order,
            limit: Some(10),
            disk: true,
            ..plain
        };
        assert_eq!(
            sent(&Command::Find(&full)).to_string(),
            r#"{ "find": "orders", "filter": { "status": "paid" }, "sort": { "address.city": -1, "_id": 1 }, "limit": 10, "batchSize": 200, "allowDiskUse": true, "$db": "shop" }"#
        );
    }

    #[test]
    fn a_key_with_a_dot_or_a_zero_byte_is_not_sorted_by() {
        let sorted = |key: &str| {
            order(&[DocumentOrder {
                path: vec!["a".into(), key.into()],
                descending: false,
            }])
        };
        sorted("b").unwrap();
        assert!(
            sorted("b.c")
                .unwrap_err()
                .to_string()
                .contains("sorting by `b.c`")
        );
        assert!(sorted("b\0").is_err());
    }

    #[test]
    fn a_secondary_is_asked_with_a_read_preference() {
        let document = Command::ListDatabases.document(true).unwrap();
        assert_eq!(
            Document::try_from(document).unwrap().to_string(),
            r#"{ "listDatabases": 1, "nameOnly": true, "$db": "admin", "$readPreference": { "mode": "primaryPreferred" } }"#
        );
    }

    #[test]
    fn explain_holds_the_command_and_does_not_run_it() {
        let name = name();
        let aggregate = Aggregate {
            name: &name,
            view: false,
            pipeline: Pipeline::checked(&[DocumentBytes(
                rawdoc! { "$match": { "a": 1 } }.into_bytes(),
            )])
            .unwrap(),
            batch: 1,
            disk: false,
        };
        let explained = Command::Explain(Explained::Aggregate(&aggregate));
        assert_eq!(
            sent(&explained).to_string(),
            r#"{ "explain": { "aggregate": "orders", "pipeline": [{ "$match": { "a": 1 } }], "cursor": { "batchSize": 1 } }, "verbosity": "queryPlanner", "$db": "shop" }"#
        );
    }

    #[test]
    fn only_the_next_batch_is_never_sent_twice() {
        let name = name();
        let more = Command::GetMore {
            name: &name,
            cursor: 1,
            batch: 1,
            may_go_on: false,
        };
        assert!(!more.repeats());
        assert!(Command::ListIndexes(&name).repeats());
    }

    #[test]
    fn functions_are_found_wherever_they_stand() {
        let name = name();
        let body = rawdoc! { "body": "function() {}", "args": [], "lang": "js" };
        let function = rawdoc! { "$function": body.clone() };
        for (filter, found) in [
            (rawdoc! {}, false),
            (rawdoc! { "$where": "function() {}" }, false),
            (rawdoc! { "function": "$function" }, false),
            (rawdoc! { "$expr": function.clone() }, true),
            (
                rawdoc! { "$or": [{ "a": 1 }, { "$expr": { "$eq": [1, function.clone()] } }] },
                true,
            ),
        ] {
            let find = Find {
                name: &name,
                view: false,
                filter: Some(&filter),
                order: &[],
                limit: None,
                batch: 1,
                disk: false,
            };
            let count = Command::Count {
                name: &name,
                view: false,
                filter: Some(&filter),
            };
            assert_eq!(Command::Find(&find).may_go_on(), found, "{filter:?}");
            let explained = Command::Explain(Explained::Find(&find));
            assert_eq!(explained.may_go_on(), found, "{filter:?}");
            assert_eq!(count.may_go_on(), found, "{filter:?}");
        }
        for (stage, found) in [
            (rawdoc! { "$match": { "a": 1 } }, false),
            (rawdoc! { "$set": { "a": function.clone() } }, true),
            (
                rawdoc! { "$group": { "_id": 1, "a": { "$accumulator": body } } },
                true,
            ),
            (
                rawdoc! { "$facet": { "a": [{ "$match": {} }, { "$set": { "a": function } }] } },
                true,
            ),
        ] {
            let stages = [DocumentBytes(stage.clone().into_bytes())];
            let aggregate = Aggregate {
                name: &name,
                view: false,
                pipeline: Pipeline::checked(&stages).unwrap(),
                batch: 1,
                disk: false,
            };
            let command = Command::Aggregate(&aggregate);
            assert_eq!(command.may_go_on(), found, "{stage:?}");
        }
        assert!(!Command::ListDatabases.may_go_on());
    }

    #[test]
    fn only_a_command_of_ones_own_connection_is_looked_for() {
        assert_eq!(
            sent(&Command::Running { connection: 7 }).to_string(),
            r#"{ "aggregate": 1, "pipeline": [{ "$currentOp": { "allUsers": false } }, { "$match": { "connectionId": 7 } }, { "$project": { "opid": 1 } }], "cursor": {}, "$db": "admin" }"#
        );
        assert_eq!(
            sent(&Command::KillOp(12)).to_string(),
            r#"{ "killOp": 1, "op": 12, "$db": "admin" }"#
        );
    }

    #[test]
    fn the_client_says_who_it_is_in_fewer_than_512_bytes() {
        let hello = Command::Hello {
            login: Some(("admin", "qd")),
        };
        let sent = sent(&hello);
        assert_eq!(sent.get_str("saslSupportedMechs").unwrap(), "admin.qd");
        assert!(client().as_bytes().len() < 512);
    }
}
