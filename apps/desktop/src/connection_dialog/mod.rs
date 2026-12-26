//! New Connection and Edit Connection, with the tabs General, SSH and TLS. Save tries the
//! connection first, as `qd conn add` does; the passwords go to the keychain.

mod general;
pub mod hint;
mod servers;
mod ssh;
mod tls;

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::h_flex;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{
    Capabilities, ConnectionConfig, Database, DbKind, EXACT_FLOATS, Login, Reach, ReachedBy, Reads,
    SshHop, SshRoute,
};
use qd_store::{
    AddOptions, ConnectionFolder, ConnectionId, Environment, EnvironmentId, FolderChoice, FolderId,
    MissingSecret, MySqlProduct, PasswordStorage, PasswordUpdate, Prompt, SavedConnection,
    SecretKind, Update,
};
use rust_i18n::t;
use secrecy::SecretString;

use crate::connect::{self, Credentials, Failure, Secret};
use crate::dialog::{self, Confirm, Dismiss};
use crate::file_panel;
use crate::sidebar::Connections;
use crate::theme::{TEXT_SM, color, tokens};
use crate::ui;
use crate::ui::Tone;
use crate::ui::button::Look;
use crate::ui::menu::MenuState;
use crate::watchdog;

pub use hint::{Fix, Hint};
use servers::Servers;
use ssh::{Auth, NameLook, ServerFields, Way};
use tls::TlsChoice;

/// Where [`dialog::overlay`] puts the dialog, and the room left under it.
const OVERLAY_TOP: f32 = 64.;
const OVERLAY_BOTTOM: f32 = 16.;

/// A choice of Type: one of the products of a [`Database`]. MySQL and MariaDB are one kind to the
/// engine.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Kind {
    db: Database,
    /// In [`Database::products`].
    product: usize,
}

impl Kind {
    /// In the order of the choice: servers, then files, then what takes no SQL.
    pub fn all() -> Vec<Self> {
        let mut all: Vec<Self> = Database::ALL
            .into_iter()
            .flat_map(|db| (0..db.products().len()).map(move |product| Self { db, product }))
            .collect();
        all.sort_by_key(|kind| (!kind.takes_sql(), kind.is_file()));
        all
    }

    /// A connection saved without a product is shown as the first one of its kind.
    pub fn of(saved: &SavedConnection) -> Self {
        let db = saved.config.kind;
        let product = saved.product.and_then(|product| {
            let mut names = db.products().iter();
            names.position(|name| *name == product.name())
        });
        Self {
            db,
            product: product.unwrap_or_default(),
        }
    }

    fn first(db: Database) -> Self {
        Self { db, product: 0 }
    }

    fn reach(self) -> Reach {
        self.db.reach()
    }

    fn can(self) -> Option<Capabilities> {
        self.db.sql().map(DbKind::capabilities)
    }

    fn takes_sql(self) -> bool {
        self.db.sql().is_some()
    }

    /// Without a user, a client certificate also logs in.
    fn certificate_logs_in(self) -> bool {
        self.db.reads() == Reads::Documents
    }

    fn is_file(self) -> bool {
        self.reach().reached_by == ReachedBy::File
    }

    fn product(self) -> Option<MySqlProduct> {
        MySqlProduct::from_name(self.db.products()[self.product])
    }

    pub fn name(self) -> SharedString {
        self.db.products()[self.product].into()
    }

    fn id(self) -> SharedString {
        format!("type-{}", self.db.schemes()[self.product]).into()
    }
}

/// The tabs of the dialog. A file has General only.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    General,
    Ssh,
    Tls,
}

impl Page {
    const ALL: [Page; 3] = [Page::General, Page::Ssh, Page::Tls];

    fn id(self) -> &'static str {
        match self {
            Self::General => "page-general",
            Self::Ssh => "page-ssh",
            Self::Tls => "page-tls",
        }
    }

    fn name(self) -> SharedString {
        match self {
            Self::General => t!("connection.page.general"),
            Self::Ssh => t!("connection.page.ssh"),
            Self::Tls => t!("connection.page.tls"),
        }
        .into()
    }

    /// The button of an error that opens this tab.
    fn open(self) -> SharedString {
        match self {
            Self::General => t!("fix.open_general"),
            Self::Ssh => t!("fix.open_ssh"),
            Self::Tls => t!("fix.open_tls"),
        }
        .into()
    }
}

/// The fields Edit Connection… and the buttons of an error open the dialog at.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
    Name,
    Host,
    User,
    /// The database that keeps the user, on a server with several databases of users.
    LoginDatabase,
    SshHost,
    SshUser,
    SshPassword,
    KeyFile,
    Passphrase,
    JumpHost,
    JumpUser,
    JumpPassword,
    JumpKeyFile,
    JumpPassphrase,
    /// The name in `~/.ssh/config`, and its Password.
    SshName,
    NameSecret,
    TlsMode,
}

impl Field {
    pub fn page(self) -> Page {
        match self {
            Self::Name | Self::Host | Self::User | Self::LoginDatabase => Page::General,
            Self::TlsMode => Page::Tls,
            _ => Page::Ssh,
        }
    }

    /// The same field of the jump host.
    pub fn of_jump(self) -> Self {
        match self {
            Self::SshHost => Self::JumpHost,
            Self::SshUser => Self::JumpUser,
            Self::SshPassword => Self::JumpPassword,
            Self::KeyFile => Self::JumpKeyFile,
            Self::Passphrase => Self::JumpPassphrase,
            other => other,
        }
    }

    /// The server of the fields whose field this is, and the way to log in it needs.
    fn server(self) -> Option<(SshHop, Option<Auth>)> {
        match self {
            Self::SshHost | Self::SshUser => Some((SshHop::Last, None)),
            Self::SshPassword => Some((SshHop::Last, Some(Auth::Password))),
            Self::KeyFile | Self::Passphrase => Some((SshHop::Last, Some(Auth::Key))),
            Self::JumpHost | Self::JumpUser => Some((SshHop::Jump, None)),
            Self::JumpPassword => Some((SshHop::Jump, Some(Auth::Password))),
            Self::JumpKeyFile | Self::JumpPassphrase => Some((SshHop::Jump, Some(Auth::Key))),
            _ => None,
        }
    }
}

