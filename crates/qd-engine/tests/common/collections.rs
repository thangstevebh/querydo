//! Collections and views made and dropped on a real server, in a database of their own for each
//! test: some of them look at what becomes of the database.

use std::sync::Arc;
use std::time::{Duration, Instant};

use bson::{Bson, Document, doc};
use qd_core::{CollectionKind, CollectionName, CollectionRefusal, ViewsOn};
use qd_engine::{
    AskedCollection, CollectionDropError, CollectionDropPlan, CollectionError, DocumentsHandle,
};
use qd_tunnel::testing::Proxy;

use crate::saves::{open, places};
use crate::server::{Admin, DATABASE, Server};

struct Trial {
    handle: DocumentsHandle,
    /// Another program.
    admin: Admin,
    database: String,
}

impl Trial {
    async fn new(server: Server, name: &str) -> Self {
        let database = format!("qd_collection_{name}");
        let mut admin = server.admin("root").await;
        admin.run(&database, doc! { "dropDatabase": 1 }).await;
        Self {
            handle: open(&server.config("root")).await,
            admin,
            database,
        }
    }

    fn name(&self, collection: &str) -> CollectionName {
        CollectionName::new(&*self.database, collection)
    }

    fn asked(&self, collection: &str) -> AskedCollection {
        AskedCollection {
            name: self.name(collection),
            server: "shop-dev".into(),
        }
    }

    async fn run(&mut self, command: Document) -> Document {
        self.admin.run(&self.database, command).await
    }

    async fn view(&mut self, name: &str, on: &str, stages: Vec<Document>) {
        self.run(doc! { "create": name, "viewOn": on, "pipeline": stages })
            .await;
    }

    async fn create(&self, collection: &str) -> Result<String, CollectionError> {
        let plan = self.handle.prepare_collection(self.asked(collection))?;
        let made = self.handle.create_collection(&plan).await?;
        Ok(made.told())
    }

    async fn review(&self, collection: &str) -> Arc<CollectionDropPlan> {
        let plan = self.handle.prepare_drop_collection(self.asked(collection));
        plan.await.unwrap_or_else(|error| panic!("{error}"))
    }

    async fn drop(&self, plan: &Arc<CollectionDropPlan>) -> Result<String, CollectionDropError> {
        let dropped = self.handle.drop_collection(plan, plan.name_to_type());
        Ok(dropped.await?.told())
    }

    /// As another program sees them, with the server's own.
    async fn names(&mut self) -> Vec<String> {
        let answer = self.run(doc! { "listCollections": 1, "nameOnly": true });
        let answer = answer.await;
        let cursor = answer.get_document("cursor").unwrap();
        let found = cursor.get_array("firstBatch").unwrap().iter();
        let name = |it: &Bson| {
            it.as_document()
                .unwrap()
                .get_str("name")
                .unwrap()
                .to_owned()
        };
        let mut names: Vec<_> = found.map(name).collect();
        names.sort();
        names
    }

    async fn is_there(&mut self) -> bool {
        let databases = self.handle.databases().await.unwrap();
        databases.contains(&self.database)
    }

    async fn end(mut self) {
        self.run(doc! { "dropDatabase": 1 }).await;
        self.handle.close().await.unwrap();
    }
}

/// Another program that writes in a collection, and is slow about it.
struct Hold {
    admin: Admin,
    database: String,
    writes: tokio::task::JoinHandle<Document>,
}

/// In the text of the command that is slow.
const SLOW: &str = "sleep(20000)";

impl Hold {
    async fn on(server: Server, name: &CollectionName) -> Self {
        let mut admin = server.admin("root").await;
        let new = doc! { "insert": &name.collection, "documents": [{ "_id": "held" }] };
        admin.run(&name.database, new).await;
        let mut writer = server.admin("root").await;
        let filter = doc! { "$where": format!("{SLOW}; return false") };
        let update = doc! {
            "update": &name.collection,
            "updates": [{ "q": filter, "u": { "$set": { "held": true } } }],
        };
        let database = name.database.clone();
        let writes = tokio::spawn(async move { writer.ask(&database, update).await });
        let mut hold = Self {
            admin,
            database: name.database.clone(),
            writes,
        };
        hold.until(|op| op.to_string().contains(SLOW)).await;
        hold
    }

