use crate::{DbKind, TlsMode};

/// What a connection reaches: a SQL database, read and written through statements of its
/// [`DbKind`], or a store with requests of its own. Code that writes statements takes the
/// [`DbKind`] out with [`sql`](Self::sql) where it starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Database {
    Sql(DbKind),
    /// A vector database, read through its HTTP API only.
    Qdrant,
}

impl Database {
    pub const ALL: [Self; 5] = [
        Self::Sql(DbKind::Postgres),
        Self::Sql(DbKind::MySql),
        Self::Sql(DbKind::Sqlite),
        Self::Sql(DbKind::SqlServer),
        Self::Qdrant,
    ];

    /// `None` for a database that takes no SQL.
    pub fn sql(self) -> Option<DbKind> {
        match self {
            Self::Sql(kind) => Some(kind),
            Self::Qdrant => None,
        }
    }

    pub fn products(self) -> &'static [&'static str] {
        match self {
            Self::Sql(kind) => kind.products(),
            Self::Qdrant => &["Qdrant"],
        }
    }

    pub fn name(self) -> &'static str {
        self.products()[0]
    }

    /// The schemes of its URLs, the one [`ConnectionConfig::to_url`](crate::ConnectionConfig::to_url)
    /// writes first.
    pub fn schemes(self) -> &'static [&'static str] {
        match self {
            Self::Sql(kind) => kind.schemes(),
            Self::Qdrant => &["qdrant"],
        }
    }

    pub fn from_scheme(scheme: &str) -> Option<Self> {
        DbKind::from_scheme(scheme)
            .map(Self::Sql)
            .or_else(|| (scheme == "qdrant").then_some(Self::Qdrant))
    }

    /// How a connection gets there and logs in.
    pub fn reach(self) -> Reach {
        match self {
            Self::Sql(DbKind::Postgres) => POSTGRES,
            Self::Sql(DbKind::MySql) => MYSQL,
            Self::Sql(DbKind::Sqlite) => SQLITE,
            Self::Sql(DbKind::SqlServer) => SQL_SERVER,
            Self::Qdrant => QDRANT,
        }
    }
}

impl From<DbKind> for Database {
    fn from(kind: DbKind) -> Self {
        Self::Sql(kind)
    }
}

impl PartialEq<DbKind> for Database {
    fn eq(&self, kind: &DbKind) -> bool {
        self.sql() == Some(*kind)
    }
}

/// How a connection gets to a database and logs in: what the connection dialog asks for, and a
/// URL holds. What the database does once connected is [`Capabilities`](crate::Capabilities).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reach {
    pub reached_by: ReachedBy,
    /// `None` for a file.
    pub default_port: Option<u16>,
    /// The TLS modes its drivers offer: SQL Server has no mode that skips only the name, and none
    /// that falls back to no TLS.
    pub tls_modes: &'static [TlsMode],
    /// A connection can show a client certificate (none for SQL Server).
    pub client_certificate: bool,
    /// The login is encrypted even with TLS off.
    pub encrypts_login: bool,
    /// A connection that names no database opens the one its login has.
    pub login_has_database: bool,
    /// A connection may name a database of the server. A file is one, and Qdrant has only
    /// collections.
    pub names_database: bool,
    pub login: Login,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReachedBy {
    /// A host and a port, with a login, and through SSH or TLS when asked.
    Server,
    /// A path on this machine: no login, SSH or TLS.
    File,
}

/// What a connection logs in with. The secret, if any, is kept where a password is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    /// A user name and a password.
    Password,
    /// A key in place of the password, and no user name.
    ApiKey,
    Nothing,
}

const POSTGRES: Reach = Reach {
    reached_by: ReachedBy::Server,
    default_port: Some(5432),
    tls_modes: &TlsMode::ALL,
    client_certificate: true,
    encrypts_login: false,
    login_has_database: false,
    names_database: true,
    login: Login::Password,
};

const MYSQL: Reach = Reach {
    default_port: Some(3306),
    ..POSTGRES
};

const SQLITE: Reach = Reach {
    reached_by: ReachedBy::File,
    default_port: None,
    tls_modes: &[],
    client_certificate: false,
    encrypts_login: false,
    login_has_database: false,
    names_database: false,
    login: Login::Nothing,
};

const SQL_SERVER: Reach = Reach {
    reached_by: ReachedBy::Server,
    default_port: Some(1433),
    tls_modes: &[TlsMode::Disable, TlsMode::Require, TlsMode::VerifyFull],
    client_certificate: false,
    encrypts_login: true,
    login_has_database: true,
    names_database: true,
    login: Login::Password,
};

