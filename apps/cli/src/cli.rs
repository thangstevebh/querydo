use std::io;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};

use clap::builder::{PossibleValue, PossibleValuesParser, TypedValueParser};
use clap::error::ErrorKind;
use clap::{ArgGroup, Args, CommandFactory, Parser, Subcommand, ValueEnum};
use qd_core::{DbKind, PointId, SshAuth, SshConfig, SshRoute, check_ssh_alias};
use qd_export::{CsvOptions, FileOptions, JsonLayout, RowFormat, TsvOptions, is_gzip_name};

use crate::ssh;

/// Where `qd conn add` puts passwords, and where `connections.toml` is.
#[cfg(not(target_os = "linux"))]
macro_rules! system {
    (keychain) => {
        "macOS Keychain"
    };
    (keychain_word) => {
        "keychain"
    };
    (config) => {
        "~/Library/Application Support/querydo"
    };
}
#[cfg(target_os = "linux")]
macro_rules! system {
    (keychain) => {
        "keyring"
    };
    (keychain_word) => {
        "keyring"
    };
    (config) => {
        "~/.config/querydo"
    };
}

const AFTER_HELP: &str = concat!(
    "\
Passwords:
  A password in --url ends up in shell history and in `ps`. Save the connection with
  `qd conn add` and use --conn, set QD_PASSWORD, or leave the password out and type it when the
  server asks. SQL given with -e also ends up in history and in `ps`; put SQL that holds
  sensitive data in a file and use -f.

Saved connections:
  qd conn add NAME --url URL [--ssh USER@HOST] [--env ENV] [--read-only]
                               tries the connection, then saves it; the passwords go to the
                               ",
    system!(keychain),
    ", never to a file
  qd conn edit NAME [--url URL] [--password] [--ssh USER@HOST | --no-ssh] [--ssh-password]
                    [--env ENV | --no-env] [--read-only | --no-read-only]
                               tries the changed connection, then saves it; --password asks
                               for a new password (QD_PASSWORD when set), --ssh-password for a
                               new SSH password or passphrase (QD_SSH_PASSWORD when set)
  qd conn rename NAME NEW      gives it another name; the password stays
  qd --conn NAME …             the password comes from the ",
    system!(keychain_word),
    "; QD_PASSWORD only when none
                               is saved or the ",
    system!(keychain_word),
    " cannot be read
  QD_CONFIG_DIR                where connections.toml is kept
                               [default: ",
    system!(config),
    "]

SSH and TLS:
  --ssh USER@HOST[:PORT]       reaches the database through an SSH server; the SSH password
                               comes from the ",
    system!(keychain_word),
    " for --conn, else QD_SSH_PASSWORD, else
                               the terminal; --ssh-key FILE or --ssh-agent log in by key
  An SSH host key that is in no known_hosts file is shown to be trusted on the terminal, then
  saved in querydo's own known_hosts file; ~/.ssh/known_hosts is read, never written.
  TLS goes in the URL: sslmode, sslrootcert (PostgreSQL, Qdrant); ssl_mode, ssl_ca (MySQL,
  MariaDB); encrypt, trustServerCertificateCA (SQL Server); tls, tlsCAFile (MongoDB). A URL that
  names no mode connects without TLS to this machine and checks the CA and the host name
  everywhere else.

Safety:
  qd reads the whole script before the first statement runs. UPDATE or DELETE without WHERE,
  DROP, TRUNCATE and ALTER … DROP ask first on the terminal, unless the environment of --conn
  has Confirm off; without a terminal qd stops before anything runs, unless --yes is given.
  -o replaces a file of the same name. The numbered files of --split-rows ask first when some
  are there already, in the same way.
  A connection saved with --read-only, or run with --read-only, runs only statements that read.

INSERT statements:
  qd --conn NAME -e SQL --format insert --table [NAMESPACE.]TABLE -o FILE.sql
                               writes the rows as INSERT statements for TABLE. When the
                               connection has TABLE, columns the database computes are left
                               out, and numbers it hands out are kept

Export many tables:
  qd export --conn NAME --table [NAMESPACE.]TABLE … --dir DIR
  qd export --conn NAME --schema NAMESPACE --dir DIR
                               writes each table to a file of its own in DIR, over 4
                               connections (--jobs). A file appears once its table is whole.
                               A table that fails lets the others go on; a lost connection, a
                               full disk or Ctrl+C stops them all, and the tables done keep
                               their files. Files already there are listed and asked about.
                               Each table is read at its own moment, not all at one

Qdrant, which is only read:
  qd points COLLECTION --conn NAME [--filter JSON] [--sort KEY [--desc]] [--limit N]
                               prints the points, or writes them to a file with -o
  qd points COLLECTION --conn NAME --like ID [--vector NAME] [--exact]
                               the points most similar to one, with their scores
  qd schema --conn NAME [COLLECTION]
                               lists the collections, or the vectors, payload indexes and
                               properties of one
  Its API key goes wherever a password does: QD_PASSWORD, the question on the terminal, and
  `qd conn edit NAME --password`.

MongoDB, which is only read:
  qd documents DATABASE.COLLECTION --conn NAME [--filter FILTER] [--sort KEY [--desc]]
                               prints the documents, or writes them to a file with -o; JSON
                               holds them whole, as mongoexport writes them
  qd documents DATABASE.COLLECTION --conn NAME --pipeline STAGES | -f FILE [--to-stage N]
                               what the stages make of the collection
  qd schema --conn NAME [DATABASE[.COLLECTION]]
                               lists the databases, the collections of one, or the indexes and
                               properties of a collection
  A filter and a pipeline are written as in mongosh, between single quotes: '{total: {$gt: 5}}'.
  Between double quotes the shell takes $gt for a variable of its own.

Other commands:
  qd import --conn NAME --table [NAMESPACE.]TABLE FILE.csv
                               imports a CSV file in one transaction; the first refused row
                               stops it and nothing stays
  qd format -f FILE --dialect postgres|mysql|sqlite|sqlserver
                               prints the SQL formatted; --conn or --url give the dialect
                               without connecting
  qd schema --conn NAME [NAMESPACE[.RELATION]] [--ddl]
                               lists namespaces, the tables and views of one, or the columns,
                               indexes, keys, references, triggers and properties of a table;
                               --ddl prints its DDL

Exit codes:
  0    every statement ran and the output is complete
  1    a statement or a table failed or was refused, the dangerous statements or the files to
       replace were not confirmed, or the output is incomplete
  2    bad usage: a flag, the URL, the SQL file
  3    cannot connect, or the connection was lost
  130  interrupted (Ctrl+C)
  141  the reader closed the pipe
  143  terminated (SIGTERM)"
);

/// Runs SQL against a database and prints the results.
#[derive(Debug, Parser)]
#[command(
    name = "qd",
    version,
    after_help = AFTER_HELP,
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true,
    group(ArgGroup::new("target").args(["url", "conn"]).required(true)),
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Where to connect, e.g. postgres://user@localhost:5432/app
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,

    /// A saved connection (see `qd conn list`)
    #[arg(long, value_name = "NAME")]
    pub conn: Option<String>,

    #[command(flatten)]
    pub ssh: SshArgs,

    /// SQL to run: one statement or several
    #[arg(
        short = 'e',
        long = "execute",
        value_name = "SQL",
        allow_hyphen_values = true,
        conflicts_with = "file"
    )]
    pub execute: Option<String>,

    /// File of SQL to run; `-` reads standard input
    #[arg(short = 'f', long = "file", value_name = "FILE")]
    pub file: Option<PathBuf>,

    /// Output format [default: from the -o file name; otherwise table on a terminal, tsv when not]
    #[arg(long, value_enum, value_name = "FORMAT")]
    pub format: Option<Format>,

    /// Write to FILE instead of standard output; FILE appears only once every statement has run
    #[arg(short = 'o', long = "output", value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// Go on with the next statements after one fails; the exit code is still 1
    #[arg(long)]
    pub continue_on_error: bool,

    #[command(flatten)]
    pub rows: RowArgs,

    /// INSERT: the table to insert into; quote names as in the database's SQL
    #[arg(long, value_name = "[NAMESPACE.]TABLE")]
    pub table: Option<String>,

    /// No status line per statement; errors and warnings still print
    #[arg(short, long)]
    pub quiet: bool,

    /// Run only statements that read; a saved connection's read-only flag stays on either way
    #[arg(long)]
    pub read_only: bool,

    /// Run the script in one transaction: COMMIT after the last statement, ROLLBACK when one fails
    #[arg(long, conflicts_with = "continue_on_error")]
    pub single_transaction: bool,

    /// Run UPDATE or DELETE without WHERE, DROP, TRUNCATE and ALTER … DROP, and replace the files
    /// of --split-rows, without asking
    #[arg(long)]
    pub yes: bool,
}