pub enum DialogEvent {
    Saved(Box<SavedConnection>),
    /// Save of an edited connection, once the form is valid: the window ends the open transactions
    /// of its tabs first, then calls [`ConnectionDialog::save_now`].
    Saving {
        id: ConnectionId,
        tested: bool,
    },
    /// Manage…: the Environments dialog opens over this one, on the environment chosen here.
    Manage(Option<EnvironmentId>),
    Closed,
}

enum Status {
    Idle,
    Working(SharedString),
    /// With the way out of an error.
    Shown(Tone, SharedString, Option<Hint>),
    /// Test Connection worked, and what to know of the server.
    Connected(SharedString, Option<SharedString>),
}

/// What happens to a password, a passphrase or an API key in the keychain on Save.
enum FormSecret {
    Keep,
    Set(SecretString),
    Remove,
}

struct Form {
    name: String,
    config: ConnectionConfig,
    password: FormSecret,
    ssh_secret: FormSecret,
    ssh_jump_secret: FormSecret,
    environment: Option<EnvironmentId>,
    folder: Option<FolderId>,
}

/// A field the form cannot take as it is.
struct Problem {
    text: SharedString,
    field: Option<Field>,
}

impl Problem {
    fn new(text: impl Into<SharedString>, field: Option<Field>) -> Self {
        Self {
            text: text.into(),
            field,
        }
    }
}

/// The fields a Choose… button fills.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pick {
    File,
    KeyFile,
    JumpKeyFile,
    CaFile,
    ClientCert,
    ClientKey,
}

pub struct ConnectionDialog {
    editing: Option<SavedConnection>,
    kind: Kind,
    page: Page,
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    /// In place of the port while DNS gives it.
    dns_port: Entity<InputState>,
    servers: Servers,
    database: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    login_database: Entity<InputState>,
    file: Entity<InputState>,
    /// In the order of the Environments dialog.
    environments: Vec<Environment>,
    environment: Option<EnvironmentId>,
    read_only: bool,
    /// MySQL and MariaDB only.
    exact_floats: bool,
    /// The menu of the Type field, while open.
    kind_menu: Option<Entity<MenuState>>,
    /// The menu of the Environment field, while open.
    environment_menu: Option<Entity<MenuState>>,
    /// In file order.
    folders: Vec<ConnectionFolder>,
    folder: Option<FolderId>,
    folder_menu: Option<Entity<MenuState>>,
    /// A copy made by Duplicate whose secret the keychain did not give: why, under its field.
    missing_password: Option<SharedString>,
    missing_ssh: Option<SharedString>,
    missing_jump: Option<SharedString>,
    ssh_on: bool,
    ssh_way: Way,
    ssh: ServerFields,
    jump_on: bool,
    jump: ServerFields,
    /// A name in `~/.ssh/config`, its list, and the one secret it has.
    ssh_name: Entity<InputState>,
    name_menu: Option<Entity<MenuState>>,
    /// Once read: `Some(None)` when there is no `~/.ssh/config`.
    config_names: Option<Option<Vec<String>>>,
    names_reading: Option<Task<()>>,
    name_look: Option<NameLook>,
    name_lookup: Option<Task<()>>,
    name_secret: Entity<InputState>,
    tls: TlsChoice,
    ca_file: Entity<InputState>,
    client_cert: Entity<InputState>,
    client_key: Entity<InputState>,
    /// The menu of the Mode field, while open (TLS).
    mode_menu: Option<Entity<MenuState>>,
    /// The keychain still holds the saved password, and the saved SSH secret. Edit asks when it
    /// opens; until the answer, and when macOS would have to ask first, they count as there.
    password_found: bool,
    ssh_secret_found: bool,
    jump_secret_found: bool,
    status: Status,
    /// The message sits under the fields: a low window scrolls down to it.
    body_scroll: ScrollHandle,
    /// Save failed to connect: Save Without Testing is offered.
    failed_save: bool,
    /// Dropped with the dialog, which stops waiting for the try.
    work: Option<Task<()>>,
    focus: FocusHandle,
    /// The tab summaries and the Host hint follow what is typed.
    _typing: Vec<Subscription>,
}

impl EventEmitter<DialogEvent> for ConnectionDialog {}

