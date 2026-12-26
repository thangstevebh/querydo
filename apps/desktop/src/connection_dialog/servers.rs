//! The servers of one database that hold the same data: several of them in the Host field, the boxes
//! under it, and a whole address pasted there, which goes into the fields.

use std::collections::BTreeMap;

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{ConnectionConfig, Database, HostPort, ServerSet, TlsMode, UrlRead};
use rust_i18n::t;
use secrecy::ExposeSecret as _;

use super::{ConnectionDialog, Field, Kind, Problem, Status, refuse_address, tls::TlsChoice};
use crate::connect;
use crate::dialog;
use crate::ui::toggle::Checkbox;
use crate::ui::{self, Size, Tone};

/// What the dialog keeps of the servers besides its fields.
pub(super) struct Servers {
    /// Find the servers through DNS.
    pub srv: bool,
    /// Connect to this server only; counts while the Host field names one server.
    pub direct: bool,
    /// The name an address or the saved connection gives the replica set, and the Host text it goes
    /// with: other servers are another set.
    name: Option<(String, String)>,
    /// The options the dialog has no field for, and the database they are of.
    options: (Database, BTreeMap<String, String>),
    /// The Host text before the last change, which a paste that cannot be read brings back.
    seen: String,
    /// The line after a paste.
    pub filled: Option<SharedString>,
}

impl Servers {
    pub fn new(kind: Kind, config: Option<&ConnectionConfig>, host: &str) -> Self {
        let set = config.map(|config| &config.set);
        Self {
            srv: set.is_some_and(|set| set.srv),
            direct: set.is_some_and(|set| set.direct),
            name: set
                .and_then(|set| set.name.clone())
                .map(|name| (host.to_owned(), name)),
            options: (
                kind.db,
                config
                    .map(|config| config.options.clone())
                    .unwrap_or_default(),
            ),
            seen: host.to_owned(),
            filled: None,
        }
    }

    pub fn options(&self, db: Database) -> BTreeMap<String, String> {
        match self.options.0 == db {
            true => self.options.1.clone(),
            false => BTreeMap::new(),
        }
    }
}

/// The Host field of a saved connection or an address: each server after the first with its port,
/// unless that is the one in the Port field.
pub(super) fn host_text(config: &ConnectionConfig) -> String {
    let host = config.host.clone().unwrap_or_default();
    if config.set.more.is_empty() {
        return host;
    }
    let default = config.kind.reach().default_port;
    let shared = config.port.or(default);
    let first = HostPort { host, port: None };
    let more = config.set.more.iter().map(|server| HostPort {
        host: server.host.clone(),
        port: server.port.or(default).filter(|port| Some(*port) != shared),
    });
    let servers: Vec<String> = [first]
        .into_iter()
        .chain(more)
        .map(|server| server.to_string())
        .collect();
    servers.join(", ")
}

/// The servers in the Host field; `port` is of those that name none.
fn read_hosts(text: &str, port: Option<u16>) -> qd_core::Result<Vec<HostPort>> {
    text.split(',')
        .map(str::trim)
        .filter(|server| !server.is_empty())
        .map(|server| {
            let server = match server.parse::<std::net::Ipv6Addr>() {
                Ok(_) => HostPort {
                    host: server.to_owned(),
                    port: None,
                },
                Err(_) => server.parse()?,
            };
            Ok(HostPort {
                port: server.port.or(port),
                ..server
            })
        })
        .collect()
}

/// The database of an address whose servers and login go into the fields.
fn database_of(address: &str) -> Option<Database> {
    let (scheme, _) = address.trim().split_once("://")?;
    Database::from_scheme(&scheme.to_ascii_lowercase()).filter(|db| db.reach().server_set)
}

/// The words never hold the address, which may have a password in it.
fn read_address(address: &str) -> Result<UrlRead, SharedString> {
    let read = ConnectionConfig::read_url(address);
    // A `/`, `?` or `#` in the password ends the servers before the `@`, and the rest of it would
    // show as a database or an option.
    let rest = address.split_once("://").map_or("", |(_, rest)| rest);
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (servers, after) = rest.split_at(end);
    if !servers.contains('@') && after.contains('@') {
        return Err(t!("connection.address_password").into());
    }
    read.map_err(|error| connect::whole_sentence(&error))
}

/// The address the clipboard just put into the field.
fn pasted(text: &str, clipboard: Option<String>) -> Option<String> {
    // As the field takes it.
    let put = clipboard?.replace('\n', "");
    (database_of(&put).is_some() && text.contains(&put)).then_some(put)
}

