//! The SSH tab: one SSH server and the way to log in to it, with a jump host in front of it, or a
//! name in `~/.ssh/config`. The secrets go to the keychain as `<id>:ssh` and `<id>:ssh-jump`.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::InputState;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{SshAuth, SshConfig, SshHop, SshRoute, check_ssh_alias};
use qd_engine::NameSettings;
use qd_store::PasswordStorage;
use rust_i18n::t;
use secrecy::SecretString;

use super::{
    ConnectionDialog, Field, FormSecret, Pick, Problem, SecretKind, parse_port, refuse_address,
};
use crate::bridge::EngineBridge;
use crate::connect;
use crate::dialog;
use crate::theme::{HIT, ICON_SM, color, tokens};
use crate::ui::Tone;
use crate::ui::menu::{Menu, MenuItem, MenuState};
use crate::ui::segmented::Segmented;
use crate::ui::toggle::Switch;
use crate::ui::{self, Size};

/// How long the Name field waits for more typing before it asks `ssh -G`.
const LOOK_AFTER: Duration = Duration::from_millis(400);

/// Log in with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Auth {
    Password,
    Key,
    Agent,
}

impl Auth {
    const ALL: [Auth; 3] = [Auth::Password, Auth::Key, Auth::Agent];

    pub fn of(auth: &SshAuth) -> Self {
        match auth {
            SshAuth::Password => Self::Password,
            SshAuth::Key { .. } => Self::Key,
            SshAuth::Agent => Self::Agent,
        }
    }

    fn id(self, hop: SshHop) -> &'static str {
        match (hop, self) {
            (SshHop::Last, Self::Password) => "ssh-auth-password",
            (SshHop::Last, Self::Key) => "ssh-auth-key",
            (SshHop::Last, Self::Agent) => "ssh-auth-agent",
            (SshHop::Jump, Self::Password) => "jump-auth-password",
            (SshHop::Jump, Self::Key) => "jump-auth-key",
            (SshHop::Jump, Self::Agent) => "jump-auth-agent",
        }
    }

    fn name(self) -> SharedString {
        match self {
            Self::Password => t!("connection.auth.password"),
            Self::Key => t!("connection.auth.key"),
            Self::Agent => t!("connection.auth.agent"),
        }
        .into()
    }
}

/// Server: Enter Details, or Use ~/.ssh/config.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Way {
    Fields,
    Config,
}

impl Way {
    const ALL: [Way; 2] = [Way::Fields, Way::Config];

    fn id(self) -> &'static str {
        match self {
            Self::Fields => "ssh-way-fields",
            Self::Config => "ssh-way-config",
        }
    }

    fn name(self) -> SharedString {
        match self {
            Self::Fields => t!("connection.way.fields"),
            Self::Config => t!("connection.way.config"),
        }
        .into()
    }
}

/// The fields of one SSH server: the one that reaches the database, or the jump host in front of
/// it.
pub struct ServerFields {
    pub host: Entity<InputState>,
    pub port: Entity<InputState>,
    pub user: Entity<InputState>,
    pub auth: Auth,
    pub key_file: Entity<InputState>,
    pub passphrase: Entity<InputState>,
    pub password: Entity<InputState>,
}

impl ServerFields {
    /// `kept`: the keychain holds a secret of `server`, which an empty field keeps.
    pub fn new(
        server: Option<&SshConfig>,
        kept: bool,
        window: &mut Window,
        cx: &mut Context<ConnectionDialog>,
    ) -> Self {
        let auth = server.map_or(Auth::Key, |server| Auth::of(&server.auth));
        let text = |value: Option<&String>| value.cloned().unwrap_or_default();
        let key_path = server.and_then(|server| match &server.auth {
            SshAuth::Key { path } => Some(path.display().to_string()),
            _ => None,
        });
        let port = server
            .map_or(SshConfig::DEFAULT_PORT, SshConfig::port)
            .to_string();
        Self {
            host: super::text_input(text(server.map(|s| &s.host)), window, cx),
            port: super::text_input(port, window, cx),
            user: super::text_input(text(server.map(|s| &s.user)), window, cx),
            auth,
            key_file: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(key_path.unwrap_or_default())
                    .placeholder(t!("connection.placeholder.key_file"))
            }),
            passphrase: super::secret_input(kept && auth == Auth::Key, window, cx),
            password: super::secret_input(kept && auth == Auth::Password, window, cx),
        }
    }

    /// The keychain lost the secret: the fields read as on a new connection.
    pub fn forget_secret(&self, window: &mut Window, cx: &mut App) {
        for input in [&self.passphrase, &self.password] {
            input.update(cx, |state, cx| state.set_placeholder("", window, cx));
        }
    }
}