impl ConnectionDialog {
    /// `editing` is `None` for New Connection, which goes in `folder`. `at`: the field to open at,
    /// else Name.
    pub fn new(
        editing: Option<SavedConnection>,
        environments: Vec<Environment>,
        folders: Vec<ConnectionFolder>,
        folder: Option<FolderId>,
        at: Option<Field>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let kind = editing.as_ref().map_or_else(|| Kind::all()[0], Kind::of);
        let config = editing.as_ref().map(|saved| &saved.config);
        let text = |value: Option<String>| value.unwrap_or_default();
        let path = |path: Option<&PathBuf>| path.map(|path| path.display().to_string());
        let port = config
            .and_then(|config| config.port)
            .or(kind.reach().default_port)
            .map(|port| port.to_string());
        let host = match config {
            Some(config) => servers::host_text(config),
            None => "localhost".to_owned(),
        };
        let servers = Servers::new(kind, config, &host);
        let keeps_password = editing
            .as_ref()
            .is_some_and(|saved| saved.password == PasswordStorage::Keychain);
        let route = config.and_then(|config| config.ssh.as_ref());
        let ssh_on = route.is_some();
        let server = route.and_then(SshRoute::server);
        let jump = server.and_then(|server| server.jump.as_deref());
        let alias = match route {
            Some(SshRoute::Alias(name)) => Some(name.clone()),
            _ => None,
        };
        let kept = |storage: fn(&SavedConnection) -> PasswordStorage| {
            editing
                .as_ref()
                .is_some_and(|saved| storage(saved) == PasswordStorage::Keychain)
        };
        let keeps_ssh_secret = kept(|saved| saved.ssh_secret);
        let keeps_jump_secret = kept(|saved| saved.ssh_jump_secret);
        let jump_on = jump.is_some();

        let input = text_input;
        let with_placeholder = |value: String,
                                placeholder: SharedString,
                                window: &mut Window,
                                cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(value)
                    .placeholder(placeholder)
            })
        };
        let secret = secret_input;
        let name = input(
            text(editing.as_ref().map(|saved| saved.name.clone())),
            window,
            cx,
        );
        let host = input(host, window, cx);
        let port = input(text(port), window, cx);
        let dns_port = input("DNS".to_owned(), window, cx);
        let database = with_placeholder(
            text(config.and_then(|c| c.database.clone())),
            general::database_placeholder(kind),
            window,
            cx,
        );
        let user = input(text(config.and_then(|c| c.user.clone())), window, cx);
        let file = input(text(path(config.and_then(|c| c.path.as_ref()))), window, cx);
        let password = secret(keeps_password, window, cx);
        let login_database = with_placeholder(
            text(config.and_then(|c| c.set.auth_database.clone())),
            "admin".into(),
            window,
            cx,
        );
        let ssh = ServerFields::new(server, keeps_ssh_secret, window, cx);
        let jump_fields = ServerFields::new(jump, keeps_jump_secret, window, cx);
        let ssh_name = input(text(alias.clone()), window, cx);
        let name_secret = secret(alias.is_some() && keeps_ssh_secret, window, cx);
        let tls_config = config.map(|config| &config.tls);
        let tls = match tls_config.and_then(|tls| tls.mode) {
            Some(mode) => TlsChoice::Chosen(mode),
            None if editing.is_some() && !kind.is_file() => TlsChoice::Legacy,
            None => TlsChoice::Default,
        };
        let ca_file = with_placeholder(
            text(path(tls_config.and_then(|tls| tls.ca_file.as_ref()))),
            crate::system::on_linux(
                t!("connection.placeholder.ca_file"),
                t!("connection.placeholder.ca_file_linux"),
            )
            .into(),
            window,
            cx,
        );
        let client_cert = with_placeholder(
            text(path(tls_config.and_then(|tls| tls.client_cert.as_ref()))),
            t!("connection.no_file").into(),
            window,
            cx,
        );
        let client_key = with_placeholder(
            text(path(tls_config.and_then(|tls| tls.client_key.as_ref()))),
            t!("connection.no_file").into(),
            window,
            cx,
        );
        let mut typing: Vec<Subscription> = [&port, &ssh.host, &jump_fields.host]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |_, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                })
            })
            .collect();
        typing.push(
            cx.subscribe(&ssh_name, |this: &mut Self, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.look_up_soon(cx);
                    cx.notify();
                }
            }),
        );
        typing.push(cx.subscribe_in(
            &host,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.host_changed(window, cx),
                InputEvent::Blur => this.host_left(window, cx),
                InputEvent::PressEnter { .. } | InputEvent::Focus => {}
            },
        ));
        let environment = editing
            .as_ref()
            .and_then(|saved| saved.environment)
            .filter(|id| environments.iter().any(|environment| environment.id == *id));
        let read_only = editing.as_ref().is_some_and(|saved| saved.read_only);
        let exact_floats = editing
            .as_ref()
            .is_none_or(|saved| saved.config.exact_floats());
        let folder = editing
            .as_ref()
            .map_or(folder, |saved| saved.folder)
            .filter(|id| folders.iter().any(|folder| folder.id == *id));

        let mut dialog = Self {
            editing,
            kind,
            page: Page::General,
            name,
            host,
            port,
            dns_port,
            servers,
            database,
            user,
            password,
            login_database,
            file,
            environments,
            environment,
            read_only,
            exact_floats,
            kind_menu: None,
            environment_menu: None,
            folders,
            folder,
            folder_menu: None,
            missing_password: None,
            missing_ssh: None,
            missing_jump: None,
            ssh_on,
            ssh_way: if alias.is_some() {
                Way::Config
            } else {
                Way::Fields
            },
            ssh,
            jump_on,
            jump: jump_fields,
            ssh_name,
            name_menu: None,
            config_names: None,
            names_reading: None,
            name_look: None,
            name_lookup: None,
            name_secret,
            tls,
            ca_file,
            client_cert,
            client_key,
            mode_menu: None,
            password_found: true,
            ssh_secret_found: true,
            jump_secret_found: true,
            status: Status::Idle,
            body_scroll: ScrollHandle::new(),
            failed_save: false,
            work: None,
            focus: cx.focus_handle(),
            _typing: typing,
        };
        dialog.go_to(at.unwrap_or(Field::Name), window, cx);
        dialog.look_for_saved_secrets(window, cx);
        if dialog.ssh_on && dialog.ssh_way == Way::Config {
            dialog.read_names(cx);
            dialog.look_up(cx);
        }
        dialog
    }

    /// Duplicate: the copy is saved and edited here, its name selected to type over; a secret of
    /// `original` the keychain did not give says so at its field.
    pub fn duplicated(
        &mut self,
        original: &str,
        missing: &[MissingSecret],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for secret in missing {
            let reason = match secret.error {
                Some(_) => {
                    crate::system::on_linux(t!("duplicate.denied"), t!("duplicate.denied_linux"))
                }
                None => crate::system::on_linux(t!("duplicate.gone"), t!("duplicate.gone_linux")),
            };
            match secret.secret {
                SecretKind::Password => {
                    self.missing_password = Some(
                        t!(
                            "duplicate.password_missing",
                            name = original,
                            reason = reason
                        )
                        .into(),
                    );
                }
                SecretKind::Ssh => {
                    self.missing_ssh =
                        Some(t!("duplicate.ssh_missing", name = original, reason = reason).into());
                }
                SecretKind::SshJump => {
                    self.missing_jump =
                        Some(t!("duplicate.jump_missing", name = original, reason = reason).into());
                }
            }
        }
        self.page = Page::General;
        self.name.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        cx.notify();
    }

    /// An item deleted outside querydo, or never made, leaves nothing for an empty field to
    /// keep: the field then reads as on a new connection. Never lets macOS ask: that waits for
    /// a person, and the item is there either way.
    fn look_for_saved_secrets(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(saved) = self.editing.clone() else {
            return;
        };
        if saved.password != PasswordStorage::Keychain
            && saved.ssh_secret != PasswordStorage::Keychain
            && saved.ssh_jump_secret != PasswordStorage::Keychain
        {
            return;
        }
        let Some(store) = cx.try_global::<Connections>().map(|c| c.0.clone()) else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move {
                    let found = |read: Result<Option<SecretString>, _>| !matches!(read, Ok(None));
                    (
                        found(store.password(&saved, Prompt::Never)),
                        found(store.ssh_secret(&saved, Prompt::Never)),
                        found(store.ssh_jump_secret(&saved, Prompt::Never)),
                    )
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.found_saved_secrets(found, window, cx)
            });
        })
        .detach();
    }

    fn found_saved_secrets(
        &mut self,
        (password, ssh_secret, jump_secret): (bool, bool, bool),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.password_found = password;
        self.ssh_secret_found = ssh_secret;
        self.jump_secret_found = jump_secret;
        if !password {
            self.password
                .update(cx, |state, cx| state.set_placeholder("", window, cx));
        }
        if !ssh_secret {
            self.ssh.forget_secret(window, cx);
            self.name_secret
                .update(cx, |state, cx| state.set_placeholder("", window, cx));
        }
        if !jump_secret {
            self.jump.forget_secret(window, cx);
        }
        cx.notify();
    }

    /// After the Environments dialog: the choice goes to None when its environment went.
    pub fn set_environments(
        &mut self,
        environments: Vec<Environment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .environment
            .is_some_and(|id| !environments.iter().any(|environment| environment.id == id))
        {
            self.environment = None;
        }
        self.environments = environments;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Back from a question over the dialog.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus, cx);
    }

    pub fn page(&self) -> Page {
        self.page
    }

    fn working(&self) -> bool {
        matches!(self.status, Status::Working(_))
    }

    /// The keychain holds the secret of the login this type has: a password kept for a SQL
    /// server is no API key, and is never sent as one.
    fn keeps_password(&self) -> bool {
        self.editing.as_ref().is_some_and(|saved| {
            saved.password == PasswordStorage::Keychain
                && saved.config.kind.reach().login == self.kind.reach().login
        })
    }

    fn input(&self, field: Field) -> Option<&Entity<InputState>> {
        let jump = &self.jump;
        match field {
            Field::Name => Some(&self.name),
            Field::Host => Some(&self.host),
            Field::User => Some(&self.user),
            Field::LoginDatabase => Some(&self.login_database),
            Field::SshHost => Some(&self.ssh.host),
            Field::SshUser => Some(&self.ssh.user),
            Field::SshPassword => Some(&self.ssh.password),
            Field::KeyFile => Some(&self.ssh.key_file),
            Field::Passphrase => Some(&self.ssh.passphrase),
            Field::JumpHost => Some(&jump.host),
            Field::JumpUser => Some(&jump.user),
            Field::JumpPassword => Some(&jump.password),
            Field::JumpKeyFile => Some(&jump.key_file),
            Field::JumpPassphrase => Some(&jump.passphrase),
            Field::SshName => Some(&self.ssh_name),
            Field::NameSecret => Some(&self.name_secret),
            Field::TlsMode => None,
        }
    }

    /// Opens the field's tab and focuses the field.
    fn go_to(&mut self, field: Field, window: &mut Window, cx: &mut Context<Self>) {
        let page = if self.kind.is_file() {
            Page::General
        } else {
            field.page()
        };
        self.page = page;
        if field.page() == Page::Ssh {
            self.ssh_on = true;
            match field.server() {
                Some((hop, auth)) => {
                    self.ssh_way = Way::Fields;
                    if hop == SshHop::Jump {
                        self.jump_on = true;
                    }
                    if let Some(auth) = auth {
                        match hop {
                            SshHop::Last => self.ssh.auth = auth,
                            SshHop::Jump => self.jump.auth = auth,
                        }
                    }
                }
                None => {
                    self.ssh_way = Way::Config;
                    self.read_names(cx);
                }
            }
        }
        let shown = page == field.page();
        match self.input(field).filter(|_| shown) {
            Some(input) => input.update(cx, |input, cx| input.focus(window, cx)),
            None => window.focus(&self.focus, cx),
        }
        cx.notify();
    }

    fn set_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if self.working() || page == self.page {
            return;
        }
        self.close_menus(window, cx);
        let field = match page {
            Page::General => Field::Name,
            Page::Ssh if self.ssh_on && self.ssh_way == Way::Config => Field::SshName,
            Page::Ssh if self.ssh_on => Field::SshHost,
            Page::Ssh | Page::Tls => Field::TlsMode,
        };
        self.page = page;
        match self.input(field).filter(|_| field.page() == page) {
            Some(input) => input.update(cx, |input, cx| input.focus(window, cx)),
            None => window.focus(&self.focus, cx),
        }
        cx.notify();
    }

    fn close_menus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for menu in [
            self.kind_menu.take(),
            self.environment_menu.take(),
            self.folder_menu.take(),
            self.mode_menu.take(),
            self.name_menu.take(),
        ]
        .into_iter()
        .flatten()
        {
            ui::menu::restore_focus(&menu, window, cx);
        }
        cx.notify();
    }

    /// Port follows the type, and the TLS mode stays one the database offers.
    fn set_kind(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        if kind == self.kind || self.working() {
            return;
        }
        if let Some(port) = kind.reach().default_port {
            self.port.update(cx, |state, cx| {
                state.set_value(port.to_string(), window, cx)
            });
        }
        self.database.update(cx, |state, cx| {
            state.set_placeholder(general::database_placeholder(kind), window, cx)
        });
        self.tls = self.tls.offered(kind.db);
        self.kind = kind;
        self.servers.filled = None;
        let kept = self.keeps_password() && self.password_found;
        self.password.update(cx, |state, cx| {
            state.set_placeholder(secret_placeholder(kept), window, cx)
        });
        if kind.is_file() {
            self.page = Page::General;
        }
        self.status = Status::Idle;
        cx.notify();
    }

    fn text(&self, input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().trim().to_owned()
    }

    fn form(&self, cx: &App) -> Result<Form, Problem> {
        let some = |text: String| Some(text).filter(|text| !text.is_empty());
        let name = self.text(&self.name, cx);
        if name.is_empty() {
            return Err(Problem::new(t!("connection.need_name"), Some(Field::Name)));
        }
        let mut config = ConnectionConfig::new(self.kind.db);
        // Test Connection and the try before Save open the session as the connection will.
        config.read_only = self.read_only && config.kind.takes_writes();
        // Options the dialog does not show stay with the connection.
        config.options = self.servers.options(config.kind);
        if self.kind.can().is_some_and(|can| can.exact_floats_option) && !self.exact_floats {
            config
                .options
                .insert(EXACT_FLOATS.to_owned(), "off".to_owned());
        } else {
            config.options.remove(EXACT_FLOATS);
        }
        let mut password = None;
        let (mut ssh_secret, mut ssh_jump_secret) = (FormSecret::Remove, FormSecret::Remove);
        if self.kind.is_file() {
            let file = self.text(&self.file, cx);
            if file.is_empty() {
                return Err(Problem::new(t!("connection.need_file"), None));
            }
            config.path = Some(expand_home(&file));
        } else {
            config.host = some(self.text(&self.host, cx));
            let reach = self.kind.reach();
            if !reach.server_set {
                refuse_address(config.host.as_deref(), Field::Host)?;
            }
            config.port =
                match some(self.text(&self.port, cx)) {
                    None => None,
                    Some(port) => Some(parse_port(&port).ok_or_else(|| {
                        Problem::new(t!("connection.bad_port"), Some(Field::Host))
                    })?),
                };
            if reach.names_database {
                config.database = some(self.text(&self.database, cx));
            }
            if reach.login == Login::Password {
                config.user = some(self.text(&self.user, cx));
            }
            let typed = self.password.read(cx).value();
            if !typed.is_empty() {
                password = Some(SecretString::from(typed.to_string()));
            }
            if reach.server_set {
                self.fill_servers(&mut config, cx)?;
                if config.user.is_none() && password.is_some() {
                    return Err(Problem::new(t!("connection.need_user"), Some(Field::User)));
                }
            }
            if self.ssh_on {
                let (ssh, secret, jump_secret) = self.ssh_route(cx)?;
                config.ssh = Some(ssh);
                ssh_secret = secret;
                ssh_jump_secret = jump_secret;
            }
            config.tls = self.tls_config(&config, cx)?;
        }
        let other_login = self
            .editing
            .as_ref()
            .is_some_and(|saved| saved.config.kind.reach().login != self.kind.reach().login);
        // A certificate alone, or nobody: a password without a user is refused.
        let no_user = self.kind.reach().server_set && config.user.is_none();
        Ok(Form {
            name,
            password: match password {
                Some(password) => FormSecret::Set(password),
                None if (other_login && !self.kind.is_file()) || no_user => FormSecret::Remove,
                None => FormSecret::Keep,
            },
            config,
            ssh_secret,
            ssh_jump_secret,
            environment: self.environment,
            folder: self.folder,
        })
    }

    /// An empty Password field on Edit means the saved password; an empty Passphrase or SSH
    /// password means the saved one, when the way to log in is the same.
    fn credentials(&self, form: &Form) -> Credentials {
        let database = match &form.password {
            FormSecret::Set(typed) => Secret::Typed(typed.clone()),
            FormSecret::Keep if !self.kind.is_file() && self.keeps_password() => Secret::Saved,
            FormSecret::Keep | FormSecret::Remove => Secret::None,
        };
        let secret = |secret: &FormSecret| match secret {
            FormSecret::Set(typed) => Secret::Typed(typed.clone()),
            FormSecret::Keep => Secret::Saved,
            FormSecret::Remove => Secret::None,
        };
        Credentials::new(self.editing.as_ref(), database, secret(&form.ssh_secret))
            .with_jump(secret(&form.ssh_jump_secret))
    }

    fn show(&mut self, tone: Tone, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.set_status(Status::Shown(tone, text.into(), None));
        cx.notify();
    }

    fn set_status(&mut self, status: Status) {
        self.status = status;
        self.body_scroll.scroll_to_bottom();
    }

    /// The problem, at its field.
    fn refuse(&mut self, problem: Problem, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(field) = problem.field
            && field.page() != self.page
        {
            self.go_to(field, window, cx);
        }
        self.show(Tone::Err, problem.text, cx);
    }

    /// "Could not connect: …", with the way out.
    fn failed(
        &mut self,
        failure: Failure,
        config: &ConnectionConfig,
        saving: bool,
        cx: &mut Context<Self>,
    ) {
        let text: SharedString = if saving {
            t!("connection.not_saved", reason = failure.reason).into()
        } else {
            t!("connection.not_connected", reason = failure.reason).into()
        };
        let hint = failure
            .error
            .as_ref()
            .and_then(|error| hint::of(error, config));
        self.set_status(Status::Shown(Tone::Err, text, hint));
        cx.notify();
    }

    fn test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.working() {
            return;
        }
        self.host_left(window, cx);
        self.close_menus(window, cx);
        let form = match self.form(cx) {
            Ok(form) => form,
            Err(problem) => return self.refuse(problem, window, cx),
        };
        let credentials = self.credentials(&form);
        let config = form.config.clone();
        let attempt = connect::try_connection(form.config, credentials, cx);
        self.set_status(Status::Working(t!("connection.connecting").into()));
        cx.notify();
        self.work = Some(cx.spawn_in(window, async move |this, cx| {
            let result = attempt.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(connected) => {
                    this.set_status(Status::Connected(connected.message, connected.warning));
                    cx.notify();
                }
                Err(failure) => this.failed(failure, &config, false, cx),
            });
        }));
    }

    /// `tested`: try the connection first, and save nothing when it fails.
    fn save(&mut self, tested: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.working() {
            return;
        }
        self.host_left(window, cx);
        if let Err(problem) = self.form(cx) {
            return self.refuse(problem, window, cx);
        }
        match &self.editing {
            Some(saved) => cx.emit(DialogEvent::Saving {
                id: saved.id,
                tested,
            }),
            None => self.save_now(tested, window, cx),
        }
    }

    pub fn save_now(&mut self, tested: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.working() {
            return;
        }
        self.close_menus(window, cx);
        let form = match self.form(cx) {
            Ok(form) => form,
            Err(problem) => return self.refuse(problem, window, cx),
        };
        let Some(store) = cx.try_global::<Connections>().map(|c| c.0.clone()) else {
            return self.show(Tone::Err, t!("connection.no_store"), cx);
        };
        let config = form.config.clone();
        let attempt = tested.then(|| {
            let credentials = self.credentials(&form);
            connect::try_connection(form.config.clone(), credentials, cx)
        });
        let untested_product = self.kind.product();
        let old_name = self.editing.as_ref().map(|saved| saved.name.clone());
        self.set_status(Status::Working(if tested {
            t!("connection.connecting").into()
        } else {
            t!("connection.saving").into()
        }));
        cx.notify();
        self.work = Some(cx.spawn_in(window, async move |this, cx| {
            let product = match attempt {
                None => untested_product,
                Some(attempt) => match attempt.await {
                    Ok(connected) => connected.product,
                    Err(failure) => {
                        let _ = this.update(cx, |this, cx| {
                            this.failed_save = true;
                            this.failed(failure, &config, true, cx);
                        });
                        return;
                    }
                },
            };
            let _ = this.update(cx, |this, cx| {
                this.set_status(Status::Working(t!("connection.saving").into()));
                cx.notify();
            });
            let saved = cx
                .background_executor()
                .spawn(async move { write(&store, old_name, form, product) })
                .await;
            let _ = this.update(cx, |this, cx| match saved {
                Ok(saved) => {
                    this.status = Status::Idle;
                    cx.emit(DialogEvent::Saved(Box::new(saved)));
                }
                Err(reason) => {
                    this.show(Tone::Err, t!("connection.save_failed", reason = reason), cx)
                }
            });
        }));
    }

    /// The button of an error.
    fn fix(&mut self, fix: Fix, window: &mut Window, cx: &mut Context<Self>) {
        if self.working() {
            return;
        }
        match fix {
            Fix::Field(field) | Fix::Hop(_, field) => self.go_to(field, window, cx),
            Fix::EnterDetails => {
                self.page = Page::Ssh;
                self.ssh_on = true;
                self.set_way(Way::Fields, window, cx);
            }
            Fix::ChooseCa => {
                self.go_to(Field::TlsMode, window, cx);
                self.choose_file(Pick::CaFile, window, cx);
            }
            Fix::UseVerifyCa => {
                self.tls = TlsChoice::Chosen(qd_core::TlsMode::VerifyCa);
                self.test(window, cx);
            }
            Fix::ThisServerOnly => {
                self.servers.direct = true;
                self.test(window, cx);
            }
            Fix::UsePort(port) => {
                self.port.update(cx, |state, cx| {
                    state.set_value(port.to_string(), window, cx)
                });
                self.test(window, cx);
            }
        }
    }

    fn fix_label(fix: Fix) -> SharedString {
        match fix {
            Fix::Field(Field::LoginDatabase) => t!("fix.edit_login_database").into(),
            Fix::Field(field) => field.page().open(),
            Fix::Hop(SshHop::Jump, _) => t!("fix.edit_jump_host").into(),
            Fix::Hop(SshHop::Last, _) => t!("fix.edit_ssh_host").into(),
            Fix::EnterDetails => t!("fix.enter_details").into(),
            Fix::ChooseCa => t!("fix.choose_ca").into(),
            Fix::UseVerifyCa => t!("fix.use_verify_ca").into(),
            Fix::ThisServerOnly => t!("fix.this_server_only").into(),
            Fix::UsePort(port) => t!("fix.use_port", port = port).into(),
        }
    }

    fn picked(&self, pick: Pick) -> &Entity<InputState> {
        match pick {
            Pick::File => &self.file,
            Pick::KeyFile => &self.ssh.key_file,
            Pick::JumpKeyFile => &self.jump.key_file,
            Pick::CaFile => &self.ca_file,
            Pick::ClientCert => &self.client_cert,
            Pick::ClientKey => &self.client_key,
        }
    }

    /// The key file starts in `~/.ssh`; the others by the file already there.
    fn choose_file(&mut self, pick: Pick, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.text(self.picked(pick), cx);
        let fallback = match pick {
            Pick::KeyFile | Pick::JumpKeyFile => std::env::home_dir().map(|home| home.join(".ssh")),
            _ => None,
        };
        let chosen = file_panel::choose_file(file_panel::start_folder(&typed, fallback), &[], cx);
        cx.spawn_in(window, async move |this, cx| {
            let Some(path) = chosen.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let shown = match pick {
                    // Kept as written: `~` opens when connecting.
                    Pick::KeyFile | Pick::JumpKeyFile => connect::home_as_tilde(&path),
                    _ => path.display().to_string(),
                };
                this.picked(pick)
                    .clone()
                    .update(cx, |state, cx| state.set_value(shown, window, cx));
                this.status = Status::Idle;
                cx.notify();
            });
        })
        .detach();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.work = None;
        cx.emit(DialogEvent::Closed);
    }

    /// A label on the left, the control and its hint on the right.
    fn field(
        &self,
        label: SharedString,
        control: impl IntoElement,
        hint: Option<SharedString>,
        cx: &App,
    ) -> Div {
        ui::field::field(label, ui::field::with_hint(control, hint, cx), cx)
    }

    /// The same, with a hint that tests find by `id`.
    fn field_with_hint(
        &self,
        label: SharedString,
        control: impl IntoElement,
        id: &'static str,
        hint: SharedString,
        cx: &App,
    ) -> Div {
        ui::field::field(label, ui::field::with_named_hint(control, id, hint, cx), cx)
    }

    /// A secret's field: its hint, or why a copy has no secret.
    fn secret_field(
        &self,
        label: SharedString,
        control: impl IntoElement,
        id: &'static str,
        secret: SecretKind,
        hint: SharedString,
        cx: &App,
    ) -> Div {
        let missing = match secret {
            SecretKind::Password => &self.missing_password,
            SecretKind::Ssh => &self.missing_ssh,
            SecretKind::SshJump => &self.missing_jump,
        };
        match missing {
            Some(text) => ui::field::field(
                label,
                ui::field::with_named_warning(control, id, text.clone(), cx),
                cx,
            ),
            None => self.field_with_hint(label, control, id, hint, cx),
        }
    }

    /// The same for a switch, whose line is 24 high.
    fn switch_field(
        &self,
        label: SharedString,
        switch: ui::toggle::Switch,
        id: &'static str,
        hint: SharedString,
        cx: &App,
    ) -> Div {
        ui::field::field_24(label, ui::field::with_named_hint(switch, id, hint, cx), cx)
    }

    /// An input and its Choose… button.
    fn file_field(
        &self,
        pick: Pick,
        input: impl IntoElement,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = match pick {
            Pick::File => "choose-file",
            Pick::KeyFile => "choose-key-file",
            Pick::JumpKeyFile => "choose-jump-key-file",
            Pick::CaFile => "choose-ca-file",
            Pick::ClientCert => "choose-client-cert",
            Pick::ClientKey => "choose-client-key",
        };
        h_flex()
            .gap(px(8.))
            .child(div().flex_1().min_w_0().child(input))
            .child(ui::button::off(
                ui::button::on_body(
                    ui::button::button(id, None, t!("connection.choose"), Look::Plain, cx),
                    cx,
                )
                .on_click(
                    cx.listener(move |this, _, window, cx| this.choose_file(pick, window, cx)),
                ),
                disabled,
            ))
    }

    /// General · SSH · TLS, with what each holds beside its name.
    fn pages(&self, cx: &mut Context<Self>) -> Div {
        let tokens = tokens(cx);
        h_flex()
            .gap(px(2.))
            .pt(px(8.))
            .px(px(20.))
            .border_b_1()
            .border_color(color(tokens.line))
            .children(Page::ALL.map(|page| {
                let on = page == self.page;
                let summary = match page {
                    Page::General => None,
                    Page::Ssh => Some(self.ssh_summary(cx)),
                    Page::Tls => Some(self.tls_summary(cx)),
                }
                .filter(|summary| !summary.is_empty());
                // A copy without its SSH secret marks the tab where the field is.
                let warned = page == Page::Ssh
                    && (self.missing_ssh.is_some() || self.missing_jump.is_some());
                ui::tabs::focusable_tab(page.id(), on, 30., dialog::background(cx), cx)
                    .accessibility_label(match &summary {
                        Some(summary) => format!("{}, {summary}", page.name()).into(),
                        None => page.name(),
                    })
                    .child(page.name())
                    .when(warned, |button| {
                        button.child(
                            ui::label::dot(color(tokens.warn), 6.)
                                .id("ssh-tab-warning")
                                .test_support()
                                .aria_label(t!("duplicate.ssh_tab")),
                        )
                    })
                    .when_some(summary, |button, summary| {
                        button.child(
                            div()
                                .text_size(px(TEXT_SM))
                                .font_weight(FontWeight::NORMAL)
                                .text_color(color(tokens.fg2))
                                .child(summary),
                        )
                    })
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.set_page(page, window, cx)),
                    )
            }))
    }

    /// What to know of the server that Test Connection reached.
    fn status_warning(&self, cx: &App) -> Option<AnyElement> {
        match &self.status {
            Status::Connected(_, Some(warning)) => Some(ui::message::plain(
                "dialog-warning",
                Tone::Warn,
                warning.clone(),
                cx,
            )),
            _ => None,
        }
    }

    /// The result of Test Connection or Save, under the fields of every tab.
    fn status_message(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (tone, text, hint) = match &self.status {
            Status::Idle => return None,
            Status::Connected(text, _) => (Tone::Ok, text.clone(), None),
            Status::Working(text) => (Tone::Info, text.clone(), None),
            Status::Shown(tone, text, hint) => (*tone, text.clone(), hint.clone()),
        };
        let button = hint.as_ref().and_then(|hint| hint.fix).map(|fix| {
            ui::button::off(
                ui::button::small_button(
                    "fix-error",
                    None,
                    Self::fix_label(fix),
                    Look::Plain,
                    dialog::background(cx),
                    cx,
                )
                .on_click(cx.listener(move |this, _, window, cx| this.fix(fix, window, cx))),
                self.working(),
            )
            .into_any_element()
        });
        Some(ui::message::with_fix(
            "dialog-message",
            tone,
            None,
            text,
            hint.and_then(|hint| hint.text),
            button,
            cx,
        ))
    }
}

