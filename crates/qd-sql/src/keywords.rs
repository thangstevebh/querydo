use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::sync::LazyLock;

use qd_core::DbKind;

mod mariadb;
mod mysql;
mod postgres;
mod sqlite;
mod sqlserver;

/// One server's own words, each in its own file: a new database is a new file. MySQL and MariaDB
/// share [`DbKind::MySql`] and one driver, not every word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dialect {
    Postgres,
    MySql,
    MariaDb,
    Sqlite,
    SqlServer,
}

impl Dialect {
    pub const ALL: [Self; 5] = [
        Self::Postgres,
        Self::MySql,
        Self::MariaDb,
        Self::Sqlite,
        Self::SqlServer,
    ];

    /// The dialect of `kind` on the server `product` names, as `ServerInfo::product` has it;
    /// `None` for [`DbKind::MySql`] while the server is not known.
    pub fn of(kind: DbKind, product: Option<&str>) -> Option<Self> {
        match kind {
            DbKind::Postgres => Some(Self::Postgres),
            DbKind::Sqlite => Some(Self::Sqlite),
            DbKind::SqlServer => Some(Self::SqlServer),
            DbKind::MySql => match product {
                Some("MySQL") => Some(Self::MySql),
                Some("MariaDB") => Some(Self::MariaDb),
                _ => None,
            },
        }
    }

    /// The dialect a connected server takes: a [`DbKind::MySql`] server of any other name (a fork
    /// of MySQL) is written to as MySQL.
    pub fn of_server(kind: DbKind, product: &str) -> Self {
        Self::of(kind, Some(product)).unwrap_or(Self::MySql)
    }

    pub fn kind(self) -> DbKind {
        match self {
            Self::Postgres => DbKind::Postgres,
            Self::MySql | Self::MariaDb => DbKind::MySql,
            Self::Sqlite => DbKind::Sqlite,
            Self::SqlServer => DbKind::SqlServer,
        }
    }

    /// The product as people write it, and as `ServerInfo::product` has it.
    pub fn product(self) -> &'static str {
        match self {
            Self::MariaDb => "MariaDB",
            _ => self.kind().name(),
        }
    }

    pub fn has_full_join(self) -> bool {
        !matches!(self, Self::MySql | Self::MariaDb)
    }

    /// Upper case, sorted by byte: every word the server lists, reserved or not.
    pub fn keywords(self) -> &'static [&'static str] {
        match self {
            Self::Postgres => postgres::KEYWORDS,
            Self::MySql => mysql::KEYWORDS,
            Self::MariaDb => mariadb::KEYWORDS,
            Self::Sqlite => sqlite::KEYWORDS,
            Self::SqlServer => sqlserver::KEYWORDS,
        }
    }

    pub fn phrases(self) -> &'static [Phrase] {
        match self {
            Self::Postgres => postgres::PHRASES,
            Self::MySql => mysql::PHRASES,
            Self::MariaDb => mariadb::PHRASES,
            Self::Sqlite => sqlite::PHRASES,
            Self::SqlServer => sqlserver::PHRASES,
        }
    }

    fn of_kind(kind: DbKind) -> impl Iterator<Item = Self> {
        Self::ALL
            .into_iter()
            .filter(move |dialect| dialect.kind() == kind)
    }
}

/// Keywords a suggestion offers as one item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Phrase {
    /// Upper case, one space between words.
    pub text: &'static str,
    pub place: Place,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Place {
    /// At the start of a statement: `INSERT INTO`.
    Start,
    /// After a name or an expression: `GROUP BY`.
    Clause,
}

impl Phrase {
    const fn start(text: &'static str) -> Self {
        Self {
            text,
            place: Place::Start,
        }
    }

    const fn clause(text: &'static str) -> Self {
        Self {
            text,
            place: Place::Clause,
        }
    }
}

/// The words and phrases a suggestion offers.
#[derive(Debug, Clone, Copy)]
pub struct Offered {
    /// Upper case, sorted by byte.
    pub keywords: &'static [&'static str],
    pub phrases: &'static [Phrase],
}