impl ConnectionDialog {
    /// The host names in the field, as far as they can be read.
    fn hosts(&self, cx: &App) -> Vec<String> {
        let text = self.text(&self.host, cx);
        if !self.kind.reach().server_set {
            return vec![text];
        }
        match read_hosts(&text, None) {
            Ok(servers) => servers.into_iter().map(|server| server.host).collect(),
            Err(_) => vec![text],
        }
    }

    /// One server elsewhere is enough for TLS that checks: every server gets the same settings.
    pub(super) fn default_tls(&self, cx: &App) -> TlsMode {
        if self.kind.reach().server_set && self.servers.srv {
            return TlsMode::VerifyFull;
        }
        self.hosts(cx)
            .iter()
            .map(|host| TlsMode::default_for(Some(host.as_str()).filter(|host| !host.is_empty())))
            .find(|mode| *mode != TlsMode::Disable)
            .unwrap_or(TlsMode::Disable)
    }

    /// Host, Port, the boxes under them and Login database, into `config`.
    pub(super) fn fill_servers(
        &self,
        config: &mut ConnectionConfig,
        cx: &App,
    ) -> Result<(), Problem> {
        let problem = |text: SharedString| Problem::new(text, Some(Field::Host));
        let text = self.text(&self.host, cx);
        if database_of(&text).is_some() {
            return Err(problem(match read_address(&text) {
                Ok(_) => t!("connection.address_in_host").into(),
                Err(reason) => reason,
            }));
        }
        refuse_address(Some(&text), Field::Host)?;
        let srv = self.servers.srv;
        let port = config.port.take().filter(|_| !srv);
        let mut servers = read_hosts(&text, port)
            .map_err(|error| problem(connect::whole_sentence(&error)))?
            .into_iter();
        let first = servers.next();
        let more: Vec<HostPort> = servers.collect();
        config.host = first.as_ref().map(|server| server.host.clone());
        config.port = first.and_then(|server| server.port);
        if srv && (config.host.is_none() || config.port.is_some() || !more.is_empty()) {
            return Err(problem(t!("connection.one_dns_name").into()));
        }
        let login = self.text(&self.login_database, cx);
        config.set = ServerSet {
            srv,
            direct: self.servers.direct && !srv && more.is_empty(),
            more,
            name: self
                .servers
                .name
                .as_ref()
                .filter(|(hosts, _)| *hosts == text)
                .map(|(_, name)| name.clone()),
            auth_database: Some(login).filter(|name| !name.is_empty()),
        };
        Ok(())
    }