fn folder_choice(folder: Option<FolderId>) -> FolderChoice<'static> {
    match folder {
        Some(id) => FolderChoice::Id(id),
        None => FolderChoice::Top,
    }
}

/// An address has a password in it, and the host goes to the file as it is typed.
fn refuse_address(host: Option<&str>, field: Field) -> Result<(), Problem> {
    match host.is_some_and(|host| host.contains("://") || host.contains('@')) {
        true => Err(Problem::new(t!("connection.whole_address"), Some(field))),
        false => Ok(()),
    }
}

fn parse_port(text: &str) -> Option<u16> {
    text.parse::<u16>().ok().filter(|port| *port > 0)
}

/// Runs on a background thread: the keychain and the file may take a while.
fn write(
    store: &qd_store::ConnectionStore,
    old_name: Option<String>,
    form: Form,
    product: Option<MySqlProduct>,
) -> Result<SavedConnection, SharedString> {
    let failed = |error: qd_store::StoreError| SharedString::from(error.to_string());
    match old_name {
        None => store
            .add(
                &form.name,
                &form.config,
                AddOptions {
                    product,
                    environment: form.environment,
                    read_only: form.config.read_only,
                    ssh_secret: match &form.ssh_secret {
                        FormSecret::Set(secret) => Some(secret),
                        FormSecret::Keep | FormSecret::Remove => None,
                    },
                    ssh_jump_secret: match &form.ssh_jump_secret {
                        FormSecret::Set(secret) => Some(secret),
                        FormSecret::Keep | FormSecret::Remove => None,
                    },
                    folder: folder_choice(form.folder),
                },
                match &form.password {
                    FormSecret::Set(password) => Some(password),
                    FormSecret::Keep | FormSecret::Remove => None,
                },
                Prompt::Allowed,
            )
            .map_err(failed),
        Some(old_name) => {
            let update = Update {
                name: Some(&form.name),
                config: Some(&form.config),
                product: Some(product),
                password: update_of(&form.password),
                environment: Some(form.environment),
                read_only: Some(form.config.read_only),
                ssh_secret: update_of(&form.ssh_secret),
                ssh_jump_secret: update_of(&form.ssh_jump_secret),
                folder: Some(folder_choice(form.folder)),
            };
            let updated = store
                .update(&old_name, update, Prompt::Allowed)
                .map_err(failed)?;
            if let Some(error) = updated.secret_left {
                tracing::warn!(
                    "an old secret of {} stays in the keychain: {error}",
                    updated.saved.id
                );
            }
            Ok(updated.saved)
        }
    }
}

