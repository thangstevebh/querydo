//! The shared driver and metadata suites against the older MySQL and MariaDB versions of the
//! matrix. Ignored by default: start them with
//! `docker compose -f docker/compose.yml --profile matrix up -d --wait`, then run
//! `cargo test --workspace --test matrix -- --ignored`.

mod common;

macro_rules! version {
    ($module:ident, $server:ident, $product:literal, $version:literal) => {
        mod $module {
            use crate::common::{MySqlTarget, Server};

            qd_driver::conformance_tests!(
                #[ignore = "version matrix"]
                MySqlTarget::new(Server::$server)
            );
            qd_driver::introspector_tests!(
                #[ignore = "version matrix"]
                MySqlTarget::new(Server::$server)
            );

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn ddl_recreates_each_relation() {
                crate::common::ddl_round_trip(Server::$server).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn every_reserved_word_is_in_the_list() {
                let mut session = Server::$server.connect().await;
                let reserved = crate::common::reserved_words(session.as_mut()).await;
                let missing: Vec<_> = reserved
                    .iter()
                    .filter(|word| !qd_sql::is_reserved(word, qd_core::DbKind::MySql))
                    .collect();
                assert!(missing.is_empty(), "{missing:?}");
                session.close().await.unwrap();
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn runs_the_expected_version() {
                let session = Server::$server.connect().await;
                assert_eq!(session.server().product, $product);
                let version = session.server().version.clone();
                assert!(version.starts_with($version), "{version}");
                session.close().await.unwrap();
            }
        }
    };
}

version!(mysql_8_0, MySql80, "MySQL", "8.0.");
version!(mariadb_10_11, MariaDb1011, "MariaDB", "10.11.");