/// How rows are written, for `-o` and for `qd export`.
#[derive(Debug, Clone, Default, Args)]
pub struct RowArgs {
    /// CSV field delimiter, one ASCII character [default: ,]
    #[arg(long, value_name = "CHAR")]
    pub delimiter: Option<char>,

    /// CSV, TSV: leave out the line of column names
    #[arg(long)]
    pub no_header: bool,

    /// Text for NULL [default: empty in CSV, \N in TSV, NULL in a table]
    #[arg(long, value_name = "TEXT")]
    pub null: Option<String>,

    /// CSV: start with a UTF-8 byte order mark, which Excel needs to read non-ASCII text
    #[arg(long)]
    pub bom: bool,

    /// INSERT: the most rows in one statement, up to 1000 [default: 1000]
    #[arg(long, value_name = "N")]
    pub insert_rows: Option<NonZeroUsize>,

    /// Compress with gzip; the file name gets .gz. `-o FILE.csv.gz` does it by itself
    #[arg(long)]
    pub gzip: bool,

    /// Start another file after N rows, each complete on its own: orders-001.csv, orders-002.csv…
    #[arg(long, value_name = "N")]
    pub split_rows: Option<NonZeroU64>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Saved connections: `qd conn add`, `edit`, `rename`, `list`, `remove`
    Conn {
        #[command(subcommand)]
        action: ConnCommand,
    },
    /// Print SQL formatted: whitespace and keyword case only; never connects
    #[command(group(ArgGroup::new("target").args(["url", "conn"])))]
    Format {
        /// File of SQL to format; `-` or no file reads standard input
        #[arg(short = 'f', long = "file", value_name = "FILE")]
        file: Option<PathBuf>,
        /// The SQL dialect [default: the kind of --conn or --url]
        #[arg(long, value_parser = dialects(), value_name = "DIALECT")]
        dialect: Option<DbKind>,
        /// Take the dialect from this URL, without connecting
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// Take the dialect from this saved connection, without connecting
        #[arg(long, value_name = "NAME")]
        conn: Option<String>,
    },
    /// List namespaces, the tables and views of one, or the structure of a table; the
    /// collections of a vector or document database, or the vectors and indexes of one
    #[command(group(ArgGroup::new("target").args(["url", "conn"]).required(true)))]
    Schema {
        /// Nothing: the namespaces. A namespace: its tables and views. `namespace.relation`: the
        /// relation's columns, indexes, keys, references, triggers and properties. Quote names as
        /// in the database's SQL. Qdrant: nothing for the collections, or the whole name of one,
        /// without quotes. MongoDB: nothing for the databases, a database for its collections, or
        /// DATABASE.COLLECTION, without quotes.
        #[arg(value_name = "NAMESPACE[.RELATION]")]
        name: Option<String>,
        /// Print the DDL of NAMESPACE.RELATION instead
        #[arg(long)]
        ddl: bool,
        /// With NAMESPACE: add the size of each table on disk, in bytes (total_bytes, data_bytes,
        /// index_bytes)
        #[arg(long)]
        sizes: bool,
        /// Where to connect, e.g. postgres://user@localhost:5432/app
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// A saved connection (see `qd conn list`)
        #[arg(long, value_name = "NAME")]
        conn: Option<String>,
        #[command(flatten)]
        ssh: SshArgs,
        /// Output format [default: table on a terminal, tsv when not]
        #[arg(long, value_parser = list_format(), value_name = "FORMAT")]
        format: Option<Format>,
    },
    /// Read the points of a Qdrant collection: every one, those a filter keeps, or those most
    /// similar to one
    #[command(mut_arg("insert_rows", |arg| arg.hide(true)))]
    Points(PointsArgs),
    /// Read the documents of a MongoDB collection: every one, those a filter keeps, or what a
    /// pipeline makes of them
    #[command(mut_arg("insert_rows", |arg| arg.hide(true)))]
    Documents(Box<DocumentsArgs>),
    /// Ask the server whether each statement has an error, without running any
    Check(CheckArgs),
    #[command(after_help = qd_mcp::after_help())]
    Mcp(qd_mcp::McpArgs),
    /// Export tables to files in a folder, over several connections
    Export(ExportArgs),
    /// Copy tables to another connection of the same kind: made there when they are not,
    /// filled when they are empty; never into Production
    Copy(CopyArgs),
    /// Import a CSV file into a table, in one transaction: the first refused row stops it and
    /// nothing stays
    Import(ImportArgs),
}

/// `qd documents`.
#[derive(Debug, Args)]
#[command(group(ArgGroup::new("target").args(["url", "conn"]).required(true)))]
pub struct DocumentsArgs {
    /// DATABASE.COLLECTION, split at the first dot; without a dot, a collection of the database
    /// the connection names
    #[arg(value_name = "COLLECTION")]
    pub collection: String,

    /// Where to connect, e.g. mongodb://user@localhost:27017/shop
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,

    /// A saved connection (see `qd conn list`)
    #[arg(long, value_name = "NAME")]
    pub conn: Option<String>,

    #[command(flatten)]
    pub ssh: SshArgs,

    /// Only the documents this filter keeps, written as in mongosh: '{total: {$gt: 100}}'
    #[arg(long, value_name = "FILTER")]
    pub filter: Option<String>,

    /// Sort by a key, or by one inside an object: address.city
    #[arg(long, value_name = "KEY")]
    pub sort: Option<String>,

    /// --sort: the largest first
    #[arg(long, requires = "sort")]
    pub desc: bool,

    /// What these stages make of the collection, written as in mongosh: '[{$count: "n"}]'
    #[arg(long, value_name = "STAGES", conflicts_with_all = ["filter", "sort", "file"])]
    pub pipeline: Option<String>,

    /// File with the stages of a pipeline; `-` reads standard input
    #[arg(short = 'f', long = "file", value_name = "FILE", conflicts_with_all = ["filter", "sort"])]
    pub file: Option<PathBuf>,

    /// --pipeline, -f: run the first N stages only
    #[arg(long, value_name = "N", conflicts_with_all = ["filter", "sort"])]
    pub to_stage: Option<NonZeroUsize>,

    /// The most documents to read [default: every one]
    #[arg(long, value_name = "N")]
    pub limit: Option<NonZeroU64>,

    /// The keys to have as columns, in this order: _id,total,address.city [default: those of the
    /// first documents, up to 100]. JSON holds whole documents; $project in a pipeline picks keys
    #[arg(long, value_name = "KEY,…")]
    pub columns: Option<String>,

    /// Output format [default: from the -o file name; otherwise table on a terminal, tsv when not]
    #[arg(long, value_parser = list_format(), value_name = "FORMAT")]
    pub format: Option<Format>,

    /// Write to FILE instead of standard output; FILE appears only once every document is read
    #[arg(short = 'o', long = "output", value_name = "FILE")]
    pub output: Option<PathBuf>,

    #[command(flatten)]
    pub rows: RowArgs,

    /// No status line; errors and warnings still print
    #[arg(short, long)]
    pub quiet: bool,

    /// Replace the files of --split-rows without asking
    #[arg(long)]
    pub yes: bool,
}

/// The most points `--like` asks for, and how many without `--limit`.
pub const MOST_SIMILAR: u64 = 1_000;
pub const SIMILAR: u64 = 20;