/// What suggestions offer for `kind` on the server `product` names (see [`Dialect::of`]): that
/// server's own words and phrases, or while the server is not known, those all servers of `kind`
/// share.
pub fn offered(kind: DbKind, product: Option<&str>) -> Offered {
    match Dialect::of(kind, product) {
        Some(dialect) => Offered {
            keywords: dialect.keywords(),
            phrases: dialect.phrases(),
        },
        None => {
            static SHARED: LazyLock<(Vec<&str>, Vec<Phrase>)> = LazyLock::new(|| {
                let mut dialects = Dialect::of_kind(DbKind::MySql);
                let first = dialects.next().expect("MySQL has a dialect");
                let mut keywords = first.keywords().to_vec();
                let mut phrases = first.phrases().to_vec();
                for dialect in dialects {
                    keywords.retain(|word| dialect.keywords().binary_search(word).is_ok());
                    phrases.retain(|phrase| dialect.phrases().contains(phrase));
                }
                (keywords, phrases)
            });
            debug_assert_eq!(kind, DbKind::MySql);
            Offered {
                keywords: &SHARED.0,
                phrases: &SHARED.1,
            }
        }
    }
}

/// Whether `word` is a keyword of `kind`, in any case. Every word the server lists counts, reserved
/// or not: in PostgreSQL `name` and `value` are keywords too.
pub fn is_keyword(word: &str, kind: DbKind) -> bool {
    keywords(kind)
        .binary_search_by(|keyword| compare(keyword, word))
        .is_ok()
}

/// Upper case, sorted by byte. [`DbKind::MySql`] has the words of MySQL and of MariaDB, so
/// highlighting needs no server.
pub fn keywords(kind: DbKind) -> &'static [&'static str] {
    static MYSQL_KIND: LazyLock<Vec<&str>> = LazyLock::new(|| {
        let words: BTreeSet<&str> = Dialect::of_kind(DbKind::MySql)
            .flat_map(Dialect::keywords)
            .copied()
            .collect();
        words.into_iter().collect()
    });
    match kind {
        DbKind::MySql => &MYSQL_KIND,
        DbKind::Postgres => postgres::KEYWORDS,
        DbKind::Sqlite => sqlite::KEYWORDS,
        DbKind::SqlServer => sqlserver::KEYWORDS,
    }
}

/// Whether `word` cannot stand unquoted as a name in `kind`, in any case: PostgreSQL's keywords
/// other than unreserved (those `quote_ident` quotes), the reserved words of MySQL and MariaDB,
/// every SQLite and SQL Server keyword.
pub fn is_reserved(word: &str, kind: DbKind) -> bool {
    reserved(kind)
        .binary_search_by(|keyword| compare(keyword, word))
        .is_ok()
}

/// Upper case, sorted by byte.
pub fn reserved(kind: DbKind) -> &'static [&'static str] {
    match kind {
        DbKind::Postgres => postgres::RESERVED,
        DbKind::MySql => mysql::RESERVED,
        DbKind::Sqlite => sqlite::KEYWORDS,
        DbKind::SqlServer => sqlserver::KEYWORDS,
    }
}