/// No Prefer: a port of a Qdrant server takes TLS or plain HTTP, and nothing settles which first.
/// Without TLS the key goes in the clear, as a SQL password does.
const QDRANT: Reach = Reach {
    reached_by: ReachedBy::Server,
    default_port: Some(6333),
    tls_modes: &[
        TlsMode::Disable,
        TlsMode::Require,
        TlsMode::VerifyCa,
        TlsMode::VerifyFull,
    ],
    client_certificate: false,
    encrypts_login: false,
    login_has_database: false,
    names_database: false,
    login: Login::ApiKey,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConnectionConfig;

    #[test]
    fn every_sql_database_is_one_and_in_the_order_of_its_kinds() {
        let sql: Vec<DbKind> = Database::ALL.iter().filter_map(|db| db.sql()).collect();
        assert_eq!(sql, DbKind::ALL);
        for kind in DbKind::ALL {
            let database = Database::from(kind);
            assert_eq!(database, kind);
            assert_eq!(database.products(), kind.products());
            assert_eq!(database.name(), kind.name());
            assert_eq!(database.schemes(), kind.schemes());
            for scheme in kind.schemes() {
                assert_eq!(Database::from_scheme(scheme), Some(database));
            }
        }
        assert_eq!(
            Database::from_scheme("postgresql"),
            Some(DbKind::Postgres.into())
        );
        assert_eq!(
            Database::from_scheme("mssql"),
            Some(DbKind::SqlServer.into())
        );
        assert_eq!(Database::from_scheme("http"), None);
    }

    #[test]
    fn qdrant_takes_no_sql_and_equals_no_kind() {
        assert_eq!(Database::Qdrant.sql(), None);
        assert_eq!(Database::Qdrant.name(), "Qdrant");
        assert_eq!(Database::from_scheme("qdrant"), Some(Database::Qdrant));
        assert_eq!(Database::from_scheme("Qdrant"), None);
        for kind in DbKind::ALL {
            assert_ne!(Database::Qdrant, kind);
        }
        for database in Database::ALL {
            assert_eq!(database.products().len(), database.schemes().len());
        }
    }

    /// Each field for PostgreSQL, MySQL and MariaDB, SQLite, SQL Server, then Qdrant, written out
    /// by hand.
    #[test]
    fn the_table_is_what_each_database_does_and_qdrant() {
        fn row<T>(field: impl Fn(Reach) -> T) -> [T; 5] {
            Database::ALL.map(|database| field(database.reach()))
        }
        use ReachedBy::{File, Server};

        assert_eq!(
            row(|reach| reach.reached_by),
            [Server, Server, File, Server, Server]
        );
        assert_eq!(
            row(|reach| reach.default_port),
            [Some(5432), Some(3306), None, Some(1433), Some(6333)]
        );
        assert_eq!(
            row(|reach| reach.tls_modes),
            [
                &TlsMode::ALL[..],
                &TlsMode::ALL[..],
                &[],
                &[TlsMode::Disable, TlsMode::Require, TlsMode::VerifyFull],
                &[
                    TlsMode::Disable,
                    TlsMode::Require,
                    TlsMode::VerifyCa,
                    TlsMode::VerifyFull
                ],
            ]
        );
        assert_eq!(
            row(|reach| reach.client_certificate),
            [true, true, false, false, false]
        );
        for only_sql_server in [
            row(|reach| reach.encrypts_login),
            row(|reach| reach.login_has_database),
        ] {
            assert_eq!(only_sql_server, [false, false, false, true, false]);
        }
        assert_eq!(
            row(|reach| reach.names_database),
            [true, true, false, true, false]
        );
        assert_eq!(
            row(|reach| reach.login),
            [
                Login::Password,
                Login::Password,
                Login::Nothing,
                Login::Password,
                Login::ApiKey
            ]
        );
    }

    #[test]
    fn a_file_has_no_port_tls_certificate_or_login_and_a_server_has_a_port() {
        for database in Database::ALL {
            let reach = database.reach();
            match reach.reached_by {
                ReachedBy::File => {
                    assert_eq!(reach.default_port, None, "{database:?}");
                    assert!(reach.tls_modes.is_empty(), "{database:?}");
                    assert!(!reach.client_certificate, "{database:?}");
                    assert!(!reach.names_database, "{database:?}");
                    assert_eq!(reach.login, Login::Nothing, "{database:?}");
                }
                ReachedBy::Server => {
                    assert!(reach.default_port.is_some(), "{database:?}");
                    assert!(
                        reach.tls_modes.contains(&TlsMode::VerifyFull),
                        "{database:?}"
                    );
                    assert_ne!(reach.login, Login::Nothing, "{database:?}");
                }
            }
        }
    }

    #[test]
    fn urls_take_a_host_or_a_path_as_the_table_says() {
        for (url, database) in [
            ("postgres://me@db/shop", DbKind::Postgres.into()),
            ("mysql://me@db/shop", DbKind::MySql.into()),
            ("mariadb://me@db/shop", DbKind::MySql.into()),
            ("sqlite:/data/shop.db", DbKind::Sqlite.into()),
            ("sqlserver://me@db/shop", DbKind::SqlServer.into()),
            ("qdrant://db", Database::Qdrant),
        ] {
            let (config, _) = ConnectionConfig::from_url(url).unwrap();
            assert_eq!(config.kind, database, "{url}");
            let by_file = config.kind.reach().reached_by == ReachedBy::File;
            assert_eq!(config.path.is_some(), by_file, "{url}");
            assert_eq!(config.host.is_some(), !by_file, "{url}");
        }
    }
}