/// `qd points`.
#[derive(Debug, Args)]
#[command(group(ArgGroup::new("target").args(["url", "conn"]).required(true)))]
pub struct PointsArgs {
    /// The collection, by its whole name; `qd schema` lists them
    #[arg(value_name = "COLLECTION")]
    pub collection: String,

    /// Where to connect, e.g. qdrant://localhost:6333
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,

    /// A saved connection (see `qd conn list`)
    #[arg(long, value_name = "NAME")]
    pub conn: Option<String>,

    #[command(flatten)]
    pub ssh: SshArgs,

    /// Only the points this filter keeps: a filter of Qdrant, as a JSON object
    #[arg(long, value_name = "JSON")]
    pub filter: Option<String>,

    /// Sort by a payload key with an integer, float or datetime index; points without a value
    /// there are left out, and counted in a warning
    #[arg(long, value_name = "KEY", conflicts_with = "like")]
    pub sort: Option<String>,

    /// --sort: the largest first
    #[arg(long, requires = "sort")]
    pub desc: bool,

    /// The points most similar to the one with this id, the most similar first
    #[arg(long, value_name = "ID", value_parser = point_id)]
    pub like: Option<PointId>,

    /// --like: the vector to compare, when the collection has several
    #[arg(long, value_name = "NAME", requires = "like")]
    pub vector: Option<String>,

    /// --like: compare every point, not the approximate search of the index
    #[arg(long, requires = "like")]
    pub exact: bool,

    /// The most points to read [default: every point; with --like 20, up to 1000]
    #[arg(long, value_name = "N")]
    pub limit: Option<NonZeroU64>,

    /// Add each point's vectors, as JSON in the last column; not in a table
    #[arg(long)]
    pub vectors: bool,

    /// Output format [default: from the -o file name; otherwise table on a terminal, tsv when not]
    #[arg(long, value_parser = list_format(), value_name = "FORMAT")]
    pub format: Option<Format>,

    /// Write to FILE instead of standard output; FILE appears only once every point is read
    #[arg(short = 'o', long = "output", value_name = "FILE")]
    pub output: Option<PathBuf>,

    #[command(flatten)]
    pub rows: RowArgs,

    /// No status line; errors and warnings still print
    #[arg(short, long)]
    pub quiet: bool,

    /// Replace the files of --split-rows without asking
    #[arg(long)]
    pub yes: bool,
}

fn point_id(text: &str) -> Result<PointId, String> {
    PointId::parse(text).ok_or_else(|| "a point's id is a whole number or a UUID".to_owned())
}

/// `qd check`.
#[derive(Debug, Args)]
#[command(group(ArgGroup::new("target").args(["url", "conn"]).required(true)))]
pub struct CheckArgs {
    /// Where to connect, e.g. postgres://user@localhost:5432/app
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,
    /// A saved connection (see `qd conn list`)
    #[arg(long, value_name = "NAME")]
    pub conn: Option<String>,
    #[command(flatten)]
    pub ssh: SshArgs,
    /// SQL to check: one statement or several
    #[arg(
        short = 'e',
        long = "execute",
        value_name = "SQL",
        allow_hyphen_values = true,
        conflicts_with = "file"
    )]
    pub execute: Option<String>,
    /// File of SQL to check; `-` reads standard input
    #[arg(short = 'f', long = "file", value_name = "FILE")]
    pub file: Option<PathBuf>,
    /// No summary line; errors and statements not checked still print
    #[arg(short, long)]
    pub quiet: bool,
}

/// `qd export`.
#[derive(Debug, Args)]
#[command(
    group(ArgGroup::new("target").args(["url", "conn"]).required(true)),
    group(ArgGroup::new("which").args(["table", "schema"]).required(true)),
)]
pub struct ExportArgs {
    /// Where to connect, e.g. postgres://user@localhost:5432/app
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,
    /// A saved connection (see `qd conn list`)
    #[arg(long, value_name = "NAME")]
    pub conn: Option<String>,
    #[command(flatten)]
    pub ssh: SshArgs,
    /// The tables or views, one or several; quote names as in the database's SQL
    #[arg(long, value_name = "[NAMESPACE.]TABLE", num_args = 1..)]
    pub table: Vec<String>,
    /// Every table of a schema (PostgreSQL, SQL Server) or database (MySQL, MariaDB, SQLite);
    /// views are left out
    #[arg(long, value_name = "NAMESPACE")]
    pub schema: Option<String>,
    /// The folder for the files, one for each table, named after it; made when only its last part
    /// is missing
    #[arg(long, value_name = "DIR")]
    pub dir: PathBuf,
    /// Output format
    #[arg(long, value_parser = row_format(), value_name = "FORMAT", default_value = "csv")]
    pub format: Format,
    #[command(flatten)]
    pub rows: RowArgs,
    /// Connections, each writing one table at a time; fewer when the server takes no more
    #[arg(long, value_name = "N", default_value_t = 4, value_parser = clap::value_parser!(u8).range(1..=16))]
    pub jobs: u8,
    /// No line per table; errors and warnings still print
    #[arg(short, long)]
    pub quiet: bool,
    /// Replace the files already in the folder without asking
    #[arg(long)]
    pub yes: bool,
}

/// `qd copy`.
#[derive(Debug, Args)]
#[command(group(ArgGroup::new("which").args(["tables", "schema"]).required(true)))]
pub struct CopyArgs {
    /// The saved connection the tables come from (see `qd conn list`)
    #[arg(long, value_name = "NAME")]
    pub from: String,
    /// The saved connection to copy into, of the same kind of database; never one in Production,
    /// in an environment whose connections start read-only, or read-only itself
    #[arg(long, value_name = "NAME")]
    pub to: String,
    /// The tables, one or several, all of one schema; quote names as in the database's SQL
    #[arg(long, value_name = "[NAMESPACE.]TABLE", num_args = 1..)]
    pub tables: Vec<String>,
    /// Every table of a schema (PostgreSQL, SQL Server) or database (MySQL, MariaDB, SQLite);
    /// views are left out
    #[arg(long, value_name = "NAMESPACE")]
    pub schema: Option<String>,
    /// The schema or database to copy into, which must be there [default: the one the tables
    /// come from]
    #[arg(long, value_name = "NAMESPACE")]
    pub into_schema: Option<String>,
    /// No line per table; errors and warnings still print
    #[arg(short, long)]
    pub quiet: bool,
}

/// `qd import`.
#[derive(Debug, Args)]
#[command(group(ArgGroup::new("target").args(["url", "conn"]).required(true)))]
pub struct ImportArgs {
    /// The CSV file, UTF-8
    #[arg(value_name = "FILE")]
    pub file: PathBuf,
    /// The table: TABLE in the default namespace, or NAMESPACE.TABLE; quote names as in the
    /// database's SQL
    #[arg(long, value_name = "[NAMESPACE.]TABLE")]
    pub table: String,
    /// Where to connect, e.g. postgres://user@localhost:5432/app
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,
    /// A saved connection (see `qd conn list`)
    #[arg(long, value_name = "NAME")]
    pub conn: Option<String>,
    #[command(flatten)]
    pub ssh: SshArgs,
    /// Field delimiter, one ASCII character [default: guessed among , ; tab |]
    #[arg(long, value_name = "CHAR")]
    pub delimiter: Option<char>,
    /// The first line is a row, not the column names [default: guessed]
    #[arg(long)]
    pub no_header: bool,
    /// Cells that are this text, unquoted, are NULL; empty cells always are
    #[arg(long, value_name = "TEXT")]
    pub null: Option<String>,
}