/// What `ssh -G` said about the name in the Name field.
pub struct NameLook {
    pub name: String,
    pub settings: Result<NameSettings, SharedString>,
}

impl ConnectionDialog {
    pub(super) fn server(&self, hop: SshHop) -> &ServerFields {
        match hop {
            SshHop::Last => &self.ssh,
            SshHop::Jump => &self.jump,
        }
    }

    fn server_mut(&mut self, hop: SshHop) -> &mut ServerFields {
        match hop {
            SshHop::Last => &mut self.ssh,
            SshHop::Jump => &mut self.jump,
        }
    }

    /// The server as the connection was saved, when it has fields.
    fn saved_server(&self, hop: SshHop) -> Option<&SshConfig> {
        let server = self.editing.as_ref()?.config.ssh.as_ref()?.server()?;
        match hop {
            SshHop::Last => Some(server),
            SshHop::Jump => server.jump.as_deref(),
        }
    }

    fn saved_storage(&self, secret: SecretKind) -> PasswordStorage {
        self.editing
            .as_ref()
            .map_or(PasswordStorage::None, |saved| match secret {
                SecretKind::SshJump => saved.ssh_jump_secret,
                _ => saved.ssh_secret,
            })
    }

    /// The secret kept for the connection belongs to this way of logging in: an empty field keeps
    /// it.
    pub(super) fn keeps_secret(&self, hop: SshHop, auth: Auth) -> bool {
        let secret = match hop {
            SshHop::Last => SecretKind::Ssh,
            SshHop::Jump => SecretKind::SshJump,
        };
        auth != Auth::Agent
            && self.saved_storage(secret) == PasswordStorage::Keychain
            && self
                .saved_server(hop)
                .is_some_and(|server| Auth::of(&server.auth) == auth)
    }

    /// The same for the Password of a name in `~/.ssh/config`.
    pub(super) fn keeps_name_secret(&self) -> bool {
        self.saved_storage(SecretKind::Ssh) == PasswordStorage::Keychain
            && self
                .editing
                .as_ref()
                .is_some_and(|saved| matches!(saved.config.ssh, Some(SshRoute::Alias(_))))
    }

    /// Beside the tab's name: the server, `10.0.3.4 via bastion`, or the name.
    pub(super) fn ssh_summary(&self, cx: &App) -> SharedString {
        if !self.ssh_on {
            return t!("connection.off").into();
        }
        match self.ssh_way {
            Way::Config => self.text(&self.ssh_name, cx).into(),
            Way::Fields => {
                let host = self.text(&self.ssh.host, cx);
                let jump = self.text(&self.jump.host, cx);
                if self.jump_on && !jump.is_empty() && !host.is_empty() {
                    t!("connection.via", ssh = host, jump = jump).into()
                } else {
                    host.into()
                }
            }
        }
    }

    /// What the database's host is seen from, for the General tab.
    pub(super) fn ssh_end(&self, cx: &App) -> String {
        match self.ssh_way {
            Way::Config => self.text(&self.ssh_name, cx),
            Way::Fields => self.text(&self.ssh.host, cx),
        }
    }

    /// The way to the database on Save and Test Connection, and what happens to the secrets
    /// of the server and of the jump host.
    pub(super) fn ssh_route(
        &self,
        cx: &App,
    ) -> Result<(SshRoute, FormSecret, FormSecret), Problem> {
        match self.ssh_way {
            Way::Config => {
                let name = self.text(&self.ssh_name, cx);
                if name.is_empty() {
                    return Err(Problem::new(
                        t!("connection.need_ssh_name"),
                        Some(Field::SshName),
                    ));
                }
                if check_ssh_alias(&name).is_err() {
                    return Err(Problem::new(
                        t!("connection.bad_ssh_name"),
                        Some(Field::SshName),
                    ));
                }
                let secret = self.secret(&self.name_secret, self.keeps_name_secret(), cx);
                Ok((SshRoute::Alias(name), secret, FormSecret::Remove))
            }
            Way::Fields => {
                let (mut server, secret) = self.server_config(SshHop::Last, cx)?;
                let jump_secret = if self.jump_on {
                    let (jump, jump_secret) = self.server_config(SshHop::Jump, cx)?;
                    server.jump = Some(Box::new(jump));
                    jump_secret
                } else {
                    FormSecret::Remove
                };
                Ok((server.into(), secret, jump_secret))
            }
        }
    }

