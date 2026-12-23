//! The shared driver and metadata suites against SQLite files in a temp folder.

mod common;

use common::SqliteTarget;

qd_driver::conformance_tests!(SqliteTarget::new());
qd_driver::introspector_tests!(SqliteTarget::new());