fn compare(keyword: &str, word: &str) -> Ordering {
    keyword
        .bytes()
        .cmp(word.bytes().map(|byte| byte.to_ascii_uppercase()))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    const KINDS: [DbKind; 4] = DbKind::ALL;

    fn sorted_upper_unique(list: &[&str], of: &str) {
        assert!(!list.is_empty(), "{of}");
        for pair in list.windows(2) {
            assert!(pair[0] < pair[1], "{of}: {} then {}", pair[0], pair[1]);
        }
        for word in list {
            assert_eq!(*word, word.to_ascii_uppercase(), "{of}");
        }
    }

    #[test]
    fn lists_are_upper_case_sorted_and_unique() {
        for kind in KINDS {
            sorted_upper_unique(keywords(kind), &format!("{kind:?}"));
            sorted_upper_unique(reserved(kind), &format!("{kind:?} reserved"));
        }
        for dialect in Dialect::ALL {
            sorted_upper_unique(dialect.keywords(), &format!("{dialect:?}"));
        }
        sorted_upper_unique(offered(DbKind::MySql, None).keywords, "MySQL shared");
    }

    #[test]
    fn a_server_of_another_name_is_written_to_as_mysql() {
        for dialect in Dialect::ALL {
            let product = if dialect == Dialect::MariaDb {
                "MariaDB"
            } else {
                dialect.kind().name()
            };
            assert_eq!(Dialect::of_server(dialect.kind(), product), dialect);
        }
        for product in ["", "Percona Server", "mariadb"] {
            assert_eq!(Dialect::of(DbKind::MySql, Some(product)), None);
            assert_eq!(Dialect::of_server(DbKind::MySql, product), Dialect::MySql);
            assert_eq!(Dialect::of_server(DbKind::Sqlite, product), Dialect::Sqlite);
        }
    }

    #[test]
    fn any_case_matches() {
        for kind in KINDS {
            for word in ["select", "SELECT", "Select", "sElEcT"] {
                assert!(is_keyword(word, kind), "{word} {kind:?}");
            }
        }
    }

    #[test]
    fn reserved_words_are_keywords_by_dialect() {
        for kind in [DbKind::Postgres, DbKind::Sqlite, DbKind::SqlServer] {
            for word in reserved(kind) {
                assert!(is_keyword(word, kind), "{word} {kind:?}");
            }
        }
        assert!(is_reserved("left", DbKind::Postgres));
        assert!(is_reserved("Int", DbKind::Postgres));
        assert!(!is_reserved("name", DbKind::Postgres));
        assert!(is_reserved("returning", DbKind::MySql));
        assert!(!is_reserved("status", DbKind::MySql));
        assert!(is_reserved("abort", DbKind::Sqlite));
        assert!(is_reserved("tran", DbKind::SqlServer));
        assert!(is_reserved("Top", DbKind::SqlServer));
        assert!(!is_reserved("name", DbKind::SqlServer));
        assert!(!is_reserved("go", DbKind::SqlServer));
    }

    #[test]
    fn words_by_dialect() {
        assert!(is_keyword("name", DbKind::Postgres));
        assert!(is_keyword("returning", DbKind::Postgres));
        assert!(is_keyword("zerofill", DbKind::MySql));
        assert!(is_keyword("straight_join", DbKind::MySql));
        assert!(is_keyword("pragma", DbKind::Sqlite));
        assert!(!is_keyword("pragma", DbKind::Postgres));
        assert!(!is_keyword("ilike", DbKind::Sqlite));
        assert!(is_keyword("waitfor", DbKind::SqlServer));
        assert!(is_keyword("raiserror", DbKind::SqlServer));
        assert!(!is_keyword("limit", DbKind::SqlServer));
        for kind in KINDS {
            for word in ["", "orders", "selec", "selects", "sélect", "_"] {
                assert!(!is_keyword(word, kind), "{word:?} {kind:?}");
            }
        }
    }

    #[test]
    fn the_mysql_kind_highlights_the_words_of_both_servers() {
        let mysql: HashSet<&str> = Dialect::MySql.keywords().iter().copied().collect();
        let mariadb: HashSet<&str> = Dialect::MariaDb.keywords().iter().copied().collect();
        let kind: HashSet<&str> = keywords(DbKind::MySql).iter().copied().collect();
        assert_eq!(kind, &mysql | &mariadb);
        for word in ["lateral", "cume_dist", "sequence", "elsif"] {
            assert!(is_keyword(word, DbKind::MySql), "{word}");
        }
        let shared: HashSet<&str> = offered(DbKind::MySql, None)
            .keywords
            .iter()
            .copied()
            .collect();
        assert_eq!(shared, &mysql & &mariadb);
    }

    #[test]
    fn each_server_is_offered_its_own_words() {
        let has = |offered: Offered, word: &str| offered.keywords.contains(&word);
        let mysql = offered(DbKind::MySql, Some("MySQL"));
        let mariadb = offered(DbKind::MySql, Some("MariaDB"));
        let unknown = offered(DbKind::MySql, None);
        assert!(has(mysql, "LATERAL") && has(mysql, "CUME_DIST"));
        assert!(!has(mysql, "SEQUENCE") && !has(mysql, "ELSIF"));
        assert!(has(mariadb, "SEQUENCE") && has(mariadb, "ELSIF"));
        assert!(!has(mariadb, "LATERAL") && !has(mariadb, "CUME_DIST"));
        for word in ["LATERAL", "CUME_DIST", "SEQUENCE", "ELSIF"] {
            assert!(!has(unknown, word), "{word}");
        }
        for word in ["SELECT", "RETURNING", "STRAIGHT_JOIN", "ZEROFILL"] {
            assert!(has(unknown, word), "{word}");
        }
        assert!(!has(offered(DbKind::MySql, Some("Percona")), "SEQUENCE"));
        assert!(!has(offered(DbKind::MySql, Some("mariadb")), "SEQUENCE"));
    }

    #[test]
    fn the_product_names_a_dialect_of_mysql_only() {
        assert_eq!(
            Dialect::of(DbKind::MySql, Some("MySQL")),
            Some(Dialect::MySql)
        );
        assert_eq!(
            Dialect::of(DbKind::MySql, Some("MariaDB")),
            Some(Dialect::MariaDb)
        );
        assert_eq!(Dialect::of(DbKind::MySql, None), None);
        assert_eq!(Dialect::of(DbKind::MySql, Some("")), None);
        assert_eq!(
            Dialect::of(DbKind::Postgres, Some("MariaDB")),
            Some(Dialect::Postgres)
        );
        assert_eq!(Dialect::of(DbKind::Sqlite, None), Some(Dialect::Sqlite));
        assert_eq!(
            Dialect::of(DbKind::SqlServer, Some("MySQL")),
            Some(Dialect::SqlServer)
        );
        for dialect in Dialect::ALL {
            let product = match dialect {
                Dialect::MySql => Some("MySQL"),
                Dialect::MariaDb => Some("MariaDB"),
                _ => None,
            };
            assert_eq!(Dialect::of(dialect.kind(), product), Some(dialect));
        }
    }

    /// The unreserved words a dialect's list leaves out, since that list holds reserved words
    /// only.
    fn unlisted(dialect: Dialect) -> &'static [&'static str] {
        match dialect {
            Dialect::SqlServer => sqlserver::UNRESERVED,
            _ => &[],
        }
    }

    #[test]
    fn every_word_of_a_phrase_is_a_keyword_of_its_dialect() {
        for dialect in Dialect::ALL {
            for phrase in dialect.phrases() {
                for word in phrase.text.split(' ') {
                    assert!(
                        dialect.keywords().binary_search(&word).is_ok()
                            || unlisted(dialect).contains(&word),
                        "{dialect:?}: {word} of {}",
                        phrase.text
                    );
                }
            }
            for word in unlisted(dialect) {
                assert!(dialect.keywords().binary_search(word).is_err(), "{word}");
            }
        }
    }

    #[test]
    fn phrases_are_upper_case_single_spaced_and_unique() {
        for dialect in Dialect::ALL {
            let mut seen = HashSet::new();
            for phrase in dialect.phrases() {
                let words: Vec<&str> = phrase.text.split(' ').collect();
                assert!(words.len() > 1, "{dialect:?}: {}", phrase.text);
                assert!(words.iter().all(|word| !word.is_empty()), "{}", phrase.text);
                assert_eq!(phrase.text, phrase.text.to_ascii_uppercase());
                assert!(seen.insert(phrase.text), "{dialect:?}: {}", phrase.text);
            }
        }
    }

    use Dialect::{MariaDb, MySql, Postgres, SqlServer, Sqlite};

    /// The keywords offered, by place and dialect.
    const APPROVED: &[(&str, Place, &[Dialect])] = &[
        ("ALTER TABLE", Place::Start, &Dialect::ALL),
        ("CREATE INDEX", Place::Start, &Dialect::ALL),
        ("CREATE TABLE", Place::Start, &Dialect::ALL),
        ("CREATE UNIQUE INDEX", Place::Start, &Dialect::ALL),
        ("CREATE VIEW", Place::Start, &Dialect::ALL),
        ("DELETE FROM", Place::Start, &Dialect::ALL),
        ("DROP INDEX", Place::Start, &Dialect::ALL),
        ("DROP TABLE", Place::Start, &Dialect::ALL),
        ("DROP VIEW", Place::Start, &Dialect::ALL),
        ("INSERT INTO", Place::Start, &Dialect::ALL),
        ("SELECT DISTINCT", Place::Start, &Dialect::ALL),
        (
            "WITH RECURSIVE",
            Place::Start,
            &[Postgres, MySql, MariaDb, Sqlite],
        ),
        (
            "TRUNCATE TABLE",
            Place::Start,
            &[Postgres, MySql, MariaDb, SqlServer],
        ),
        ("REPLACE INTO", Place::Start, &[MySql, MariaDb, Sqlite]),
        ("INSERT IGNORE INTO", Place::Start, &[MySql, MariaDb]),
        ("INSERT OR REPLACE INTO", Place::Start, &[Sqlite]),
        ("INSERT OR IGNORE INTO", Place::Start, &[Sqlite]),
        ("CROSS JOIN", Place::Clause, &Dialect::ALL),
        ("FOREIGN KEY", Place::Clause, &Dialect::ALL),
        ("GROUP BY", Place::Clause, &Dialect::ALL),
        ("INNER JOIN", Place::Clause, &Dialect::ALL),
        ("IS NOT NULL", Place::Clause, &Dialect::ALL),
        ("IS NULL", Place::Clause, &Dialect::ALL),
        ("LEFT JOIN", Place::Clause, &Dialect::ALL),
        ("NOT BETWEEN", Place::Clause, &Dialect::ALL),
        ("NOT EXISTS", Place::Clause, &Dialect::ALL),
        ("NOT IN", Place::Clause, &Dialect::ALL),
        ("NOT LIKE", Place::Clause, &Dialect::ALL),
        ("NOT NULL", Place::Clause, &Dialect::ALL),
        ("ORDER BY", Place::Clause, &Dialect::ALL),
        ("PARTITION BY", Place::Clause, &Dialect::ALL),
        ("PRIMARY KEY", Place::Clause, &Dialect::ALL),
        ("RIGHT JOIN", Place::Clause, &Dialect::ALL),
        ("UNION ALL", Place::Clause, &Dialect::ALL),
        ("FULL JOIN", Place::Clause, &[Postgres, Sqlite, SqlServer]),
        ("CROSS APPLY", Place::Clause, &[SqlServer]),
        ("OUTER APPLY", Place::Clause, &[SqlServer]),
        ("ON CONFLICT", Place::Clause, &[Postgres, Sqlite]),
        ("ON DUPLICATE KEY UPDATE", Place::Clause, &[MySql, MariaDb]),
    ];

    #[test]
    fn each_dialect_has_the_approved_phrases_and_no_other() {
        for dialect in Dialect::ALL {
            let ours: HashSet<Phrase> = dialect.phrases().iter().copied().collect();
            let approved: HashSet<Phrase> = APPROVED
                .iter()
                .filter(|(_, _, dialects)| dialects.contains(&dialect))
                .map(|&(text, place, _)| Phrase { text, place })
                .collect();
            assert_eq!(ours, approved, "{dialect:?}");
        }
    }

    #[test]
    fn before_the_server_is_known_mysql_offers_the_phrases_both_have() {
        let phrases = offered(DbKind::MySql, None).phrases;
        assert_eq!(phrases, Dialect::MySql.phrases());
        assert_eq!(phrases, Dialect::MariaDb.phrases());
        assert!(phrases.iter().any(|p| p.text == "ON DUPLICATE KEY UPDATE"));
        assert!(!phrases.iter().any(|p| p.text == "FULL JOIN"));
    }
}