    /// What is typed, else the saved secret when `keeps`.
    fn secret(&self, input: &Entity<InputState>, keeps: bool, cx: &App) -> FormSecret {
        let typed = input.read(cx).value();
        if !typed.is_empty() {
            FormSecret::Set(SecretString::from(typed.to_string()))
        } else if keeps {
            FormSecret::Keep
        } else {
            FormSecret::Remove
        }
    }

    fn server_config(&self, hop: SshHop, cx: &App) -> Result<(SshConfig, FormSecret), Problem> {
        let fields = self.server(hop);
        let field = |last: Field| match hop {
            SshHop::Last => last,
            SshHop::Jump => last.of_jump(),
        };
        let host = self.text(&fields.host, cx);
        if host.is_empty() {
            let text = match hop {
                SshHop::Last => t!("connection.need_ssh_host"),
                SshHop::Jump => t!("connection.need_jump_host"),
            };
            return Err(Problem::new(text, Some(field(Field::SshHost))));
        }
        refuse_address(Some(&host), field(Field::SshHost))?;
        let port = self.text(&fields.port, cx);
        let port = match port.as_str() {
            "" => None,
            port => Some(parse_port(port).ok_or_else(|| {
                Problem::new(t!("connection.bad_port"), Some(field(Field::SshHost)))
            })?),
        }
        .filter(|port| *port != SshConfig::DEFAULT_PORT);
        let user = self.text(&fields.user, cx);
        if user.is_empty() {
            let text = match hop {
                SshHop::Last => t!("connection.need_ssh_user"),
                SshHop::Jump => t!("connection.need_jump_user"),
            };
            return Err(Problem::new(text, Some(field(Field::SshUser))));
        }
        let (auth, typed) = match fields.auth {
            Auth::Password => (SshAuth::Password, Some(&fields.password)),
            Auth::Key => {
                let path = self.text(&fields.key_file, cx);
                if path.is_empty() {
                    return Err(Problem::new(
                        t!("connection.need_key_file"),
                        Some(field(Field::KeyFile)),
                    ));
                }
                (
                    SshAuth::Key {
                        path: PathBuf::from(path),
                    },
                    Some(&fields.passphrase),
                )
            }
            Auth::Agent => (SshAuth::Agent, None),
        };
        let secret = match typed {
            Some(input) => self.secret(input, self.keeps_secret(hop, fields.auth), cx),
            None => FormSecret::Remove,
        };
        Ok((
            SshConfig {
                host,
                port,
                user,
                auth,
                jump: None,
            },
            secret,
        ))
    }

    pub(super) fn set_auth(&mut self, hop: SshHop, auth: Auth, cx: &mut Context<Self>) {
        if !self.working() && self.ssh_on {
            self.server_mut(hop).auth = auth;
            cx.notify();
        }
    }