/// `--ssh` with the flags of its login and of a jump host, or `--ssh-config`.
#[derive(Debug, Clone, Default, Args)]
pub struct SshArgs {
    /// Reach the database through this SSH server, e.g. deploy@bastion.example.com
    #[arg(long, value_name = "USER@HOST[:PORT]")]
    pub ssh: Option<String>,
    /// Log in to the SSH server with this private key [default: by password]
    #[arg(
        long,
        value_name = "FILE",
        requires = "ssh",
        conflicts_with = "ssh_agent"
    )]
    pub ssh_key: Option<PathBuf>,
    /// Log in to the SSH server with the keys of the SSH agent (SSH_AUTH_SOCK)
    #[arg(long, requires = "ssh")]
    pub ssh_agent: bool,
    /// Reach the SSH server through this one first, e.g. deploy@bastion.example.com
    #[arg(long, value_name = "USER@HOST[:PORT]", requires = "ssh")]
    pub ssh_jump: Option<String>,
    /// Log in to the jump host with this private key [default: by password]
    #[arg(
        long,
        value_name = "FILE",
        requires = "ssh_jump",
        conflicts_with = "ssh_jump_agent"
    )]
    pub ssh_jump_key: Option<PathBuf>,
    /// Log in to the jump host with the keys of the SSH agent
    #[arg(long, requires = "ssh_jump")]
    pub ssh_jump_agent: bool,
    /// Reach the database the way ~/.ssh/config says for this name
    // Every flag of `--ssh` by name: next to a conflict clap drops what they require.
    #[arg(
        long,
        value_name = "NAME",
        conflicts_with_all = [
            "ssh", "ssh_key", "ssh_agent", "ssh_jump", "ssh_jump_key", "ssh_jump_agent",
        ]
    )]
    pub ssh_config: Option<String>,
}

/// A word for each product: the first of a kind stands for all of them.
fn dialects() -> impl TypedValueParser<Value = DbKind> {
    let words = DbKind::ALL.into_iter().flat_map(|kind| {
        let (products, words) = (kind.products(), kind.schemes());
        words.iter().enumerate().map(move |(index, &word)| {
            let value = PossibleValue::new(word);
            match index {
                0 if words.len() == 1 => value,
                0 => value.help(products.join(" and ")),
                _ => value.help(format!("The same as {}", words[0])),
            }
        })
    });
    PossibleValuesParser::new(words)
        .try_map(|word| DbKind::from_scheme(&word).ok_or("not a dialect"))
}

#[derive(Debug, Subcommand)]
pub enum ConnCommand {
    #[cfg_attr(
        not(target_os = "linux"),
        doc = "Try a connection, then save it; the password goes to the macOS Keychain"
    )]
    #[cfg_attr(
        target_os = "linux",
        doc = "Try a connection, then save it; the password goes to the keyring"
    )]
    Add {
        /// The name to give to --conn
        name: String,
        /// Where to connect, e.g. postgres://user@localhost:5432/app
        #[arg(long, value_name = "URL")]
        url: String,
        #[command(flatten)]
        ssh: SshArgs,
        /// Save without trying the connection; asks for the passwords on the terminal
        #[arg(long)]
        no_test: bool,
        /// The environment, by name (Production, Staging, Development unless changed in the app)
        #[arg(long, value_name = "ENV")]
        env: Option<String>,
        /// Run only statements that read [default: what the environment starts with]
        #[arg(long, conflicts_with = "no_read_only")]
        read_only: bool,
        /// Run any statement, whatever the environment starts with
        #[arg(long)]
        no_read_only: bool,
        /// The folder to keep it in, such as Acme/Shop; made when it is not there
        #[arg(long, value_name = "PATH")]
        folder: Option<String>,
    },
    /// Change a saved connection: try it, then save it
    #[command(group(
        ArgGroup::new("change")
            .args([
                "url",
                "password",
                "ssh",
                "ssh_config",
                "no_ssh",
                "ssh_password",
                "ssh_jump_password",
                "env",
                "no_env",
                "read_only",
                "no_read_only",
                "folder",
                "no_folder",
            ])
            .required(true)
            .multiple(true)
    ))]
    Edit {
        name: String,
        /// The new place to connect to; replaces the whole saved URL
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// Ask for a new password, or take QD_PASSWORD; leave it empty to keep none
        #[arg(long)]
        password: bool,
        #[command(flatten)]
        ssh: SshArgs,
        /// Connect straight to the database, without SSH
        #[arg(long, conflicts_with_all = ["ssh", "ssh_config", "ssh_key", "ssh_agent", "ssh_jump"])]
        no_ssh: bool,
        /// Ask for a new SSH password or key passphrase, or take QD_SSH_PASSWORD; leave it empty
        /// to keep none
        #[arg(long, conflicts_with = "no_ssh")]
        ssh_password: bool,
        /// The same for the jump host, with QD_SSH_JUMP_PASSWORD
        #[arg(long, conflicts_with_all = ["no_ssh", "ssh_config"])]
        ssh_jump_password: bool,
        /// Save without trying the connection; only --url, --password and the SSH flags try it
        #[arg(long)]
        no_test: bool,
        /// Give the connection this environment; its read-only flag stays as it is
        #[arg(long, value_name = "ENV", conflicts_with = "no_env")]
        env: Option<String>,
        /// Take the connection off its environment
        #[arg(long)]
        no_env: bool,
        /// Run only statements that read
        #[arg(long, conflicts_with = "no_read_only")]
        read_only: bool,
        /// Run any statement
        #[arg(long)]
        no_read_only: bool,
        /// Move the connection to this folder, such as Acme/Shop; made when it is not there
        #[arg(long, value_name = "PATH", conflicts_with = "no_folder")]
        folder: Option<String>,
        /// Take the connection out of its folder
        #[arg(long)]
        no_folder: bool,
    },
    #[cfg_attr(
        not(target_os = "linux"),
        doc = "Give a saved connection another name; its password stays in the keychain"
    )]
    #[cfg_attr(
        target_os = "linux",
        doc = "Give a saved connection another name; its password stays in the keyring"
    )]
    Rename {
        name: String,
        /// The new name to give to --conn
        new_name: String,
    },
    /// Save a copy of a connection, with its settings and passwords, without trying it
    Duplicate {
        name: String,
        /// The name of the copy
        new_name: String,
    },
    #[cfg_attr(
        not(target_os = "linux"),
        doc = "List the saved connections; never reads the keychain"
    )]
    #[cfg_attr(
        target_os = "linux",
        doc = "List the saved connections; never reads the keyring"
    )]
    List {
        /// Output format [default: table on a terminal, tsv when not]
        #[arg(long, value_parser = list_format(), value_name = "FORMAT")]
        format: Option<Format>,
    },
    /// Remove a saved connection and its password
    Remove { name: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Format {
    Table,
    Tsv,
    Csv,
    Json,
    Jsonl,
    Insert,
}

/// The formats of `qd schema`, `qd conn list`, `qd points` and `qd documents`, which list no
/// table's rows.
fn list_format() -> impl TypedValueParser<Value = Format> {
    format_but(Format::Insert)
}

/// The formats of `qd export`: a table is laid out for a person to read.
fn row_format() -> impl TypedValueParser<Value = Format> {
    format_but(Format::Table)
}

fn format_but(left_out: Format) -> impl TypedValueParser<Value = Format> {
    let formats = Format::value_variants()
        .iter()
        .filter(|format| **format != left_out)
        .filter_map(ValueEnum::to_possible_value);
    PossibleValuesParser::new(formats).try_map(|name| Format::from_str(&name, false))
}

/// `--format` first, then the extension of `-o`; otherwise a table for a person at a terminal
/// and TSV for a program reading a pipe or a file.
pub fn pick_format(
    flag: Option<Format>,
    output: Option<&Path>,
    stdout_is_terminal: bool,
) -> Format {
    if let Some(format) = flag {
        return format;
    }
    if let Some(path) = output {
        let inner = path.file_stem().filter(|_| is_gzip_name(path));
        let extension = inner
            .map_or(path, Path::new)
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase);
        return match extension.as_deref() {
            Some("csv") => Format::Csv,
            Some("json") => Format::Json,
            Some("jsonl" | "ndjson") => Format::Jsonl,
            _ => Format::Tsv,
        };
    }
    if stdout_is_terminal {
        Format::Table
    } else {
        Format::Tsv
    }
}

impl Cli {
    pub fn table_null(&self) -> &str {
        self.rows.null.as_deref().unwrap_or("NULL")
    }