fn update_of(secret: &FormSecret) -> PasswordUpdate<'_> {
    match secret {
        FormSecret::Set(secret) => PasswordUpdate::Set(secret),
        FormSecret::Keep => PasswordUpdate::Keep,
        FormSecret::Remove => PasswordUpdate::Remove,
    }
}

fn text_input(
    value: String,
    window: &mut Window,
    cx: &mut Context<ConnectionDialog>,
) -> Entity<InputState> {
    cx.new(|cx| InputState::new(window, cx).default_value(value))
}

/// A masked field; `kept` says the keychain holds the secret, which an empty field keeps.
fn secret_input(
    kept: bool,
    window: &mut Window,
    cx: &mut Context<ConnectionDialog>,
) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(window, cx)
            .masked(true)
            .placeholder(secret_placeholder(kept))
    })
}

fn secret_placeholder(kept: bool) -> SharedString {
    if kept {
        t!("connection.unchanged").into()
    } else {
        SharedString::default()
    }
}

/// `~/data/scratch.sqlite`: the home folder is written `~`.
fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}

impl Render for ConnectionDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _doing = watchdog::doing("render the connection dialog");
        let working = self.working();
        let title = if self.editing.is_some() {
            t!("connection.edit")
        } else {
            t!("connection.new")
        };
        let page = if self.kind.is_file() {
            Page::General
        } else {
            self.page
        };
        let body = match page {
            Page::General => self.general_page(working, cx),
            Page::Ssh => self.ssh_page(working, cx),
            Page::Tls => self.tls_page(working, cx),
        }
        .children(self.status_message(cx))
        .children(self.status_warning(cx));
        // A low window scrolls the fields; the buttons stay.
        let body = div()
            .id("connection-dialog-body")
            .test_support()
            .flex_shrink(1.)
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.body_scroll)
            .child(body);
        let room = window.viewport_size().height - px(OVERLAY_TOP + OVERLAY_BOTTOM);

        let footer = dialog::footer(cx)
            .child(ui::button::off(
                ui::button::button(
                    "test-connection",
                    Some(IconName::PlugZap),
                    t!("connection.test"),
                    Look::Plain,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.test(window, cx))),
                working,
            ))
            .child(div().flex_1())
            .child(
                ui::button::button("cancel", None, t!("dialog.cancel"), Look::Plain, cx)
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            )
            .when(self.failed_save, |footer| {
                footer.child(ui::button::off(
                    ui::button::button(
                        "save-without-testing",
                        None,
                        t!("connection.save_untested"),
                        Look::Plain,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.save(false, window, cx))),
                    working,
                ))
            })
            .child(ui::button::off(
                ui::button::button("save", None, t!("connection.save"), Look::Primary, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.save(true, window, cx))),
                working,
            ));

        // The trap tracks the dialog's focus and names the element.
        dialog::panel("connection-dialog-panel", 580., cx)
            .max_h(room)
            .key_context(dialog::CONTEXT)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.save(true, window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, _, cx| this.close(cx)))
            .test_support()
            .child(dialog::heading().child(title))
            .when(!self.kind.is_file(), |panel| panel.child(self.pages(cx)))
            .child(body)
            .child(footer)
            .focus_trap("connection-dialog", &self.focus)
    }
}

#[cfg(test)]
mod tests {
    use super::{Field, Page, parse_port};

    #[test]
    fn ports() {
        assert_eq!(parse_port("5432"), Some(5432));
        assert_eq!(parse_port("0"), None);
        assert_eq!(parse_port("65536"), None);
        assert_eq!(parse_port("22a"), None);
    }

    #[test]
    fn every_field_opens_its_tab() {
        assert_eq!(Field::Host.page(), Page::General);
        assert_eq!(Field::LoginDatabase.page(), Page::General);
        assert_eq!(Field::Passphrase.page(), Page::Ssh);
        assert_eq!(Field::TlsMode.page(), Page::Tls);
    }
}