    fn toggle_ssh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.working() {
            return;
        }
        self.ssh_on = !self.ssh_on;
        if self.ssh_on {
            let input = match self.ssh_way {
                Way::Fields => &self.ssh.host,
                Way::Config => &self.ssh_name,
            };
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    fn toggle_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.working() || !self.ssh_on {
            return;
        }
        self.jump_on = !self.jump_on;
        if self.jump_on {
            self.jump
                .host
                .update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    pub(super) fn set_way(&mut self, way: Way, window: &mut Window, cx: &mut Context<Self>) {
        if self.working() || !self.ssh_on {
            return;
        }
        self.close_menus(window, cx);
        self.ssh_way = way;
        let input = match way {
            Way::Fields => &self.ssh.host,
            Way::Config => &self.ssh_name,
        };
        input.update(cx, |input, cx| input.focus(window, cx));
        if way == Way::Config {
            self.read_names(cx);
            self.look_up(cx);
        }
        cx.notify();
    }

    /// The names of `~/.ssh/config`, read once a dialog.
    pub(super) fn read_names(&mut self, cx: &mut Context<Self>) {
        if self.config_names.is_some() || self.names_reading.is_some() {
            return;
        }
        let Some(bridge) = cx.try_global::<EngineBridge>() else {
            return;
        };
        let engine = bridge.engine().clone();
        let reading = cx
            .background_executor()
            .spawn(async move { engine.ssh_config_names() });
        self.names_reading = Some(cx.spawn(async move |this, cx| {
            let names = reading.await;
            let _ = this.update(cx, |this, cx| {
                this.config_names = Some(names);
                this.names_reading = None;
                cx.notify();
            });
        }));
    }

    /// The name changed: `ssh -G` once typing stops.
    pub(super) fn look_up_soon(&mut self, cx: &mut Context<Self>) {
        self.name_lookup = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LOOK_AFTER).await;
            let _ = this.update(cx, |this, cx| this.look_up(cx));
        }));
    }

    /// Asks `ssh -G` about the name in the field, unless that is what the frame shows.
    pub(super) fn look_up(&mut self, cx: &mut Context<Self>) {
        let name = self.text(&self.ssh_name, cx);
        if name.is_empty() {
            self.name_look = None;
            self.name_lookup = None;
            cx.notify();
            return;
        }
        if self
            .name_look
            .as_ref()
            .is_some_and(|look| look.name == name)
        {
            self.name_lookup = None;
            return;
        }
        let Some(bridge) = cx.try_global::<EngineBridge>() else {
            return;
        };
        let (runtime, engine) = (bridge.runtime(), bridge.engine().clone());
        let asked = name.clone();
        let looking = runtime.spawn(async move { engine.ssh_name_settings(&asked).await });
        self.name_lookup = Some(cx.spawn(async move |this, cx| {
            let Ok(settings) = looking.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.name_look = Some(NameLook {
                    name,
                    settings: settings.map_err(|error| error.to_string().into()),
                });
                this.name_lookup = None;
                cx.notify();
            });
        }));
    }

    fn toggle_name_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.name_menu.is_some() {
            return self.close_menus(window, cx);
        }
        if self.working() || !self.ssh_on {
            return;
        }
        self.close_menus(window, cx);
        let names = self.names();
        let typed = self.text(&self.ssh_name, cx);
        let checked = names.iter().position(|name| *name == typed);
        self.name_menu = Some(ui::menu::open(names.len(), checked, window, cx));
        cx.notify();
    }

    fn choose_name(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menus(window, cx);
        self.ssh_name
            .update(cx, |input, cx| input.set_value(name, window, cx));
        self.look_up(cx);
        cx.notify();
    }

    fn names(&self) -> &[String] {
        self.config_names
            .as_ref()
            .and_then(Option::as_deref)
            .unwrap_or_default()
    }

    pub(super) fn ssh_page(&self, working: bool, cx: &mut Context<Self>) -> Div {
        // Off dims the fields under the switch.
        let off = working || !self.ssh_on;
        let switch = h_flex()
            .h(px(HIT))
            .gap(px(10.))
            .child(
                Switch::new(
                    "field-ssh",
                    t!("connection.page.ssh"),
                    self.ssh_on,
                    dialog::background(cx),
                    ui::listen(cx, |this: &mut Self, window, cx| {
                        this.toggle_ssh(window, cx)
                    }),
                )
                .disabled(working),
            )
            .child(t!("connection.hint.ssh"));
        let way = Way::ALL.iter().fold(
            Segmented::new(
                "field-ssh-way",
                Way::ALL
                    .iter()
                    .position(|way| *way == self.ssh_way)
                    .unwrap_or_default(),
                dialog::background(cx),
                ui::listen_with(cx, |this: &mut Self, ix: usize, window, cx| {
                    this.set_way(Way::ALL[ix], window, cx)
                }),
            )
            .disabled(off),
            |choice, way| choice.choice(way.id(), way.name()),
        );
        let fields = dialog::body()
            .pt_0()
            .px_0()
            .pb_0()
            .when(off, |fields| fields.opacity(0.45))
            .child(self.field(t!("connection.field.server").into(), way, None, cx));
        let fields = match self.ssh_way {
            Way::Fields => self.detail_fields(fields, off, cx),
            Way::Config => self.name_fields(fields, off, cx),
        };
        dialog::body()
            .child(ui::field::field_24(t!("connection.page.ssh"), switch, cx))
            .child(fields)
            .child(ui::message::rich(
                "known-hosts-note",
                Tone::Info,
                Some(IconName::KeyRound),
                &t!("connection.hint.known_hosts"),
                cx,
            ))
    }

    /// Enter Details: the server, then the jump host and the path.
    fn detail_fields(&self, mut fields: Div, off: bool, cx: &mut Context<Self>) -> Div {
        let jump_host = self.text(&self.jump.host, cx);
        let seen_from = (self.jump_on && !jump_host.is_empty())
            .then(|| t!("connection.hint.seen_from", ssh = jump_host).into());
        fields = self.server_fields(fields, SshHop::Last, seen_from, off, cx);
        let tokens = tokens(cx);
        fields = fields
            .child(div().h(px(1.)).my(px(2.)).bg(color(tokens.line)))
            .child(ui::field::field_24(
                t!("connection.field.jump_host"),
                h_flex()
                    .h(px(HIT))
                    .gap(px(10.))
                    .child(
                        Switch::new(
                            "field-jump",
                            t!("connection.field.jump_host"),
                            self.jump_on,
                            dialog::background(cx),
                            ui::listen(cx, |this: &mut Self, window, cx| {
                                this.toggle_jump(window, cx)
                            }),
                        )
                        .disabled(off),
                    )
                    .child(t!("connection.hint.jump")),
                cx,
            ));
        if !self.jump_on {
            return fields;
        }
        fields = self.server_fields(fields, SshHop::Jump, None, off, cx);
        fields.child(self.field(t!("connection.field.path").into(), self.path(cx), None, cx))
    }

    /// The rows of one server: host and port, user, the way to log in and its secret.
    fn server_fields(
        &self,
        mut fields: Div,
        hop: SshHop,
        host_hint: Option<SharedString>,
        off: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let server = self.server(hop);
        let id = |last: &'static str, jump: &'static str| match hop {
            SshHop::Last => last,
            SshHop::Jump => jump,
        };
        let input = |state: &Entity<InputState>, id: &'static str| {
            ui::input::input(state, id, Size::Regular).disabled(off)
        };
        let auth = Auth::ALL.iter().fold(
            Segmented::new(
                id("field-ssh-auth", "field-jump-auth"),
                Auth::ALL
                    .iter()
                    .position(|auth| *auth == server.auth)
                    .unwrap_or_default(),
                dialog::background(cx),
                ui::listen_with(cx, move |this: &mut Self, ix: usize, _, cx| {
                    this.set_auth(hop, Auth::ALL[ix], cx)
                }),
            )
            .disabled(off),
            |choice, auth| choice.choice(auth.id(hop), auth.name()),
        );
        let host_label = match hop {
            SshHop::Last => t!("connection.field.ssh_host"),
            SshHop::Jump => t!("connection.field.host"),
        };
        let place = h_flex()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(input(&server.host, id("field-ssh-host", "field-jump-host"))),
            )
            .child(
                div()
                    .w(px(80.))
                    .flex_none()
                    .child(input(&server.port, id("field-ssh-port", "field-jump-port"))),
            );
        let place = match host_hint {
            Some(hint) => self.field_with_hint(
                host_label.into(),
                place,
                id("field-ssh-host-hint", "field-jump-host-hint"),
                hint,
                cx,
            ),
            None => self.field(host_label.into(), place, None, cx),
        };
        fields = fields
            .child(place)
            .child(self.field(
                t!("connection.field.user").into(),
                input(&server.user, id("field-ssh-user", "field-jump-user")),
                None,
                cx,
            ))
            .child(self.field(
                t!("connection.field.log_in_with").into(),
                auth,
                (server.auth == Auth::Agent).then(|| t!("connection.hint.agent").into()),
                cx,
            ));
        let found = match hop {
            SshHop::Last => self.ssh_secret_found,
            SshHop::Jump => self.jump_secret_found,
        };
        let kept = self.keeps_secret(hop, server.auth) && found;
        let secret = match hop {
            SshHop::Last => SecretKind::Ssh,
            SshHop::Jump => SecretKind::SshJump,
        };
        match server.auth {
            Auth::Key => fields
                .child(self.field(
                    t!("connection.field.key_file").into(),
                    self.file_field(
                        match hop {
                            SshHop::Last => Pick::KeyFile,
                            SshHop::Jump => Pick::JumpKeyFile,
                        },
                        input(
                            &server.key_file,
                            id("field-key-file", "field-jump-key-file"),
                        ),
                        off,
                        cx,
                    ),
                    None,
                    cx,
                ))
                .child(self.secret_field(
                    t!("connection.field.passphrase").into(),
                    input(
                        &server.passphrase,
                        id("field-passphrase", "field-jump-passphrase"),
                    ),
                    id("field-passphrase-hint", "field-jump-passphrase-hint"),
                    secret,
                    if kept {
                        crate::system::on_linux(
                            t!("connection.hint.keep_passphrase"),
                            t!("connection.hint.keep_passphrase_linux"),
                        )
                        .into()
                    } else {
                        crate::system::on_linux(
                            t!("connection.hint.passphrase"),
                            t!("connection.hint.passphrase_linux"),
                        )
                        .into()
                    },
                    cx,
                )),
            Auth::Password => fields.child(self.secret_field(
                t!("connection.field.password").into(),
                input(
                    &server.password,
                    id("field-ssh-password", "field-jump-password"),
                ),
                id("field-ssh-password-hint", "field-jump-password-hint"),
                secret,
                if kept {
                    crate::system::on_linux(
                        t!("connection.hint.keep_password"),
                        t!("connection.hint.keep_password_linux"),
                    )
                    .into()
                } else {
                    crate::system::on_linux(
                        t!("connection.hint.keychain"),
                        t!("connection.hint.keychain_linux"),
                    )
                    .into()
                },
                cx,
            )),
            Auth::Agent => fields,
        }
    }

    /// This Mac → the jump host → the SSH server → the database.
    fn path(&self, cx: &App) -> AnyElement {
        let tokens = tokens(cx);
        let or = |text: String, fallback: SharedString| {
            if text.is_empty() {
                fallback
            } else {
                text.into()
            }
        };
        let database = {
            let host = or(self.text(&self.host, cx), "localhost".into());
            match self.text(&self.port, cx) {
                port if port.is_empty() => host,
                port if host.contains(':') => format!("[{host}]:{port}").into(),
                port => format!("{host}:{port}").into(),
            }
        };
        let stops: [SharedString; 4] = [
            t!("connection.this_mac").into(),
            or(
                self.text(&self.jump.host, cx),
                t!("connection.field.jump_host").into(),
            ),
            or(
                self.text(&self.ssh.host, cx),
                t!("connection.field.ssh_host").into(),
            ),
            database,
        ];
        let label = stops.join(" → ");
        h_flex()
            .id("ssh-path")
            .test_support()
            .aria_label(label)
            .min_h(px(28.))
            .flex_wrap()
            .gap(px(6.))
            .text_color(color(tokens.fg2))
            .children(stops.into_iter().enumerate().flat_map(|(ix, stop)| {
                let arrow = (ix > 0).then(|| {
                    Icon::new(IconName::ArrowRight)
                        .size(px(ICON_SM))
                        .into_any_element()
                });
                arrow.into_iter().chain([stop.into_any_element()])
            }))
            .into_any_element()
    }

    /// Use ~/.ssh/config: the name, what OpenSSH makes of it, and the one secret.
    fn name_fields(&self, fields: Div, off: bool, cx: &mut Context<Self>) -> Div {
        let names = self.names();
        let list = (!names.is_empty() && !off).then(|| {
            ui::button::icon_button(
                "ssh-name-list",
                IconName::ChevronDown,
                ICON_SM,
                t!("connection.ssh_names"),
            )
            .ghost()
            .size(px(Size::Regular.height() - 6.))
            .mr(px(-4.))
            .text_color(color(tokens(cx).fg2))
            .toggled(self.name_menu.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.toggle_name_menu(window, cx)))
        });
        let input = ui::input::input(&self.ssh_name, "field-ssh-name", Size::Regular)
            .disabled(off)
            .when_some(list, |input, list| input.suffix(list));
        let name = div()
            .relative()
            .child(input)
            .when_some(self.name_menu.as_ref(), |this, menu| {
                this.child(ui::menu::below(self.name_menu(menu, cx), false))
            });
        let mut fields = fields.child(self.field(
            t!("connection.field.name").into(),
            name,
            Some(t!("connection.hint.ssh_name").into()),
            cx,
        ));
        if let Some(look) = self.look_shown(cx) {
            fields = fields.child(ui::field::field("", look, cx));
        }
        fields.child(
            self.secret_field(
                t!("connection.field.password").into(),
                ui::input::input(&self.name_secret, "field-ssh-name-secret", Size::Regular)
                    .disabled(off),
                "field-ssh-name-secret-hint",
                SecretKind::Ssh,
                if self.keeps_name_secret() && self.ssh_secret_found {
                    crate::system::on_linux(
                        t!("connection.hint.keep_name_secret"),
                        t!("connection.hint.keep_name_secret_linux"),
                    )
                    .into()
                } else {
                    crate::system::on_linux(
                        t!("connection.hint.name_secret"),
                        t!("connection.hint.name_secret_linux"),
                    )
                    .into()
                },
                cx,
            ),
        )
    }

    fn name_menu(&self, state: &Entity<MenuState>, cx: &mut Context<Self>) -> Menu {
        let typed = self.text(&self.ssh_name, cx);
        let items = self.names().iter().enumerate().map(|(ix, name)| {
            let chosen = name.clone();
            MenuItem::new(("ssh-name-choice", ix), name.clone())
                .checked(*name == typed)
                .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                    this.choose_name(chosen.clone(), window, cx)
                }))
        });
        Menu::new(
            "ssh-name-menu",
            state,
            300.,
            ui::listen(cx, |this: &mut Self, window, cx| {
                this.close_menus(window, cx)
            }),
        )
        .items(items.collect::<Vec<_>>())
    }

    /// The settings of the name, and what the user should know about them.
    fn look_shown(&self, cx: &App) -> Option<Div> {
        let typed = self.text(&self.ssh_name, cx);
        let no_file = matches!(self.config_names, Some(None));
        let look = self
            .name_look
            .as_ref()
            .filter(|look| look.name == typed && !typed.is_empty());
        let mut warnings: Vec<SharedString> = Vec::new();
        if no_file {
            warnings.push(t!("connection.no_ssh_config").into());
        }
        let mut column = ui::field::with_hint(div(), None, cx).gap(px(8.));
        let mut shown = false;
        match look.map(|look| &look.settings) {
            Some(Ok(settings)) => {
                column = column.child(self.settings_facts(settings, cx));
                shown = true;
                // ssh takes a name it does not find as the host name.
                let listed = self.names().contains(&typed);
                if settings.host == typed && !listed && !no_file {
                    warnings.push(t!("connection.not_in_ssh_config", name = typed).into());
                }
            }
            Some(Err(error)) => warnings.insert(0, error.clone()),
            None => {}
        }
        if warnings.is_empty() && !shown {
            return None;
        }
        for (ix, warning) in warnings.into_iter().enumerate() {
            let id = if ix == 0 {
                "ssh-name-warning"
            } else {
                "ssh-name-warning-2"
            };
            column = column.child(ui::message::plain(id, Tone::Warn, warning, cx));
        }
        Some(column)
    }

    fn settings_facts(&self, settings: &NameSettings, cx: &App) -> AnyElement {
        let mut rows: Vec<(SharedString, SharedString)> = vec![
            (
                t!("connection.field.host").into(),
                connect::place(&settings.host, settings.port).into(),
            ),
            (
                t!("connection.field.user").into(),
                settings.user.clone().into(),
            ),
        ];
        if !settings.key_files.is_empty() {
            let files: Vec<String> = settings
                .key_files
                .iter()
                .map(|file| connect::home_as_tilde(file))
                .collect();
            rows.push((
                t!("connection.field.key_file").into(),
                files.join(", ").into(),
            ));
        }
        if let Some(through) = &settings.through {
            rows.push((
                t!("connection.field.through").into(),
                through.replace(',', " → ").into(),
            ));
        } else if let Some(command) = &settings.command {
            rows.push(("ProxyCommand".into(), command.clone().into()));
        }
        dialog::facts("ssh-name-settings", rows, cx)
    }
}