    /// Flags that do not apply to `format` are usage errors rather than silently ignored.
    pub fn check(&self, format: Format) -> Result<(), clap::Error> {
        if self.table.is_some() && format != Format::Insert {
            return Err(only("--table", "--format insert", format));
        }
        if self.table.is_none() && format == Format::Insert {
            return Err(usage(
                "--format insert needs --table, the table to insert into".to_owned(),
            ));
        }
        self.rows.check_files(self.output.as_deref())?;
        self.rows.check(format)
    }
}

impl DocumentsArgs {
    pub fn check(&self, format: Format) -> Result<(), clap::Error> {
        if self.to_stage.is_some() && self.pipeline.is_none() && self.file.is_none() {
            return Err(usage("--to-stage needs --pipeline or -f".to_owned()));
        }
        if self.columns.is_some() && matches!(format, Format::Json | Format::Jsonl) {
            return Err(only("--columns", "--format table, tsv and csv", format));
        }
        self.rows.check_files(self.output.as_deref())?;
        self.rows.check(format)
    }
}

impl PointsArgs {
    pub fn check(&self, format: Format) -> Result<(), clap::Error> {
        if self.vectors && format == Format::Table {
            return Err(only(
                "--vectors",
                "--format tsv, csv, json and jsonl",
                format,
            ));
        }
        if self.like.is_some()
            && let Some(limit) = self.limit
            && limit.get() > MOST_SIMILAR
        {
            return Err(usage(format!(
                "--limit takes 1 to {MOST_SIMILAR} with --like, not {limit}"
            )));
        }
        self.rows.check_files(self.output.as_deref())?;
        self.rows.check(format)
    }
}

fn only(flag: &str, formats: &str, format: Format) -> clap::Error {
    usage(format!(
        "{flag} applies to {formats} only, not to --format {}",
        format_name(format)
    ))
}

impl RowArgs {
    /// `None` for a table, which is laid out once its rows are read, and for `INSERT`, whose
    /// options name the table.
    pub fn format(&self, format: Format) -> Option<RowFormat> {
        Some(match format {
            Format::Csv => RowFormat::Csv(CsvOptions {
                delimiter: self.delimiter.map_or(b',', |c| c as u8),
                header: !self.no_header,
                null: self.null.clone().unwrap_or_default(),
                bom: self.bom,
            }),
            Format::Tsv => {
                let defaults = TsvOptions::default();
                RowFormat::Tsv(TsvOptions {
                    header: !self.no_header,
                    null: self.null.clone().unwrap_or(defaults.null),
                })
            }
            Format::Json => RowFormat::Json(JsonLayout::Array),
            Format::Jsonl => RowFormat::Json(JsonLayout::Lines),
            Format::Insert | Format::Table => return None,
        })
    }

    pub fn file_options(&self) -> FileOptions {
        FileOptions {
            gzip: self.gzip,
            split_rows: self.split_rows,
        }
    }

    /// `-o x.csv.gz` is compressed as `-o x.csv --gzip` is.
    pub fn file_options_for(&self, output: Option<&Path>) -> FileOptions {
        FileOptions {
            gzip: self.gzip || output.is_some_and(is_gzip_name),
            ..self.file_options()
        }
    }

    fn check_files(&self, output: Option<&Path>) -> Result<(), clap::Error> {
        for (given, flag) in [
            (self.gzip, "--gzip"),
            (self.split_rows.is_some(), "--split-rows"),
        ] {
            if given && output.is_none() {
                return Err(usage(format!(
                    "{flag} needs -o FILE: it is about files, not the screen or a pipe"
                )));
            }
        }
        Ok(())
    }

    pub fn check(&self, format: Format) -> Result<(), clap::Error> {
        if self.delimiter.is_some() && format != Format::Csv {
            return Err(only("--delimiter", "--format csv", format));
        }
        if self.bom && format != Format::Csv {
            return Err(only("--bom", "--format csv", format));
        }
        if self.no_header && !matches!(format, Format::Csv | Format::Tsv) {
            return Err(only("--no-header", "--format csv and tsv", format));
        }
        if self.null.is_some() && matches!(format, Format::Json | Format::Jsonl | Format::Insert) {
            return Err(only("--null", "--format table, tsv and csv", format));
        }
        if self.insert_rows.is_some() && format != Format::Insert {
            return Err(only("--insert-rows", "--format insert", format));
        }
        if self.split_rows.is_some() && format == Format::Table {
            let formats = "--format tsv, csv, json, jsonl and insert";
            return Err(only("--split-rows", formats, format));
        }
        if let Some(delimiter) = self.delimiter
            && !delimiter.is_ascii()
        {
            return Err(usage(format!(
                "the CSV delimiter must be one ASCII character, not {delimiter:?}"
            )));
        }
        match self.format(format) {
            Some(format) => format
                .sink(io::sink())
                .map(drop)
                .map_err(|error| usage(error.to_string())),
            None => Ok(()),
        }
    }
}

impl SshArgs {
    /// The way the flags give; `None` without `--ssh` or `--ssh-config`.
    pub fn route(&self) -> Result<Option<SshRoute>, String> {
        if let Some(name) = &self.ssh_config {
            check_ssh_alias(name)
                .map_err(|why| format!("cannot use --ssh-config {name:?}: {why}"))?;
            return Ok(Some(SshRoute::Alias(name.clone())));
        }
        let Some(spec) = &self.ssh else {
            return Ok(None);
        };
        let mut server = ssh_server("--ssh", spec, &self.ssh_key, self.ssh_agent)?;
        if let Some(spec) = &self.ssh_jump {
            let jump = ssh_server("--ssh-jump", spec, &self.ssh_jump_key, self.ssh_jump_agent)?;
            server.jump = Some(Box::new(jump));
        }
        Ok(Some(server.into()))
    }
}

/// The user is `$USER` when `spec` names none, as `ssh` does.
fn ssh_server(
    flag: &str,
    spec: &str,
    key: &Option<PathBuf>,
    agent: bool,
) -> Result<SshConfig, String> {
    let auth = match (key, agent) {
        (Some(path), _) => SshAuth::Key { path: path.clone() },
        (None, true) => SshAuth::Agent,
        (None, false) => SshAuth::Password,
    };
    let (user, host, port) = ssh_place(flag, spec)?;
    let user = match user {
        Some(user) => user,
        None => {
            ssh::local_user().ok_or_else(|| format!("give the SSH user: {flag} USER@{spec}"))?
        }
    };
    Ok(SshConfig {
        host,
        port,
        user,
        auth,
        jump: None,
    })
}

/// `[USER@]HOST[:PORT]`, with an IPv6 address in brackets when it has a port.
fn ssh_place(flag: &str, spec: &str) -> Result<(Option<String>, String, Option<u16>), String> {
    let bad = || {
        format!(
            "cannot read {flag} {spec:?}: give USER@HOST or USER@HOST:PORT, with an IPv6 address \
             in brackets"
        )
    };
    let (user, place) = match spec.rsplit_once('@') {
        Some((user, place)) if !user.is_empty() => (Some(user.to_owned()), place),
        Some(_) => return Err(bad()),
        None => (None, spec),
    };
    let (host, port) = if let Some(inner) = place.strip_prefix('[') {
        let (host, after) = inner.split_once(']').ok_or_else(bad)?;
        match after {
            "" => (host, None),
            after => (host, Some(after.strip_prefix(':').ok_or_else(bad)?)),
        }
    } else {
        match place.split_once(':') {
            Some((host, port)) if !port.contains(':') => (host, Some(port)),
            _ => (place, None),
        }
    };
    if host.is_empty() || host.chars().any(char::is_whitespace) {
        return Err(bad());
    }
    let port = port
        .map(|port| {
            port.parse::<u16>()
                .ok()
                .filter(|&port| port > 0)
                .ok_or_else(bad)
        })
        .transpose()?;
    Ok((user, host.to_owned(), port))
}

