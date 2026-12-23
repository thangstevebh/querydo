//! The shared driver suite through the SSH server of `docker/compose.yml`, cancel included:
//! `KILL QUERY` goes over a second connection, through the tunnel too.

mod common;

mod mysql {
    use crate::common::{MySqlTarget, Server};

    qd_driver::conformance_tests!(MySqlTarget::through_ssh(Server::MySql).await);
}

mod mariadb {
    use crate::common::{MySqlTarget, Server};

    qd_driver::conformance_tests!(MySqlTarget::through_ssh(Server::MariaDb).await);
}
