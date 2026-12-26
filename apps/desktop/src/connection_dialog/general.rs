//! The General tab: the fields, as the type of database asks for them.

use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rust_i18n::t;

use super::{ConnectionDialog, EnvironmentId, FolderId, Kind, Pick, SecretKind};
use crate::dialog;
use crate::environments;
use crate::folders;
use crate::theme::{ICON, color, tokens};
use crate::ui::button::Look;
use crate::ui::menu::{Menu, MenuItem, MenuState};
use crate::ui::toggle::Switch;
use crate::ui::{self, Size, Tone};
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use qd_core::Login;
use qd_store::Environment;

/// What an empty Database field opens.
pub fn database_placeholder(kind: Kind) -> SharedString {
    match kind.reach().login_has_database {
        true => t!("connection.placeholder.default_database").into(),
        false => SharedString::default(),
    }
}

impl ConnectionDialog {
    pub(super) fn general_page(&self, working: bool, cx: &mut Context<Self>) -> Div {
        let input = |state: &Entity<gpui_kit::component::input::InputState>, id: &'static str| {
            ui::input::input(state, id, Size::Regular).disabled(working)
        };
        let mut body = dialog::body()
            .child(self.field(
                t!("connection.field.type").into(),
                self.kind_field(working, cx),
                None,
                cx,
            ))
            .child(self.field(
                t!("connection.field.name").into(),
                input(&self.name, "field-name"),
                None,
                cx,
            ));
        if self.kind.is_file() {
            body = body.child(self.field(
                t!("connection.field.file").into(),
                self.file_field(Pick::File, input(&self.file, "field-file"), working, cx),
                Some(t!("connection.hint.file_exists").into()),
                cx,
            ));
        } else {
            // The database's address is the one the SSH server reaches.
            let seen_from = self.ssh_on.then(|| {
                let ssh = self.ssh_end(cx);
                if ssh.is_empty() {
                    t!("connection.hint.seen_from_ssh").into()
                } else {
                    t!("connection.hint.seen_from", ssh = ssh).into()
                }
            });
            let reach = self.kind.reach();
            let by_key = reach.login == Login::ApiKey;
            // Without a query to run there, the database is where the tree opens.
            let database_hint = (!self.kind.takes_sql())
                .then(|| SharedString::from(t!("connection.hint.database_in_tree")));
            body = body
                .child(ui::field::field(
                    t!("connection.field.host"),
                    self.host_field(seen_from, working, cx),
                    cx,
                ))
                .children(
                    self.servers
                        .filled
                        .clone()
                        .map(|text| ui::message::plain("address-filled", Tone::Info, text, cx)),
                )
                .when(reach.names_database, |body| {
                    body.child(self.field(
                        t!("connection.field.database").into(),
                        input(&self.database, "field-database"),
                        database_hint,
                        cx,
                    ))
                })
                .when(!by_key, |body| {
                    body.child(self.field(
                        t!("connection.field.user").into(),
                        input(&self.user, "field-user"),
                        None,
                        cx,
                    ))
                })
                .child(self.secret_field(
                    if by_key {
                        t!("connection.field.api_key").into()
                    } else {
                        t!("connection.field.password").into()
                    },
                    input(&self.password, "field-password"),
                    "field-password-hint",
                    SecretKind::Password,
                    self.secret_hint(by_key),
                    cx,
                ))
                .when(reach.server_set, |body| {
                    body.child(self.field(
                        t!("connection.field.login_database").into(),
                        input(&self.login_database, "field-login-database"),
                        Some(t!("connection.hint.login_database").into()),
                        cx,
                    ))
                });
        }
        // A server that is not told of the flag leaves the login as the guard.
        let exact_floats = self.kind.can().is_some_and(|can| can.exact_floats_option);
        let database = self.kind.name();
        let read_only_hint = match self.kind.can() {
            Some(can) if can.enforces_read_only => t!("connection.hint.read_only"),
            Some(_) => t!("connection.hint.read_only_not_told", database = database),
            None => t!("connection.hint.read_only_role", database = database),
        };
        let takes_writes = self.kind.db.takes_writes();
        body.child(self.field(
            t!("connection.field.folder").into(),
            self.folder_field(working, cx),
            None,
            cx,
        ))
        .child(self.field(
            t!("connection.field.environment").into(),
            self.environment_field(working, cx),
            Some(t!("connection.hint.environment").into()),
            cx,
        ))
        .when(!takes_writes, |body| {
            body.child(
                self.field_with_hint(
                    t!("connection.field.read_only").into(),
                    div()
                        .id("field-read-only-always")
                        .test_support()
                        .h(px(Size::Regular.height()))
                        .flex()
                        .items_center()
                        .aria_label(t!("connection.read_only_always"))
                        .child(t!("connection.read_only_always")),
                    "field-read-only-hint",
                    t!("connection.hint.only_reads", database = self.kind.name()).into(),
                    cx,
                ),
            )
        })
        .when(takes_writes, |body| {
            body.child(
                self.switch_field(
                    t!("connection.field.read_only").into(),
                    Switch::new(
                        "field-read-only",
                        t!("connection.field.read_only"),
                        self.read_only,
                        dialog::background(cx),
                        ui::listen(cx, |this: &mut Self, _, cx| {
                            if !this.working() {
                                this.read_only = !this.read_only;
                                cx.notify();
                            }
                        }),
                    )
                    .disabled(working),
                    "field-read-only-hint",
                    read_only_hint.into(),
                    cx,
                ),
            )
        })
        .when(exact_floats, |body| {
            body.child(
                // Wider than the label column; broken by hand, a wrapped line keeps its space.
                self.switch_field(
                    t!("connection.field.exact_floats_lines").into(),
                    Switch::new(
                        "field-exact-floats",
                        t!("connection.field.exact_floats"),
                        self.exact_floats,
                        dialog::background(cx),
                        ui::listen(cx, |this: &mut Self, _, cx| {
                            if !this.working() {
                                this.exact_floats = !this.exact_floats;
                                cx.notify();
                            }
                        }),
                    )
                    .disabled(working),
                    "field-exact-floats-hint",
                    t!("connection.hint.exact_floats").into(),
                    cx,
                ),
            )
        })
    }

    fn chosen(&self) -> Option<&Environment> {
        let id = self.environment?;
        self.environments
            .iter()
            .find(|environment| environment.id == id)
    }

    /// Read-only takes the environment's default; it can still be changed.
    fn choose(
        &mut self,
        environment: Option<EnvironmentId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.environment = environment;
        if let Some(chosen) = self.chosen() {
            self.read_only = chosen.read_only;
        }
        self.close_menus(window, cx);
    }

    fn toggle_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.environment_menu.is_some() {
            self.close_menus(window, cx);
        } else if !self.working() {
            let checked = match self.environment {
                None => 0,
                Some(id) => self
                    .environments
                    .iter()
                    .position(|environment| environment.id == id)
                    .map_or(0, |ix| ix + 1),
            };
            self.environment_menu = Some(ui::menu::open(
                self.environments.len() + 2,
                Some(checked),
                window,
                cx,
            ));
            cx.notify();
        }
    }

    fn manage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menus(window, cx);
        cx.emit(super::DialogEvent::Manage(self.environment));
    }

    /// The chosen environment, its menu, and Manage….
    fn environment_field(&self, working: bool, cx: &mut Context<Self>) -> Div {
        let chosen = self.chosen();
        let name: SharedString = match chosen {
            Some(environment) => environment.name.clone().into(),
            None => t!("connection.no_environment").into(),
        };
        let pick = ui::button::off(
            ui::picker::picker(
                "field-environment",
                Size::Regular,
                self.environment_menu.is_some(),
                dialog::background(cx),
                ui::listen(cx, |this: &mut Self, window, cx| {
                    this.toggle_menu(window, cx)
                }),
                cx,
            ),
            working,
        )
        .accessibility_label(name.clone())
        .w_full()
        .when_some(chosen, |pick, environment| {
            pick.child(environments::dot(environment.color, 8., cx))
        })
        .child(ui::picker::value(name))
        .child(ui::picker::chevron(cx));
        h_flex()
            .gap(px(8.))
            .child(
                div().relative().flex_1().min_w_0().child(pick).when_some(
                    self.environment_menu.as_ref(),
                    |this, menu| {
                        this.child(ui::menu::below(self.environment_menu(menu, cx), false))
                    },
                ),
            )
            .child(ui::button::off(
                ui::button::on_body(
                    ui::button::button(
                        "manage-environments",
                        None,
                        t!("connection.manage"),
                        Look::Plain,
                        cx,
                    ),
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.manage(window, cx))),
                working,
            ))
    }

    fn environment_menu(&self, state: &Entity<MenuState>, cx: &mut Context<Self>) -> Menu {
        let none = MenuItem::new("environment-none", t!("connection.no_environment"))
            .checked(self.environment.is_none())
            .on_choose(ui::listen(cx, |this: &mut Self, window, cx| {
                this.choose(None, window, cx)
            }));
        let choices = self
            .environments
            .iter()
            .enumerate()
            .map(|(ix, environment)| {
                let id = environment.id;
                MenuItem::new(("environment-choice", ix), environment.name.clone())
                    .checked(self.environment == Some(id))
                    .lead(environments::dot(environment.color, 8., cx))
                    .trail(environment.label.clone())
                    .rule_before(ix == 0)
                    .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                        this.choose(Some(id), window, cx)
                    }))
            });
        let manage = MenuItem::new("environment-manage", t!("connection.manage_environments"))
            .checked(false)
            .rule_before(true)
            .on_choose(ui::listen(cx, |this: &mut Self, window, cx| {
                this.manage(window, cx)
            }));
        Menu::new(
            "environment-menu",
            state,
            240.,
            ui::listen(cx, |this: &mut Self, window, cx| {
                this.close_menus(window, cx)
            }),
        )
        .item(none)
        .items(choices.collect::<Vec<_>>())
        .item(manage)
    }

    /// The folder the connection is in, `Acme › Shop`, or No Folder.
    fn folder_field(&self, working: bool, cx: &mut Context<Self>) -> Div {
        let name: SharedString = match self.folder {
            Some(id) => folders::path_text(&self.folders, id).into(),
            None => t!("move_folder.no_folder").into(),
        };
        let pick = ui::button::off(
            ui::picker::picker(
                "field-folder",
                Size::Regular,
                self.folder_menu.is_some(),
                dialog::background(cx),
                ui::listen(cx, |this: &mut Self, window, cx| {
                    this.toggle_folder_menu(window, cx)
                }),
                cx,
            ),
            working,
        )
        .accessibility_label(name.clone())
        .w_full()
        .when(self.folder.is_some(), |pick| {
            pick.child(
                Icon::new(IconName::Folder)
                    .size(px(ICON))
                    .text_color(color(tokens(cx).fg2)),
            )
        })
        .child(ui::picker::value(name))
        .child(ui::picker::chevron(cx));
        h_flex().child(
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .child(pick)
                .when_some(self.folder_menu.as_ref(), |this, menu| {
                    this.child(ui::menu::below(self.folder_menu(menu, cx), false))
                }),
        )
    }

    /// The folders by path, which the menu's filter also searches.
    fn folder_choices(&self) -> Vec<(FolderId, String)> {
        let mut choices: Vec<(FolderId, String)> = self
            .folders
            .iter()
            .map(|folder| (folder.id, folders::path_text(&self.folders, folder.id)))
            .collect();
        choices.sort_by_cached_key(|(_, path)| path.to_lowercase());
        choices
    }

    fn toggle_folder_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.folder_menu.is_some() {
            self.close_menus(window, cx);
        } else if !self.working() {
            let choices = self.folder_choices();
            let checked = match self.folder {
                None => 0,
                Some(id) => choices
                    .iter()
                    .position(|(choice, _)| *choice == id)
                    .map_or(0, |ix| ix + 1),
            };
            self.folder_menu = Some(ui::menu::open(choices.len() + 1, Some(checked), window, cx));
            cx.notify();
        }
    }

    fn choose_folder(
        &mut self,
        folder: Option<FolderId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.folder = folder;
        self.close_menus(window, cx);
    }

    fn folder_menu(&self, state: &Entity<MenuState>, cx: &mut Context<Self>) -> Menu {
        let none = MenuItem::new("folder-none", t!("move_folder.no_folder"))
            .checked(self.folder.is_none())
            .on_choose(ui::listen(cx, |this: &mut Self, window, cx| {
                this.choose_folder(None, window, cx)
            }));
        let choices = self
            .folder_choices()
            .into_iter()
            .enumerate()
            .map(|(ix, (id, path))| {
                MenuItem::new(("folder-choice", ix), path)
                    .checked(self.folder == Some(id))
                    .rule_before(ix == 0)
                    .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                        this.choose_folder(Some(id), window, cx)
                    }))
            });
        Menu::new(
            "folder-menu",
            state,
            300.,
            ui::listen(cx, |this: &mut Self, window, cx| {
                this.close_menus(window, cx)
            }),
        )
        .item(none)
        .items(choices.collect::<Vec<_>>())
        .nothing(|text| t!("move_folder.nothing", text = text).into())
    }

    /// The databases, one a row: six names are too wide for a row of buttons.
    fn kind_field(&self, working: bool, cx: &mut Context<Self>) -> Div {
        let name = self.kind.name();
        let pick = ui::button::off(
            ui::picker::picker(
                "field-type",
                Size::Regular,
                self.kind_menu.is_some(),
                dialog::background(cx),
                ui::listen(cx, |this: &mut Self, window, cx| {
                    this.toggle_kind_menu(window, cx)
                }),
                cx,
            ),
            working,
        )
        .accessibility_label(name.clone())
        .w_full()
        .child(
            ui::picker::value(name)
                .id("field-type-value")
                .test_support(),
        )
        .child(ui::picker::chevron(cx));
        h_flex().child(
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .child(pick)
                .when_some(self.kind_menu.as_ref(), |this, menu| {
                    this.child(ui::menu::below(self.kind_menu(menu, cx), false))
                }),
        )
    }

    fn toggle_kind_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.kind_menu.is_some() {
            self.close_menus(window, cx);
        } else if !self.working() {
            let kinds = Kind::all();
            let checked = kinds.iter().position(|kind| *kind == self.kind);
            self.kind_menu = Some(ui::menu::open(kinds.len(), checked, window, cx));
            cx.notify();
        }
    }

    fn kind_menu(&self, state: &Entity<MenuState>, cx: &mut Context<Self>) -> Menu {
        let choices = Kind::all().into_iter().map(|kind| {
            MenuItem::new(kind.id(), kind.name())
                .checked(self.kind == kind)
                .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                    this.close_menus(window, cx);
                    this.set_kind(kind, window, cx)
                }))
        });
        Menu::new(
            "type-menu",
            state,
            240.,
            ui::listen(cx, |this: &mut Self, window, cx| {
                this.close_menus(window, cx)
            }),
        )
        .items(choices.collect::<Vec<_>>())
    }

    fn secret_hint(&self, by_key: bool) -> SharedString {
        use crate::system::on_linux;
        match (self.keeps_password() && self.password_found, by_key) {
            (true, true) => on_linux(
                t!("connection.hint.keep_api_key"),
                t!("connection.hint.keep_api_key_linux"),
            ),
            (true, false) => on_linux(
                t!("connection.hint.keep_password"),
                t!("connection.hint.keep_password_linux"),
            ),
            (false, true) => on_linux(
                t!("connection.hint.api_key"),
                t!("connection.hint.api_key_linux"),
            ),
            (false, false) => on_linux(
                t!("connection.hint.keychain"),
                t!("connection.hint.keychain_linux"),
            ),
        }
        .into()
    }
}
