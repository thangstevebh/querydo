//! The tools on Qdrant: against the fake server of the driver's tests, which records every request,
//! and the real one of `docker/compose.yml`. No request reads a point.

mod common;
#[allow(dead_code)]
#[path = "../../qd-driver-qdrant/tests/common/fake.rs"]
mod fake;
#[allow(dead_code)]
#[path = "../../qd-engine/tests/common/qdrant.rs"]
mod qdrant;

use common::{Saved, ask, check, describe};
use fake::{Data, Fake, fake as fake_server};
use qd_core::ConnectionConfig;
use qd_engine::{Engine, Settings};
use qd_mcp::{Outcome, Tools};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};

const LAST_LINE: &str = "  Payload keys without an index are not listed: finding them needs \
                         reading points, which querydo does not do for agents.";

fn engine() -> Engine {
    Engine::with_default_drivers(Settings::default())
}

fn vectors(fake: &Fake) -> (Saved, Tools) {
    let saved = Saved::new();
    let (config, key) = ConnectionConfig::from_url(&fake.url()).unwrap();
    saved.add("vectors", &config, key.as_ref());
    let tools = saved.tools(engine(), &["vectors"]);
    (saved, tools)
}

async fn find(tools: &Tools, more: Value) -> qd_mcp::Answer {
    let mut given = json!({ "connection": "vectors" });
    given
        .as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    ask(tools, "find_objects", given).await
}

#[tokio::test(flavor = "multi_thread")]
async fn collections_are_shown_and_no_point_is_read() {
    let mut data = Data::new(2_500);
    data.max_limit = Some(100);
    data.vectors = json!({
        "image": { "size": 512, "distance": "Cosine" },
        "text": { "size": 128, "distance": "Dot", "multivector_config": { "comparator": "max_sim" } },
    });
    data.indexes = json!({ "title": { "data_type": "keyword", "points": 1 } });
    let fake = fake_server(data).await;
    let (saved, tools) = vectors(&fake);

    let listed = ask(&tools, "list_connections", json!({})).await;
    assert_eq!(listed.text, "vectors (Qdrant)");
    let checked = check(&tools, "vectors", "select 1").await;
    assert_eq!(checked.outcome, Outcome::NotChecked);
    assert!(fake.seen().is_empty(), "neither opens the connection");

    let all = find(&tools, json!({})).await;
    assert_eq!(all.text, "collections:\na b#\nproducts\nz");
    let part = find(&tools, json!({ "name": "PROD" })).await;
    assert_eq!(part.text, "collections:\nproducts");
    let none = find(&tools, json!({ "name": "product_s" })).await;
    assert_eq!(
        none.text,
        "no collection has \"product_s\" in its name; the nearest: products"
    );
    let schema = find(&tools, json!({ "schema": "public" })).await;
    assert_eq!(schema.outcome, Outcome::Error);

    let described = describe(&tools, "vectors", &["a b#", "prodcts"]).await;
    assert_eq!(described.outcome, Outcome::Ok);
    assert_eq!(
        described.text,
        format!(
            "collection a b#\n\
             \x20 about 2500 points\n\
             \x20 at most 100 points per request\n\
             \x20 vector image, 512 dimensions, Cosine\n\
             \x20 vector text, 128 dimensions, Dot, several per point\n\
             \x20 payload index rank (integer)\n\
             \x20 payload index title (keyword)\n\
             {LAST_LINE}\n\
             no collection `prodcts`; the nearest: products"
        )
    );
    let missing = describe(&tools, "vectors", &["prodcts"]).await;
    assert_eq!(missing.outcome, Outcome::Error);

    let seen = fake.seen();
    assert!(!seen.is_empty());
    for request in &seen {
        let parts: Vec<&str> = request.path.split('/').collect();
        let structure = matches!(
            parts.as_slice(),
            ["", ""] | ["", "collections"] | ["", "collections", _]
        );
        assert!(
            request.method == "GET" && structure && request.body.is_empty(),
            "{} {}",
            request.method,
            request.path
        );
    }
    let log = std::fs::read_to_string(saved.log_path()).unwrap();
    assert!(!log.contains("k3y"), "{log}");
    tools.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_real_server_shows_the_same() {
    let (config, secrets) = qdrant::settings();
    let handle = engine()
        .open_points(&config, &secrets)
        .await
        .unwrap_or_else(|error| panic!("{error}; start Qdrant with docker compose"));
    qdrant::ensure(&handle).await;
    handle.close().await.unwrap();

    let saved = Saved::new();
    saved.add("vectors", &config, secrets.database.as_ref());
    let wrong = "wrong-hunter2";
    saved.add("wrong", &config, Some(&SecretString::from(wrong)));
    let tools = saved.tools(engine(), &["vectors", "wrong"]);
    let listed = find(&tools, json!({ "name": qdrant::NAME })).await;
    assert_eq!(listed.text, format!("collections:\n{}", qdrant::NAME));
    let described = describe(&tools, "vectors", &[qdrant::NAME]).await;
    assert_eq!(
        described.text,
        format!(
            "collection {}\n  about {} points\n  vector (no name), 4 dimensions, Cosine\n  \
             payload index n (integer)\n{LAST_LINE}",
            qdrant::NAME,
            qdrant::POINTS
        )
    );
    let refused = describe(&tools, "wrong", &[qdrant::NAME]).await;
    assert_eq!(refused.outcome, Outcome::Error);
    assert!(
        refused
            .text
            .contains("The server refused the saved API key. Ask the user to save a new one"),
        "{}",
        refused.text
    );
    let log = std::fs::read_to_string(saved.log_path()).unwrap();
    for text in [&listed.text, &described.text, &refused.text, &log] {
        assert!(!text.contains(wrong), "{text}");
        let key = secrets.database.as_ref().unwrap();
        // The key is also how the names of the test collections start.
        let text = text.replace(qdrant::NAME, "");
        assert!(!text.contains(key.expose_secret()), "{text}");
    }
    tools.close().await;
}