    /// Resolves with the command in the database that `is` tells.
    async fn until(&mut self, is: impl Fn(&Document) -> bool) -> Document {
        let since = Instant::now();
        loop {
            let running = self.admin.running(&self.database).await;
            if let Some(op) = running.into_iter().find(&is) {
                return op;
            }
            assert!(since.elapsed() < Duration::from_secs(10), "it never began");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn until_waited_for(&mut self) {
        let waits = |op: &Document| {
            let command = op.get_document("command");
            command.is_ok_and(|command| command.contains_key("drop"))
                && op.get_bool("waitingForLock").is_ok_and(|waits| waits)
        };
        self.until(waits).await;
    }

    async fn end(mut self) {
        let op = self.until(|op| op.to_string().contains(SLOW)).await;
        let kill = doc! { "killOp": 1, "op": op.get("opid").unwrap() };
        self.admin.run("admin", kill).await;
        self.writes.await.unwrap();
    }
}

pub async fn a_collection_is_made_and_dropped(server: Server) {
    let mut trial = Trial::new(server, "made").await;
    let name = trial.name("returns");
    assert_eq!(
        trial.create("returns").await.unwrap(),
        format!("Created {name}.")
    );
    assert_eq!(trial.names().await, ["returns"]);
    let taken = trial.create("returns").await.unwrap_err();
    assert_eq!(
        taken.to_string(),
        "qd_collection_made already has a collection named returns."
    );
    trial.view("late", "returns", Vec::new()).await;
    let taken = trial.create("late").await.unwrap_err();
    assert_eq!(
        taken.to_string(),
        "qd_collection_made already has a view named late."
    );
    trial.run(doc! { "drop": "late" }).await;

    let documents: Vec<_> = (0..40).map(|n| doc! { "_id": n, "n": n }).collect();
    trial
        .run(doc! { "insert": "returns", "documents": documents })
        .await;
    let index = doc! { "key": { "n": 1 }, "name": "n_1" };
    trial
        .run(doc! { "createIndexes": "returns", "indexes": [index] })
        .await;
    let plan = trial.review("returns").await;
    let sizes = plan.sizes().unwrap();
    assert_eq!((sizes.documents, sizes.of_each_index.len()), (Some(40), 2));
    assert_eq!(plan.command(), "db.returns.drop()");
    assert_eq!(plan.views(), Some(&ViewsOn::default()));
    let refused = trial.handle.drop_collection(&plan, Some("Returns")).await;
    assert_eq!(
        refused.unwrap_err(),
        CollectionDropError::NameNotTyped("returns".into())
    );
    assert_eq!(trial.names().await, ["returns", "system.views"]);
    assert_eq!(trial.drop(&plan).await.unwrap(), format!("Dropped {name}."));
    assert_eq!(trial.names().await, ["system.views"]);
    trial.end().await;
}

/// Names that the core lets through are taken by the server, and the others are not.
pub async fn the_names_are_those_of_the_server(server: Server) {
    let mut trial = Trial::new(server, "names").await;
    let room = 255 - trial.database.len() - 1;
    let long = ["x".repeat(room), "x".repeat(room + 1)];
    let wide = ["ß".repeat(room / 2), "ß".repeat(room / 2 + 1)];
    let names = [
        "", "$", "$a", "a$b", "a$", ".", ".a", "a.", "a..b", "a.b", "a b", " a", "a\0b", "a/b",
        r"a\b", "a\"b", "it's", "*", "_a", "1", "system", "systems", "system.a", "ß", "日本", "😀",
        "drop", "stats", "a\nb",
    ];
    let names = names.into_iter().map(str::to_owned);
    let mut wrong = Vec::new();
    for name in names.chain(long).chain(wide) {
        let ours = trial.create(&name).await;
        let answer = trial
            .admin
            .ask(&trial.database, doc! { "create": &name })
            .await;
        let takes = answer.get("errmsg").is_none();
        if ours.is_ok() != takes {
            wrong.push(format!("{name:?}: {ours:?}, {answer}"));
        }
        if ours.is_ok() {
            let plan = trial.review(&name).await;
            trial.drop(&plan).await.unwrap();
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert_eq!(trial.names().await, Vec::<String>::new());
    trial.end().await;
}

/// Each view shows what the plan says of it once the collection is gone.
pub async fn views_are_as_the_plan_said(server: Server) {
    let mut trial = Trial::new(server, "views").await;
    for collection in ["orders", "customers", "returns"] {
        trial
            .run(doc! { "insert": collection, "documents": [{ "_id": 1, "customer": 1 }] })
            .await;
    }
    let lookup = |from: &str| {
        doc! { "$lookup": {
            "from": from, "localField": "customer", "foreignField": "customer", "as": "found",
        } }
    };
    trial
        .view("paid", "orders", vec![doc! { "$match": { "customer": 1 } }])
        .await;
    trial.view("a_paid_today", "paid", Vec::new()).await;
    trial
        .view("named", "orders", vec![lookup("customers")])
        .await;
    trial
        .view("spent", "customers", vec![lookup("orders")])
        .await;
    trial
        .view("both", "orders", vec![doc! { "$unionWith": "returns" }])
        .await;
    trial
        .view(
            "all",
            "returns",
            vec![doc! { "$unionWith": { "coll": "paid" } }],
        )
        .await;
    trial
        .view(
            "facets",
            "orders",
            vec![doc! { "$facet": { "n": [{ "$count": "n" }] } }],
        )
        .await;
    trial.view("apart", "customers", Vec::new()).await;

    let views = [
        "paid",
        "a_paid_today",
        "named",
        "spent",
        "both",
        "all",
        "facets",
        "apart",
    ];
    let mut shown = Vec::new();
    for round in 0..2 {
        if round == 1 {
            let plan = trial.review("orders").await;
            let on = plan.views().unwrap();
            assert_eq!(on.emptied, ["a_paid_today", "named", "paid"]);
            assert_eq!(on.reading, ["all", "both", "facets", "spent"]);
            assert!(!plan.takes_the_database());
            assert!(!trial.review("paid").await.is_on_nothing());
            trial.drop(&plan).await.unwrap();
            assert!(trial.review("paid").await.is_on_nothing());
            assert!(!trial.review("a_paid_today").await.is_on_nothing());
        }
        let mut now = Vec::new();
        for view in views {
            let answer = trial.run(doc! { "find": view }).await;
            let cursor = answer.get_document("cursor").unwrap();
            now.push(cursor.get_array("firstBatch").unwrap().clone());
        }
        shown.push(now);
    }
    for (at, view) in views.into_iter().enumerate() {
        let (before, after) = (&shown[0][at], &shown[1][at]);
        assert!(!before.is_empty(), "{view}");
        match view {
            "paid" | "a_paid_today" | "named" => assert!(after.is_empty(), "{view}"),
            "apart" => assert_eq!(before, after),
            _ => assert!(!after.is_empty() && before != after, "{view}: {after:?}"),
        }
    }
    trial.end().await;
}

/// The database is gone when the plan said so, and only then.
pub async fn a_database_goes_with_its_last_collection(server: Server) {
    let mut trial = Trial::new(server, "last").await;
    trial.create("a").await.unwrap();
    trial.create("b").await.unwrap();
    for (collection, last) in [("a", false), ("b", true)] {
        let plan = trial.review(collection).await;
        assert_eq!(plan.takes_the_database(), last);
        trial.drop(&plan).await.unwrap();
        assert_eq!(trial.is_there().await, !last);
    }
    // What the server keeps of a view stays when the view is gone.
    trial.create("a").await.unwrap();
    trial.view("v", "a", Vec::new()).await;
    for name in ["v", "a"] {
        let plan = trial.review(name).await;
        assert_eq!(plan.is_view(), name == "v");
        assert_eq!(plan.name_to_type(), (name == "a").then_some("a"));
        assert!(!plan.takes_the_database());
        trial.drop(&plan).await.unwrap();
        assert!(trial.is_there().await);
    }
    assert_eq!(trial.names().await, ["system.views"]);
    trial.end().await;
}

pub async fn another_one_of_the_name_stays(server: Server) {
    let mut trial = Trial::new(server, "replaced").await;
    let replaced = format!(
        "{} is not as you reviewed it: someone replaced it. Nothing was dropped.",
        trial.name("orders")
    );
    // From a collection or a view to another collection or view.
    for (then, now) in [(false, false), (true, false), (false, true), (true, true)] {
        trial.run(doc! { "create": "sales" }).await;
        match then {
            true => trial.view("orders", "sales", Vec::new()).await,
            false => _ = trial.run(doc! { "create": "orders" }).await,
        }
        let plan = trial.review("orders").await;
        trial.run(doc! { "drop": "orders" }).await;
        match now {
            true => {
                let stages = vec![doc! { "$match": { "status": "open" } }];
                trial.view("orders", "sales", stages).await;
            }
            false => {
                let new = doc! { "insert": "orders", "documents": [{ "_id": 1 }] };
                trial.run(new).await;
            }
        }
        let end = trial.drop(&plan).await.unwrap_err();
        assert_eq!(end.to_string(), replaced);
        assert!(trial.names().await.contains(&"orders".to_owned()));

        // One with more options than before is the same.
        let plan = trial.review("orders").await;
        if !now {
            let rule = doc! { "collMod": "orders", "validator": { "n": { "$gte": 0 } } };
            trial.run(rule).await;
        }
        trial.drop(&plan).await.unwrap();
        let plan = trial.review("sales").await;
        trial.drop(&plan).await.unwrap();
        let gone = trial.handle.prepare_drop_collection(trial.asked("orders"));
        assert_eq!(
            gone.await.unwrap_err(),
            CollectionDropError::Gone(trial.name("orders"))
        );
    }
    trial.end().await;
}

/// The connection ends while the server waits for another program, and before it is asked.
pub async fn a_lost_connection_is_told_by_what_is_left(server: Server) {
    let mut trial = Trial::new(server, "lost").await;
    let config = server.config("root");
    let upstream = (config.host.clone().unwrap(), config.port.unwrap());
    let proxy = Proxy::start(upstream).await;
    let mut through = config.clone();
    through.port = Some(proxy.port());
    let direct = std::mem::replace(&mut trial.handle, open(&through).await);
    trial.create("orders").await.unwrap();
    let plan = trial.review("orders").await;
    let mut held = Hold::on(server, &trial.name("orders")).await;
    let end = trial.handle.drop_collection(&plan, Some("orders"));
    let end = tokio::spawn(end);
    held.until_waited_for().await;
    proxy.cut();
    let end = tokio::time::timeout(Duration::from_secs(20), end).await;
    let end = end.unwrap().unwrap().unwrap_err();
    held.end().await;
    assert_eq!(end, CollectionDropError::Lost(trial.name("orders")));
    // The server does not come back to it.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(trial.names().await, ["orders"]);
    trial.handle = direct;
    trial.end().await;
}

/// Another program holds the collection: the server gives up by itself, and nothing is dropped.
pub async fn one_that_is_in_use_is_not_waited_for_long(server: Server) {
    let trial = Trial::new(server, "held").await;
    trial.create("orders").await.unwrap();
    let plan = trial.review("orders").await;
    let held = Hold::on(server, &trial.name("orders")).await;
    let since = Instant::now();
    let end = trial.drop(&plan).await.unwrap_err();
    assert!(since.elapsed() < Duration::from_secs(9), "{end}");
    let CollectionDropError::Refused { refusal, .. } = &end else {
        panic!("{end}");
    };
    assert_eq!(*refusal, CollectionRefusal::Busy);
    held.end().await;
    let plan = trial.review("orders").await;
    trial.drop(&plan).await.unwrap();
    trial.end().await;
}

/// The server gives up what it makes of a collection that goes, however long that would take.
pub async fn an_index_being_built_goes_too(server: Server) {
    let mut trial = Trial::new(server, "building").await;
    let fill = places("orders");
    trial
        .run(doc! { "aggregate": 1, "pipeline": fill, "cursor": {} })
        .await;
    let (database, mut other) = (trial.database.clone(), server.admin("root").await);
    let index = doc! { "key": { "at": "2dsphere" }, "name": "at_2dsphere" };
    let build = doc! { "createIndexes": "orders", "indexes": [index] };
    let built = tokio::spawn(async move { other.ask(&database, build).await });
    let name = trial.name("orders");
    let since = Instant::now();
    while trial.handle.building(&name).await.unwrap().is_empty() {
        assert!(since.elapsed() < Duration::from_secs(20), "it never began");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let plan = trial.review("orders").await;
    let building: Vec<_> = plan.building().iter().map(|it| &*it.name).collect();
    assert_eq!(building, ["at_2dsphere"]);
    let since = Instant::now();
    let told = trial.drop(&plan).await.unwrap();
    assert!(since.elapsed() < Duration::from_secs(5));
    assert_eq!(told, format!("Dropped {name}."));
    assert_eq!(trial.names().await, Vec::<String>::new());
    let answer = built.await.unwrap();
    assert!(answer.get_f64("ok").is_ok_and(|ok| ok < 1.0), "{answer}");
    trial.end().await;
}

pub async fn who_may_only_read_is_told(server: Server) {
    let mut trial = Trial::new(server, "rights").await;
    let of = |collection: &str| AskedCollection {
        name: CollectionName::new(DATABASE, collection),
        server: "shop-dev".into(),
    };
    trial
        .admin
        .ask(DATABASE, doc! { "drop": "collection_rights" })
        .await;
    let create = doc! { "create": "collection_rights" };
    trial.admin.run(DATABASE, create).await;
    let reader = open(&server.config("qd_read")).await;
    let plan = reader.prepare_collection(of("collection_new")).unwrap();
    assert_eq!(
        reader
            .create_collection(&plan)
            .await
            .unwrap_err()
            .to_string(),
        "The collection was not created: this user may not create collections of qd_test on this \
         server."
    );
    let plan = reader.prepare_drop_collection(of("collection_rights"));
    let plan = plan.await.unwrap();
    assert!(!plan.takes_the_database());
    let end = reader.drop_collection(&plan, Some("collection_rights"));
    assert_eq!(
        end.await.unwrap_err().to_string(),
        "qd_test.collection_rights was not dropped: this user may not drop collections of qd_test \
         on this server."
    );
    reader.close().await.unwrap();
    trial
        .admin
        .run(DATABASE, doc! { "drop": "collection_rights" })
        .await;
    trial.end().await;
}

pub async fn a_time_series_is_left_alone(server: Server) {
    let mut trial = Trial::new(server, "series").await;
    trial
        .run(doc! { "create": "visits", "timeseries": { "timeField": "at" } })
        .await;
    trial
        .run(doc! { "create": "a", "capped": true, "size": 4096 })
        .await;
    let series = trial.handle.prepare_drop_collection(trial.asked("visits"));
    assert_eq!(
        series.await.unwrap_err().to_string(),
        "Can't drop a collection: visits is a time series collection."
    );
    let plan = trial.review("a").await;
    assert_eq!(*plan.kind(), CollectionKind::Collection);
    assert!(!plan.takes_the_database());
    trial.drop(&plan).await.unwrap();
    assert!(trial.names().await.contains(&"visits".to_owned()));
    trial.end().await;
}