    /// An address pasted into Host goes into the fields. What was there before comes back when it
    /// cannot be read, so no password stays in sight.
    pub(super) fn host_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.host.read(cx).value().to_string();
        let before = std::mem::replace(&mut self.servers.seen, text.clone());
        self.servers.filled = None;
        cx.notify();
        if !text.contains("://") {
            return;
        }
        let clipboard = cx.read_from_clipboard().and_then(|item| item.text());
        if let Some(address) = pasted(&text, clipboard)
            && !self.take_address(&address, window, cx)
        {
            self.servers.seen = before.clone();
            self.host
                .update(cx, |state, cx| state.set_value(before, window, cx));
        }
    }

    /// An address typed by hand goes into the fields once it is whole.
    pub(super) fn host_left(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(&self.host, cx);
        if database_of(&text).is_some() {
            self.take_address(&text, window, cx);
        }
    }

    /// Whether the address could be read; the message says why not.
    fn take_address(&mut self, address: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(db) = database_of(address) else {
            return false;
        };
        let read = match read_address(address.trim()) {
            Ok(read) => read,
            Err(reason) => {
                self.show(Tone::Err, reason, cx);
                return false;
            }
        };
        self.set_kind(Kind::first(db), window, cx);
        let config = read.config;
        let hosts = host_text(&config);
        let port = config.port.or(db.reach().default_port);
        let path = |path: Option<&std::path::PathBuf>| {
            path.map(|path| path.display().to_string())
                .unwrap_or_default()
        };
        let set = &config.set;
        for (input, value) in [
            (&self.host, hosts.clone()),
            (
                &self.port,
                port.map(|port| port.to_string()).unwrap_or_default(),
            ),
            (&self.database, config.database.clone().unwrap_or_default()),
            (&self.user, config.user.clone().unwrap_or_default()),
            (
                &self.login_database,
                set.auth_database.clone().unwrap_or_default(),
            ),
            (&self.ca_file, path(config.tls.ca_file.as_ref())),
            (&self.client_cert, path(config.tls.client_cert.as_ref())),
            (&self.client_key, path(config.tls.client_key.as_ref())),
        ] {
            input.update(cx, |state, cx| state.set_value(value, window, cx));
        }
        // An address with a user and no password leaves the one typed or saved.
        let secret = match read.secret {
            Some(secret) => Some(SharedString::from(secret.expose_secret().to_owned())),
            None if config.user.is_none() => Some(SharedString::default()),
            None => None,
        };
        if let Some(secret) = secret {
            self.password
                .update(cx, |state, cx| state.set_value(secret, window, cx));
        }
        self.tls = match config.tls.mode {
            Some(mode) => TlsChoice::Chosen(mode),
            None => TlsChoice::Default,
        };
        self.servers = Servers {
            srv: set.srv,
            direct: set.direct,
            name: set.name.clone().map(|name| (hosts.clone(), name)),
            options: (db, config.options.clone()),
            seen: hosts,
            filled: Some(match read.ignored.is_empty() {
                true => t!("connection.filled").into(),
                false => t!(
                    "connection.filled_left_out",
                    options = read.ignored.join(", ")
                )
                .into(),
            }),
        };
        self.status = Status::Idle;
        cx.notify();
        true
    }

    /// Host and Port, and for a database of several servers what finds them.
    pub(super) fn host_field(
        &self,
        seen_from: Option<SharedString>,
        working: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let set = self.kind.reach().server_set;
        let srv = set && self.servers.srv;
        let input = |state: &Entity<gpui_kit::component::input::InputState>, id: &'static str| {
            ui::input::input(state, id, Size::Regular).disabled(working)
        };
        let port = match srv {
            true => input(&self.dns_port, "field-port").disabled(true),
            false => input(&self.port, "field-port"),
        };
        let pair = h_flex()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(input(&self.host, "field-host")),
            )
            .child(div().w(px(80.)).flex_none().child(port));
        v_flex()
            .child(pair)
            .children(seen_from.map(|text| ui::field::hint(text, cx)))
            .when(set, |field| field.child(self.server_boxes(working, cx)))
    }

    fn server_boxes(&self, working: bool, cx: &mut Context<Self>) -> Div {
        let srv = self.servers.srv;
        let several = !srv && self.hosts(cx).len() > 1;
        let direct = self.servers.direct && !several;
        let hint: Option<SharedString> = match (several, direct) {
            _ if srv => None,
            (true, _) => Some(t!("connection.hint.several_servers").into()),
            (false, true) => Some(t!("connection.hint.this_server").into()),
            (false, false) => None,
        };
        let row = |checkbox: Checkbox| div().mt(px(7.)).child(checkbox);
        v_flex()
            .child(row(Checkbox::new(
                "field-dns",
                t!("connection.field.dns"),
                srv,
                dialog::background(cx),
                ui::listen(cx, |this: &mut Self, _, cx| {
                    this.servers.srv = !this.servers.srv;
                    cx.notify();
                }),
            )
            .disabled(working)))
            .when(!srv, |boxes| {
                boxes.child(row(Checkbox::new(
                    "field-this-server",
                    t!("connection.field.this_server"),
                    direct,
                    dialog::background(cx),
                    ui::listen(cx, |this: &mut Self, _, cx| {
                        this.servers.direct = !this.servers.direct;
                        cx.notify();
                    }),
                )
                .disabled(working || several)))
            })
            .children(hint.map(|text| {
                ui::field::hint(text.clone(), cx)
                    .id("field-host-hint")
                    .test_support()
                    .aria_label(text)
            }))
    }
}

#[cfg(test)]
mod tests {
    use qd_core::{ConnectionConfig, HostPort};

    use super::{database_of, host_text, pasted, read_address, read_hosts};

    fn servers(text: &str, port: Option<u16>) -> Vec<String> {
        let servers = read_hosts(text, port).unwrap();
        servers.iter().map(HostPort::to_string).collect()
    }