/// `--read-only` or `--no-read-only`; `None` when neither is given.
pub fn read_only_choice(read_only: bool, no_read_only: bool) -> Option<bool> {
    (read_only || no_read_only).then_some(read_only)
}

pub fn usage(message: String) -> clap::Error {
    Cli::command().error(ErrorKind::ArgumentConflict, message)
}

fn format_name(format: Format) -> &'static str {
    match format {
        Format::Table => "table",
        Format::Tsv => "tsv",
        Format::Csv => "csv",
        Format::Json => "json",
        Format::Jsonl => "jsonl",
        Format::Insert => "insert",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The help and `qd conn` name the same place: `macOS Keychain`, or `keyring` on Linux.
    #[test]
    fn the_help_names_the_keychain_of_this_system() {
        let keychain = format!("{}, never to a file", qd_store::KEYCHAIN_NAME);
        assert!(AFTER_HELP.contains(&keychain), "{AFTER_HELP}");
        let add = Cli::command()
            .find_subcommand("conn")
            .and_then(|conn| conn.find_subcommand("add"))
            .and_then(|add| add.get_about())
            .map(ToString::to_string)
            .unwrap();
        assert!(add.ends_with(qd_store::KEYCHAIN_NAME), "{add}");
    }

    fn every_help(command: &mut clap::Command, text: &mut String) {
        text.push_str(&command.render_long_help().to_string());
        for sub in command.get_subcommands_mut() {
            every_help(sub, text);
        }
    }

    /// Inside a sentence the help says keychain on macOS and keyring on Linux, where no help of any
    /// command says keychain.
    #[test]
    fn the_help_says_keyring_on_linux() {
        let word = qd_store::KEYCHAIN_WORD;
        assert!(
            AFTER_HELP.contains(&format!("the password comes from the {word}")),
            "{AFTER_HELP}"
        );
        assert!(
            AFTER_HELP.contains(&format!(
                "the SSH password\n                               comes from the {word}"
            )),
            "{AFTER_HELP}"
        );
        let mut text = String::new();
        every_help(&mut Cli::command(), &mut text);
        assert!(
            text.contains(&format!("its password stays in the {word}")),
            "{text}"
        );
        assert_eq!(
            text.to_lowercase().contains("keychain"),
            cfg!(not(target_os = "linux"))
        );
    }

    fn gzips(args: &[&str]) -> bool {
        let cli = parse(args);
        cli.rows.file_options_for(cli.output.as_deref()).gzip
    }

    fn points(args: &[&str]) -> Result<PointsArgs, clap::Error> {
        let mut all = vec!["qd", "points", "products", "--conn", "vectors"];
        all.extend_from_slice(args);
        match Cli::try_parse_from(all)?.command {
            Some(Command::Points(args)) => Ok(args),
            other => panic!("{other:?}"),
        }
    }

    fn refused(args: &[&str], format: Format) -> String {
        match points(args).and_then(|args| args.check(format)) {
            Ok(()) => panic!("{args:?} is accepted"),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn flags_of_points_that_do_not_go_together() {
        for (args, part) in [
            (&["--sort", "price", "--like", "1"][..], "cannot be used"),
            (&["--desc"], "--sort <KEY>"),
            (&["--vector", "image"], "--like <ID>"),
            (&["--exact"], "--like <ID>"),
            (&["--like", "one"], "a whole number or a UUID"),
            (&["--limit", "0"], "0"),
            (
                &["--like", "1", "--limit", "1001"],
                "takes 1 to 1000 with --like, not 1001",
            ),
            (&["--format", "insert"], "invalid value 'insert'"),
            (&["--gzip"], "--gzip needs -o FILE"),
            (&["--split-rows", "5"], "--split-rows needs -o FILE"),
            (
                &["--insert-rows", "5"],
                "--insert-rows applies to --format insert only",
            ),
        ] {
            let said = refused(args, Format::Tsv);
            assert!(said.contains(part), "{args:?}: {said}");
        }
        let said = refused(&["--vectors"], Format::Table);
        assert!(said.contains("--vectors applies to --format tsv"), "{said}");
        for args in [
            &[
                "--like", "1", "--limit", "1000", "--vector", "image", "--exact",
            ][..],
            &["--limit", "50000", "--sort", "price", "--desc", "--vectors"],
            &["-o", "a.csv", "--gzip", "--split-rows", "5"],
        ] {
            points(args).unwrap().check(Format::Csv).unwrap();
        }
    }

    #[test]
    fn the_help_of_points_has_no_flag_of_insert() {
        let mut command = Cli::command();
        let help = command
            .find_subcommand_mut("points")
            .unwrap()
            .render_long_help();
        assert!(
            !help.to_string().to_lowercase().contains("insert"),
            "{help}"
        );
    }

    fn parse(args: &[&str]) -> Cli {
        let mut all = vec!["qd", "--url", "postgres://localhost/db"];
        all.extend_from_slice(args);
        Cli::try_parse_from(all).unwrap()
    }

    #[test]
    fn the_format_flag_wins_then_the_output_name_then_the_terminal() {
        let out = Some(Path::new("orders.csv"));
        assert_eq!(pick_format(Some(Format::Json), out, true), Format::Json);
        assert_eq!(pick_format(None, out, true), Format::Csv);
        assert_eq!(
            pick_format(None, Some(Path::new("a.JSONL")), true),
            Format::Jsonl
        );
        assert_eq!(
            pick_format(None, Some(Path::new("a.ndjson")), true),
            Format::Jsonl
        );
        assert_eq!(
            pick_format(None, Some(Path::new("a.json")), true),
            Format::Json
        );
        assert_eq!(
            pick_format(None, Some(Path::new("a.txt")), true),
            Format::Tsv
        );
        assert_eq!(pick_format(None, Some(Path::new("a")), true), Format::Tsv);
        for (name, format) in [
            ("a.csv.gz", Format::Csv),
            ("a.JSONL.GZ", Format::Jsonl),
            ("a.json.gz", Format::Json),
            ("a.gz", Format::Tsv),
            ("a.csv.zip", Format::Tsv),
        ] {
            let path = Some(Path::new(name));
            assert_eq!(pick_format(None, path, true), format, "{name}");
        }
        assert_eq!(pick_format(None, None, true), Format::Table);
        assert_eq!(pick_format(None, None, false), Format::Tsv);
    }

    #[test]
    fn sql_may_start_with_a_comment() {
        let cli = parse(&["-e", "-- note\nselect 1"]);
        assert_eq!(cli.execute.as_deref(), Some("-- note\nselect 1"));
    }

    #[test]
    fn execute_and_file_do_not_go_together() {
        let error = Cli::try_parse_from([
            "qd",
            "--url",
            "postgres://localhost/db",
            "-e",
            "select 1",
            "-f",
            "a.sql",
        ])
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::ArgumentConflict);
        assert_eq!(error.exit_code(), 2);
    }

    #[test]
    fn url_or_conn_but_not_both() {
        let cli = Cli::try_parse_from(["qd", "--conn", "local-pg", "-e", "select 1"]).unwrap();
        assert_eq!(cli.conn.as_deref(), Some("local-pg"));
        assert_eq!(cli.url, None);
        let error = Cli::try_parse_from([
            "qd",
            "--conn",
            "a",
            "--url",
            "postgres://localhost/db",
            "-e",
            "select 1",
        ])
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::ArgumentConflict);
        let error = Cli::try_parse_from(["qd", "-e", "select 1"]).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);
        assert_eq!(error.exit_code(), 2);
    }

    #[test]
    fn conn_commands() {
        let cli = Cli::try_parse_from(["qd", "conn", "add", "pg", "--url", "postgres://h/db"]);
        let Some(Command::Conn {
            action: ConnCommand::Add {
                name, url, no_test, ..
            },
        }) = cli.unwrap().command
        else {
            panic!("expected conn add");
        };
        assert_eq!(
            (name.as_str(), url.as_str(), no_test),
            ("pg", "postgres://h/db", false)
        );
        let cli = Cli::try_parse_from(["qd", "conn", "list", "--format", "json"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Conn {
                action: ConnCommand::List {
                    format: Some(Format::Json)
                }
            })
        ));
        let error =
            Cli::try_parse_from(["qd", "--url", "postgres://h/db", "conn", "list"]).unwrap_err();
        assert_eq!(error.exit_code(), 2);
    }

    #[test]
    fn safety_flags() {
        let cli = parse(&[
            "--read-only",
            "--single-transaction",
            "--yes",
            "-e",
            "select 1",
        ]);
        assert!(cli.read_only && cli.single_transaction && cli.yes);
        let error = Cli::try_parse_from([
            "qd",
            "--url",
            "postgres://h/db",
            "--single-transaction",
            "--continue-on-error",
        ])
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::ArgumentConflict);
        assert_eq!(error.exit_code(), 2);
    }

    #[test]
    fn conn_environment_and_read_only_flags() {
        let edit = |args: &[&str]| {
            let mut all = vec!["qd", "conn", "edit", "pg"];
            all.extend_from_slice(args);
            Cli::try_parse_from(all)
        };
        let Some(Command::Conn {
            action:
                ConnCommand::Edit {
                    env,
                    no_env,
                    read_only,
                    no_read_only,
                    ..
                },
        }) = edit(&["--env", "production"]).unwrap().command
        else {
            panic!("expected conn edit");
        };
        assert_eq!(env.as_deref(), Some("production"));
        assert_eq!((no_env, read_only, no_read_only), (false, false, false));
        assert!(edit(&["--no-read-only"]).is_ok());
        assert!(edit(&["--no-env"]).is_ok());
        for args in [
            &["--env", "x", "--no-env"][..],
            &["--read-only", "--no-read-only"],
            &[],
        ] {
            let error = edit(args).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{args:?}");
        }
        let add = Cli::try_parse_from([
            "qd",
            "conn",
            "add",
            "pg",
            "--url",
            "postgres://h/db",
            "--env",
            "Staging",
            "--read-only",
        ]);
        let Some(Command::Conn {
            action: ConnCommand::Add { env, read_only, .. },
        }) = add.unwrap().command
        else {
            panic!("expected conn add");
        };
        assert_eq!((env.as_deref(), read_only), (Some("Staging"), true));
        assert_eq!(read_only_choice(false, false), None);
        assert_eq!(read_only_choice(true, false), Some(true));
        assert_eq!(read_only_choice(false, true), Some(false));
    }

    #[test]
    fn flags_that_do_not_fit_the_format_are_errors() {
        assert!(parse(&["--bom"]).check(Format::Csv).is_ok());
        assert!(parse(&["--bom"]).check(Format::Json).is_err());
        assert!(parse(&["--delimiter", ";"]).check(Format::Tsv).is_err());
        assert!(parse(&["--no-header"]).check(Format::Tsv).is_ok());
        assert!(parse(&["--no-header"]).check(Format::Table).is_err());
        assert!(parse(&["--null", "-"]).check(Format::Table).is_ok());
        assert!(parse(&["--null", "-"]).check(Format::Jsonl).is_err());
        let error = parse(&["--bom"]).check(Format::Json).unwrap_err();
        assert_eq!(error.exit_code(), 2);
        assert!(
            error
                .to_string()
                .contains("--bom applies to --format csv only, not to --format json"),
            "{error}"
        );
    }

    #[test]
    fn compressed_and_split_files_need_a_file() {
        for flags in [&["--gzip"][..], &["--split-rows", "10"]] {
            let error = parse(flags).check(Format::Csv).unwrap_err();
            assert_eq!(error.exit_code(), 2);
            let message = format!("{} needs -o FILE", flags[0]);
            assert!(error.to_string().contains(&message), "{error}");
            let mut with_file = flags.to_vec();
            with_file.extend(["-o", "a.csv"]);
            assert!(parse(&with_file).check(Format::Csv).is_ok());
        }
        let split = parse(&["--split-rows", "10", "-o", "a.txt"]);
        assert!(split.check(Format::Table).is_err());
        assert!(parse(&["--gzip", "-o", "a"]).check(Format::Table).is_ok());
        for bad in ["0", "-1", "1.5", "x"] {
            let flag = format!("--split-rows={bad}");
            let all = ["qd", "--url", "postgres://localhost/db", &flag, "-o", "a"];
            assert_eq!(Cli::try_parse_from(all).unwrap_err().exit_code(), 2);
        }
    }

    #[test]
    fn a_name_ending_in_gz_is_compressed() {
        assert!(gzips(&["-o", "a.csv.gz"]));
        assert!(gzips(&["-o", "a.csv.GZ"]));
        assert!(gzips(&["-o", "a.csv", "--gzip"]));
        assert!(!gzips(&["-o", "a.csv"]));
    }

    #[test]
    fn options_the_sinks_refuse_are_usage_errors() {
        assert!(parse(&["--delimiter", "é"]).check(Format::Csv).is_err());
        assert!(parse(&["--delimiter", "\""]).check(Format::Csv).is_err());
        assert!(
            parse(&["--delimiter", ";", "--null", "a;b"])
                .check(Format::Csv)
                .is_err()
        );
        assert!(parse(&["--null", "a\tb"]).check(Format::Tsv).is_err());
        assert!(parse(&["--delimiter", ";"]).check(Format::Csv).is_ok());
    }

    fn route(args: &[&str]) -> Result<Option<SshRoute>, String> {
        let mut all = vec![
            "qd",
            "--url",
            "postgres://db.internal/app",
            "-e",
            "select 1",
        ];
        all.extend_from_slice(args);
        Cli::try_parse_from(all).unwrap().ssh.route()
    }

    fn ssh(args: &[&str]) -> Result<Option<SshConfig>, String> {
        Ok(route(args)?.map(|route| match route {
            SshRoute::Server(server) => server,
            SshRoute::Alias(name) => panic!("{name} is a name"),
        }))
    }

    #[test]
    fn ssh_flags_give_the_ssh_settings() {
        let config = ssh(&["--ssh", "deploy@bastion.example.com"])
            .unwrap()
            .unwrap();
        assert_eq!(
            config,
            SshConfig {
                host: "bastion.example.com".into(),
                port: None,
                user: "deploy".into(),
                auth: SshAuth::Password,
                jump: None,
            }
        );
        let config = ssh(&[
            "--ssh",
            "deploy@10.0.0.5:2222",
            "--ssh-key",
            "~/.ssh/id_ed25519",
        ])
        .unwrap()
        .unwrap();
        assert_eq!(
            (config.host.as_str(), config.port),
            ("10.0.0.5", Some(2222))
        );
        assert_eq!(
            config.auth,
            SshAuth::Key {
                path: "~/.ssh/id_ed25519".into()
            }
        );
        let config = ssh(&["--ssh", "a@b@[::1]:22", "--ssh-agent"])
            .unwrap()
            .unwrap();
        assert_eq!(
            (config.user.as_str(), config.host.as_str(), config.port),
            ("a@b", "::1", Some(22))
        );
        assert_eq!(config.auth, SshAuth::Agent);
        let config = ssh(&["--ssh", "deploy@fe80::1"]).unwrap().unwrap();
        assert_eq!((config.host.as_str(), config.port), ("fe80::1", None));
        let config = ssh(&["--ssh", "deploy@[fe80::1]"]).unwrap().unwrap();
        assert_eq!((config.host.as_str(), config.port), ("fe80::1", None));
        assert_eq!(ssh(&[]).unwrap(), None);
    }

    #[test]
    fn a_jump_host_has_a_login_of_its_own() {
        let server = |args: &[&str]| {
            let mut all = vec!["--ssh", "deploy@10.0.3.4", "--ssh-agent"];
            all.extend_from_slice(args);
            ssh(&all).unwrap().unwrap()
        };
        let config = server(&["--ssh-jump", "ops@bastion.example.com:2222"]);
        assert_eq!(config.auth, SshAuth::Agent);
        assert_eq!(
            config.jump.as_deref(),
            Some(&SshConfig {
                host: "bastion.example.com".into(),
                port: Some(2222),
                user: "ops".into(),
                auth: SshAuth::Password,
                jump: None,
            })
        );
        let auth = |args: &[&str]| server(args).jump.unwrap().auth;
        assert_eq!(
            auth(&["--ssh-jump", "ops@b", "--ssh-jump-agent"]),
            SshAuth::Agent
        );
        assert_eq!(
            auth(&["--ssh-jump", "ops@b", "--ssh-jump-key", "k"]),
            SshAuth::Key { path: "k".into() }
        );
        let error = ssh(&["--ssh", "a@b", "--ssh-jump", "ops@"]).unwrap_err();
        assert!(
            error.starts_with("cannot read --ssh-jump \"ops@\""),
            "{error}"
        );
    }

    #[test]
    fn a_name_in_the_ssh_config() {
        assert_eq!(
            route(&["--ssh-config", "acme-db"]).unwrap(),
            Some(SshRoute::Alias("acme-db".into()))
        );
        for name in ["", "a b", "a;b", "acme-*"] {
            let error = route(&["--ssh-config", name]).unwrap_err();
            assert!(
                error.starts_with(&format!("cannot use --ssh-config {name:?}: ")),
                "{error}"
            );
        }
        // A name that starts with a dash is another flag to clap, and one `ssh` never sees.
        let error = route(&["--ssh-config=-oProxyCommand=x"]).unwrap_err();
        assert!(error.contains("cannot start with `-`"), "{error}");
    }

    #[test]
    fn ssh_flags_that_cannot_be_read() {
        for spec in [
            "@host",
            "deploy@",
            "deploy@host:",
            "deploy@host:0",
            "deploy@host:65536",
            "deploy@host:ssh",
            "deploy@[::1",
            "deploy@[::1]2222",
            "deploy@a b",
        ] {
            let error = ssh(&["--ssh", spec]).unwrap_err();
            assert!(error.contains("USER@HOST"), "{spec}: {error}");
        }
        for args in [
            &["--ssh-key", "k"][..],
            &["--ssh-agent"],
            &["--ssh", "a@b", "--ssh-key", "k", "--ssh-agent"],
            &["--ssh-jump", "a@b"],
            &["--ssh", "a@b", "--ssh-jump-key", "k"],
            &["--ssh", "a@b", "--ssh-jump-agent"],
            &[
                "--ssh",
                "a@b",
                "--ssh-jump",
                "c@d",
                "--ssh-jump-key",
                "k",
                "--ssh-jump-agent",
            ],
            &["--ssh", "a@b", "--ssh-config", "acme-db"],
            &["--ssh-config", "acme-db", "--ssh-jump", "c@d"],
            &["--ssh-config", "acme-db", "--ssh-key", "k"],
            &["--ssh-config", "acme-db", "--ssh-agent"],
        ] {
            let mut all = vec!["qd", "--url", "postgres://h/db", "-e", "select 1"];
            all.extend_from_slice(args);
            let error = Cli::try_parse_from(all).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{args:?}");
        }
    }

    #[test]
    fn import_takes_a_file_a_table_and_a_target() {
        let cli = Cli::try_parse_from([
            "qd",
            "import",
            "--conn",
            "pg",
            "--table",
            "public.orders",
            "--delimiter",
            ";",
            "--no-header",
            "--null",
            "NULL",
            "orders.csv",
        ])
        .unwrap();
        let Some(Command::Import(args)) = cli.command else {
            panic!("expected import");
        };
        assert_eq!(args.file, Path::new("orders.csv"));
        assert_eq!(
            (args.table.as_str(), args.conn.as_deref(), args.delimiter),
            ("public.orders", Some("pg"), Some(';'))
        );
        assert!(args.no_header);
        assert_eq!(args.null.as_deref(), Some("NULL"));
        for args in [
            &["import", "--table", "t", "a.csv"][..],
            &["import", "--conn", "pg", "a.csv"],
            &["import", "--conn", "pg", "--table", "t"],
            &[
                "import",
                "--conn",
                "pg",
                "--url",
                "postgres://h/db",
                "--table",
                "t",
                "a.csv",
            ],
        ] {
            let mut all = vec!["qd"];
            all.extend_from_slice(args);
            let error = Cli::try_parse_from(all).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{args:?}");
        }
    }

    #[test]
    fn check_takes_sql_a_target_and_quiet() {
        let cli = Cli::try_parse_from([
            "qd",
            "check",
            "--conn",
            "pg",
            "-q",
            "-e",
            "-- note\nselect 1",
        ])
        .unwrap();
        let Some(Command::Check(args)) = cli.command else {
            panic!("expected check");
        };
        assert_eq!(
            (args.conn.as_deref(), args.execute.as_deref(), args.quiet),
            (Some("pg"), Some("-- note\nselect 1"), true)
        );
        for args in [
            &["check", "-e", "select 1"][..],
            &["check", "--conn", "pg", "--url", "postgres://h/db"],
            &["check", "--conn", "pg", "-e", "select 1", "-f", "a.sql"],
            &["check", "--conn", "pg", "--format", "csv"],
            &["check", "--conn", "pg", "-o", "out.csv"],
            &["check", "--conn", "pg", "--yes"],
        ] {
            let mut all = vec!["qd"];
            all.extend_from_slice(args);
            let error = Cli::try_parse_from(all).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{args:?}");
        }
    }

    #[test]
    fn conn_edit_takes_the_ssh_flags() {
        let edit = |args: &[&str]| {
            let mut all = vec!["qd", "conn", "edit", "pg"];
            all.extend_from_slice(args);
            Cli::try_parse_from(all)
        };
        for args in [
            &["--ssh", "a@b"][..],
            &["--no-ssh"],
            &["--ssh-password"],
            &["--ssh", "a@b", "--ssh-agent"],
            &["--ssh", "a@b", "--ssh-jump", "c@d", "--ssh-jump-password"],
            &["--ssh-jump-password"],
            &["--ssh-config", "acme-db"],
            &["--ssh-config", "acme-db", "--ssh-password"],
        ] {
            assert!(edit(args).is_ok(), "{args:?}");
        }
        for args in [
            &["--ssh", "a@b", "--no-ssh"][..],
            &["--no-ssh", "--ssh-password"],
            &["--no-ssh", "--ssh-jump-password"],
            &["--no-ssh", "--ssh-config", "acme-db"],
            &["--no-ssh", "--ssh-agent"],
            &["--no-ssh", "--ssh-jump", "c@d"],
            &["--ssh-config", "acme-db", "--ssh-jump-password"],
            &["--ssh-agent"],
        ] {
            assert_eq!(edit(args).unwrap_err().exit_code(), 2, "{args:?}");
        }
    }

    #[test]
    fn a_dialect_for_each_product() {
        let dialect = |word: &str| -> Result<Option<DbKind>, clap::Error> {
            let cli = Cli::try_parse_from(["qd", "format", "--dialect", word])?;
            match cli.command {
                Some(Command::Format { dialect, .. }) => Ok(dialect),
                _ => panic!("not qd format"),
            }
        };
        for kind in DbKind::ALL {
            for word in kind.schemes() {
                assert_eq!(dialect(word).unwrap(), Some(kind), "{word}");
            }
        }
        for word in ["postgresql", "mssql", "oracle", "MySQL"] {
            assert_eq!(dialect(word).unwrap_err().exit_code(), 2, "{word}");
        }
    }

    #[test]
    fn null_defaults_per_format() {
        let null = |cli: &Cli, format| match cli.rows.format(format) {
            Some(RowFormat::Csv(options)) => options.null,
            Some(RowFormat::Tsv(options)) => options.null,
            _ => panic!("{format:?} has no NULL text"),
        };
        for (args, csv, tsv, table) in [
            (&[][..], "", "\\N", "NULL"),
            (&["--null", "-"], "-", "-", "-"),
        ] {
            let cli = parse(args);
            assert_eq!(null(&cli, Format::Csv), csv);
            assert_eq!(null(&cli, Format::Tsv), tsv);
            assert_eq!(cli.table_null(), table);
        }
    }
}
