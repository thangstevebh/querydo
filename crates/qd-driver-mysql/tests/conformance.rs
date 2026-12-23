//! The shared driver and metadata suites against the test MySQL and MariaDB.

mod common;

mod mysql {
    use crate::common::{MySqlTarget, Server};

    qd_driver::conformance_tests!(MySqlTarget::new(Server::MySql));
    qd_driver::introspector_tests!(MySqlTarget::new(Server::MySql));
}

mod mariadb {
    use crate::common::{MySqlTarget, Server};

    qd_driver::conformance_tests!(MySqlTarget::new(Server::MariaDb));
    qd_driver::introspector_tests!(MySqlTarget::new(Server::MariaDb));
}