    #[test]
    fn the_port_field_is_of_the_servers_that_name_none() {
        assert_eq!(
            servers("db1.internal, db2.internal:27018,", Some(27017)),
            ["db1.internal:27017", "db2.internal:27018"]
        );
        assert_eq!(servers("::1", Some(27017)), ["[::1]:27017"]);
        assert_eq!(
            servers("[::1]:27018, [::2]", Some(1)),
            ["[::1]:27018", "[::2]:1"]
        );
        assert_eq!(servers("", Some(27017)), [""; 0]);
        assert_eq!(servers("localhost", None), ["localhost"]);
        for bad in ["db1:0", "db1:port", ":27017", "db1:27017:1", "[::1"] {
            assert!(read_hosts(bad, None).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_field_and_the_servers_say_the_same() {
        for (address, shown) in [
            ("mongodb://db1", "db1"),
            ("mongodb://db1:27018", "db1"),
            ("mongodb://[::1]:27018", "::1"),
            ("mongodb://db1,db2:27018", "db1, db2:27018"),
            ("mongodb://db1:27018,db2:27018", "db1, db2"),
            ("mongodb://db1:27018,db2", "db1, db2:27017"),
            ("mongodb://[::1],[::2]:27018", "[::1], [::2]:27018"),
        ] {
            let config = ConnectionConfig::read_url(address).unwrap().config;
            let text = host_text(&config);
            assert_eq!(text, shown, "{address}");
            let port = config.port.or(Some(27017));
            let whole = |host: &str, port: Option<u16>| {
                HostPort {
                    host: host.to_owned(),
                    port: port.or(Some(27017)),
                }
                .to_string()
            };
            let mut expected = vec![whole(config.host.as_deref().unwrap(), config.port)];
            expected.extend(config.set.more.iter().map(|s| whole(&s.host, s.port)));
            assert_eq!(servers(&text, port), expected, "{address}");
        }
    }

    #[test]
    fn a_paste_is_told_from_the_text_around_it() {
        let paste = |text: &str, clipboard: &str| pasted(text, Some(clipboard.to_owned()));
        let address = Some("mongodb://u@localhost".to_owned());
        for text in [
            "mongodb://u@localhost",
            "localhostmongodb://u@localhost",
            "mongodb://u@localhostlocalhost",
        ] {
            assert_eq!(paste(text, "mongodb://u@localhost"), address, "{text}");
        }
        assert_eq!(
            paste("mongodb://u@localhost", "mongodb://u@\nlocalhost"),
            address
        );
        assert_eq!(paste("mongodb://", "localhost"), None);
        assert_eq!(paste("mongodb://a", "mongodb://b"), None);
        assert_eq!(paste("postgres://a", "postgres://a"), None);
        assert_eq!(pasted("mongodb://a", None), None);
    }

    #[test]
    fn only_an_address_of_several_servers_is_split() {
        assert!(database_of("mongodb+srv://a").is_some());
        assert!(database_of(" MongoDB://a").is_some());
        for other in ["localhost", "postgres://a", "qdrant://a", "://a", ""] {
            assert!(database_of(other).is_none(), "{other}");
        }
    }

    #[test]
    fn no_problem_of_an_address_repeats_it() {
        for (address, said) in [
            (
                "mongodb://app:s3cret@h/?authMechanism=MONGODB-AWS",
                "querydo cannot log in with MONGODB-AWS yet. It can use a password or a client \
                 certificate.",
            ),
            (
                "mongodb://app:s3?cret=1@h/shop",
                "The address cannot be read. In a password, write / as %2F, ? as %3F and # as %23.",
            ),
            (
                "mongodb://app:s3/cret@h/shop",
                "The address cannot be read. In a password, write / as %2F, ? as %3F and # as %23.",
            ),
            (
                "mongodb://app:12?cret@h/shop?a=1",
                "The address cannot be read. In a password, write / as %2F, ? as %3F and # as %23.",
            ),
            (
                "mongodb://app:12/cret@h",
                "The address cannot be read. In a password, write / as %2F, ? as %3F and # as %23.",
            ),
            (
                "mongodb://app:s3cret@h:port",
                "Not a URL: invalid port number.",
            ),
            (
                "mongodb://app:s3cret@h1,h2:port",
                "Each server is written host or host:port, with a comma between two.",
            ),
            (
                "mongodb+srv://app:s3cret@h:27017",
                "A mongodb+srv address has one host name and no port: DNS names the servers.",
            ),
        ] {
            let error = read_address(address).err().unwrap();
            assert_eq!(error, said, "{address}");
            assert!(!error.contains("cret"));
        }
        let read = read_address("mongodb://app:s3cret@h/shop?w=majority").unwrap();
        assert_eq!(read.ignored, ["w"]);
    }
}
