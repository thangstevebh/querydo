//! The shared driver and metadata suites against SQL Server 2019 and 2025, the version matrix.
//! Ignored by default: start one with
//! `docker compose -f docker/compose.yml --profile matrix up -d --wait sqlserver-2019`, then run
//! `cargo test -p qd-driver-sqlserver --test matrix -- --ignored sqlserver_2019`.

mod common;

macro_rules! version {
    ($module:ident, $server:ident, $version:literal) => {
        mod $module {
            use crate::common::{Server, SqlServerTarget};

            qd_driver::conformance_tests!(
                #[ignore = "version matrix"]
                SqlServerTarget::new(Server::$server)
            );
            qd_driver::introspector_tests!(
                #[ignore = "version matrix"]
                SqlServerTarget::new(Server::$server)
            );

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn ddl_recreates_each_relation() {
                crate::common::ddl_round_trip(Server::$server).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn reserved_words_are_refused() {
                crate::common::reserved_words_are_refused(Server::$server).await;
            }

            #[tokio::test(flavor = "multi_thread")]
            #[ignore = "version matrix"]
            async fn runs_the_expected_version() {
                let session = Server::$server.connect().await;
                assert_eq!(session.server().product, "SQL Server");
                let version = session.server().version.clone();
                assert!(version.starts_with($version), "{version}");
                session.close().await.unwrap();
            }
        }
    };
}

version!(sqlserver_2019, SqlServer2019, "15.0.");
version!(sqlserver_2025, SqlServer2025, "17.0.");

/// The types new in 2025 reach a client that does not announce them as `nvarchar(max)` text.
mod sqlserver_2025_types {
    use qd_core::Value;
    use qd_driver::Outcome;
    use qd_driver_sqlserver::SqlServerDriver;

    use crate::common::{Server, exec, run};

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "version matrix"]
    async fn json_and_vector_are_text() {
        let mut session = Server::SqlServer2025.connect().await;
        exec(
            session.as_mut(),
            "create table #qd_new_types (j json, v vector(3))",
        )
        .await;
        exec(
            session.as_mut(),
            "insert into #qd_new_types values (N'{\"k\": [1, 2.5, null], \"ẅ\": true}', \
             N'[1, 2.5, -3]')",
        )
        .await;
        let (outcome, rows) = run(session.as_mut(), "select j, v from #qd_new_types")
            .await
            .unwrap();
        let Outcome::Rows { columns } = outcome else {
            panic!("expected rows");
        };
        let types: Vec<&str> = columns.iter().map(|c| c.type_name.as_str()).collect();
        assert_eq!(types, ["nvarchar(max)", "nvarchar(max)"]);
        match rows.as_slice() {
            [row] => match row.as_slice() {
                [Value::Text(json), Value::Text(vector)] => {
                    assert!(json.contains("\"ẅ\":true"), "{json}");
                    assert!(vector.starts_with('['), "{vector}");
                }
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
        session.close().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "version matrix"]
    async fn the_catalog_names_json_and_vector() {
        let mut session = Server::SqlServer2025.connect().await;
        exec(session.as_mut(), "drop table if exists dbo.qd_new_types").await;
        exec(
            session.as_mut(),
            "create table dbo.qd_new_types (j json not null, v vector(3), w vector(1998))",
        )
        .await;
        let introspector = qd_driver::Driver::introspector(&SqlServerDriver::new());
        let columns = introspector
            .columns(session.as_mut(), "dbo", &["qd_new_types"])
            .await
            .unwrap();
        let types: Vec<&str> = columns["qd_new_types"]
            .iter()
            .map(|c| c.type_name.as_str())
            .collect();
        assert_eq!(types, ["json", "vector(3)", "vector(1998)"]);
        let ddl = introspector
            .ddl(session.as_mut(), "dbo", "qd_new_types")
            .await
            .unwrap()
            .unwrap();
        exec(session.as_mut(), "drop table dbo.qd_new_types").await;
        for statement in qd_sql::split(&ddl, qd_core::DbKind::SqlServer) {
            exec(session.as_mut(), statement.text(&ddl)).await;
        }
        let again = introspector
            .ddl(session.as_mut(), "dbo", "qd_new_types")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(again, ddl);
        assert!(ddl.contains("[v] vector(3) null"), "{ddl}");
        exec(session.as_mut(), "drop table dbo.qd_new_types").await;
        session.close().await.unwrap();
    }
}
