#![allow(dead_code)]

pub mod dns;
pub mod fake;
pub mod javascript;
pub mod server;
pub mod text;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use bson::{Document, RawDocument};
use qd_core::{CollectionName, DocumentBytes, DocumentOrder, DocumentQuery, DocumentRead, Error};
use qd_driver::{DocumentSession, OpenPath, Path, Paths};

/// Names a client cannot look up, each with the port of this computer it leads to. Every name
/// asked for is written down.
#[derive(Default)]
pub struct Names {
    to: HashMap<(String, u16), u16>,
    pub asked: Mutex<Vec<String>>,
}

impl Names {
    pub fn new<const N: usize>(to: [(&str, u16); N]) -> Arc<Self> {
        let to = to.map(|(name, port)| ((name.to_owned(), 27017), port));
        Arc::new(Self {
            to: to.into(),
            asked: Mutex::default(),
        })
    }
}

struct Way(u16);

impl Path for Way {
    fn address(&self) -> (&str, u16) {
        ("127.0.0.1", self.0)
    }
}

impl Paths for Names {
    fn open<'a>(&'a self, host: &'a str, port: u16) -> OpenPath<'a> {
        self.asked.lock().unwrap().push(format!("{host}:{port}"));
        let to = self.to.get(&(host.to_owned(), port)).copied();
        let to = to.or_else(|| (host == "127.0.0.1").then_some(port));
        Box::pin(async move {
            match to {
                Some(port) => Ok(Box::new(Way(port)) as Box<dyn Path>),
                None => Err(Error::Connect {
                    kind: qd_core::ConnectErrorKind::Network,
                    message: "no address found".into(),
                }),
            }
        })
    }
}

pub fn bytes(document: &Document) -> DocumentBytes {
    DocumentBytes(document.to_vec().unwrap())
}

pub fn find(filter: Document) -> DocumentQuery {
    DocumentQuery {
        read: DocumentRead::Find {
            filter: Some(bytes(&filter)),
            order: Vec::new(),
        },
        limit: None,
    }
}

pub fn sorted(filter: Document, order: &[(&[&str], bool)]) -> DocumentQuery {
    let order = order.iter().map(|(path, descending)| DocumentOrder {
        path: path.iter().map(|key| (*key).to_owned()).collect(),
        descending: *descending,
    });
    DocumentQuery {
        read: DocumentRead::Find {
            filter: Some(bytes(&filter)),
            order: order.collect(),
        },
        limit: None,
    }
}

pub fn pipeline(stages: &[Document]) -> DocumentQuery {
    DocumentQuery {
        read: DocumentRead::Pipeline(stages.iter().map(bytes).collect()),
        limit: None,
    }
}

/// Everything `query` gives, first 200 documents and then 1,000 at a time.
pub async fn read_all(
    session: &mut dyn DocumentSession,
    name: &CollectionName,
    query: &DocumentQuery,
) -> qd_core::Result<Vec<Document>> {
    session.read(name, query, 200).await?;
    let mut all = Vec::new();
    loop {
        let batch = session.next_batch(1_000).await?;
        if batch.is_empty() {
            session.end_read().await?;
            return Ok(all);
        }
        all.extend(batch.iter().map(|document| {
            Document::try_from(RawDocument::from_bytes(document).unwrap().to_owned()).unwrap()
        }));
    }
}
