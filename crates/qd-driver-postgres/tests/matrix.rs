//! The shared driver and metadata suites against the older PostgreSQL versions of the matrix.
//! Ignored by default: start them with
//! `docker compose -f docker/compose.yml --profile matrix up -d --wait`, then run
//! `cargo test --workspace --test matrix -- --ignored`.

mod common;

macro_rules! version {
    ($module:ident, $version:literal) => {
        mod $module {
            use qd_driver::conformance::Target;

            use crate::common::{PostgresTarget, matrix_url};

            qd_driver::conformance_tests!(
                #[ignore = "version matrix"]
                PostgresTarget::at(&matrix_url($version))
            );
            qd_driver::introspector_tests!(
                #[ignore = "version matrix"]
                PostgresTarget::at(&matrix_url($version))
            );

            #[tokio::test]
            #[ignore = "version matrix"]
            async fn ddl_recreates_each_relation() {
                crate::common::ddl_round_trip(&PostgresTarget::at(&matrix_url($version))).await;
            }

            /// Older versions have fewer keywords; whatever they quote, `quote_identifier` quotes.
            #[tokio::test]
            #[ignore = "version matrix"]
            async fn quotes_every_name_the_server_quotes() {
                let target = PostgresTarget::at(&matrix_url($version));
                let mut session = target
                    .driver()
                    .connect(&target.config(), target.secret().as_ref())
                    .await
                    .unwrap();
                let missed: Vec<_> =
                    crate::common::quoting_differences(session.as_mut(), &crate::common::ODD_NAMES)
                        .await
                        .into_iter()
                        .filter(|(name, server, _)| server != name)
                        .collect();
                assert!(missed.is_empty(), "(name, server, ours): {missed:?}");
                session.close().await.unwrap();
            }

            #[tokio::test]
            #[ignore = "version matrix"]
            async fn runs_the_expected_version() {
                let target = PostgresTarget::at(&matrix_url($version));
                let session = target
                    .driver()
                    .connect(&target.config(), target.secret().as_ref())
                    .await
                    .expect("start the matrix with `docker compose --profile matrix up -d --wait`");
                let version = session.server().version.clone();
                assert!(
                    version.starts_with(concat!(stringify!($version), ".")),
                    "{version}"
                );
                session.close().await.unwrap();
            }
        }
    };
}

version!(postgres_13, 13);
version!(postgres_14, 14);
version!(postgres_15, 15);
version!(postgres_16, 16);
version!(postgres_17, 17);
