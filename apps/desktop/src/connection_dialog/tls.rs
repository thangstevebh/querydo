//! The TLS tab: the mode, with what each does, and the files for a server's own CA or a client
//! certificate.

use gpui_kit::component::input::InputState;
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{ConnectionConfig, Database, Login, TlsConfig, TlsMode};
use rust_i18n::t;

use super::{ConnectionDialog, Field, Pick, Problem};
use crate::dialog;
use crate::ui::Tone;
use crate::ui::menu::{Menu, MenuItem, MenuState};
use crate::ui::{self, Size};

/// The mode as the dialog holds it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TlsChoice {
    /// A new connection: the default of its servers, until a mode is chosen.
    Default,
    /// Saved before connections had a TLS mode: Off, and saved so, until a mode is chosen.
    Legacy,
    Chosen(TlsMode),
}

impl TlsChoice {
    /// `None` for [`TlsChoice::Legacy`].
    pub fn mode(self, default: TlsMode) -> Option<TlsMode> {
        match self {
            Self::Default => Some(default),
            Self::Legacy => None,
            Self::Chosen(mode) => Some(mode),
        }
    }

    /// The nearest mode `kind` offers: SQL Server has no Prefer and no Verify CA.
    pub fn offered(self, kind: Database) -> Self {
        let modes = kind.reach().tls_modes;
        match self {
            Self::Chosen(mode) if !modes.is_empty() && !modes.contains(&mode) => {
                Self::Chosen(match mode {
                    TlsMode::Prefer => TlsMode::Require,
                    TlsMode::VerifyCa => TlsMode::VerifyFull,
                    other => other,
                })
            }
            other => other,
        }
    }
}

fn mode_name(mode: Option<TlsMode>) -> SharedString {
    match mode.unwrap_or(TlsMode::Disable) {
        TlsMode::Disable => t!("tls.off"),
        TlsMode::Prefer => t!("tls.prefer"),
        TlsMode::Require => t!("tls.require"),
        TlsMode::VerifyCa => t!("tls.verify_ca"),
        TlsMode::VerifyFull => t!("tls.verify_full"),
    }
    .into()
}

fn mode_does(mode: TlsMode, kind: Database) -> SharedString {
    match mode {
        TlsMode::Disable if kind.reach().encrypts_login => t!("tls.off_does_login"),
        TlsMode::Disable if kind.reach().login == Login::ApiKey => t!("tls.off_does_key"),
        TlsMode::Disable => t!("tls.off_does"),
        TlsMode::Prefer => t!("tls.prefer_does"),
        TlsMode::Require => t!("tls.require_does"),
        TlsMode::VerifyCa => t!("tls.verify_ca_does"),
        TlsMode::VerifyFull => t!("tls.verify_full_does"),
    }
    .into()
}

impl ConnectionDialog {
    fn tls_mode(&self, cx: &App) -> Option<TlsMode> {
        self.tls.mode(self.default_tls(cx))
    }

    pub(super) fn tls_summary(&self, cx: &App) -> SharedString {
        mode_name(self.tls_mode(cx))
    }

    pub(super) fn tls_config(
        &self,
        config: &ConnectionConfig,
        cx: &App,
    ) -> Result<TlsConfig, Problem> {
        let path = |input: &Entity<InputState>| {
            Some(self.text(input, cx))
                .filter(|text| !text.is_empty())
                .map(|text| super::expand_home(&text))
        };
        let mut tls = TlsConfig {
            mode: self.tls_mode(cx),
            ca_file: path(&self.ca_file),
            ..TlsConfig::default()
        };
        if config.kind.reach().client_certificate {
            tls.client_cert = path(&self.client_cert);
            tls.client_key = path(&self.client_key);
            match (&tls.client_cert, &tls.client_key) {
                (Some(_), None) => {
                    return Err(Problem::new(
                        t!("connection.need_client_key"),
                        Some(Field::TlsMode),
                    ));
                }
                (None, Some(_)) => {
                    return Err(Problem::new(
                        t!("connection.need_client_cert"),
                        Some(Field::TlsMode),
                    ));
                }
                _ => {}
            }
        }
        Ok(tls)
    }

    fn toggle_mode_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode_menu.is_some() {
            self.close_menus(window, cx);
        } else if !self.working() {
            let modes = self.kind.reach().tls_modes;
            let shown = match self.tls {
                TlsChoice::Legacy => None,
                _ => self.tls_mode(cx),
            };
            let checked = modes.iter().position(|mode| Some(*mode) == shown);
            self.mode_menu = Some(ui::menu::open(modes.len(), checked, window, cx));
            cx.notify();
        }
    }

    fn choose_mode(&mut self, mode: TlsMode, window: &mut Window, cx: &mut Context<Self>) {
        self.tls = TlsChoice::Chosen(mode);
        self.close_menus(window, cx);
    }

    /// The line under Mode: whose default it is, or that the connection has none.
    fn mode_hint(&self, cx: &App) -> Option<SharedString> {
        let default = self.default_tls(cx);
        match self.tls.mode(default) {
            None => Some(t!("tls.saved_before").into()),
            Some(mode) if mode == default && mode == TlsMode::Disable => {
                Some(t!("tls.default_local").into())
            }
            Some(mode) if mode == default => Some(t!("tls.default_remote").into()),
            Some(_) => None,
        }
    }

    pub(super) fn tls_page(&self, working: bool, cx: &mut Context<Self>) -> Div {
        let input = |state: &Entity<InputState>, id: &'static str, off: bool| {
            ui::input::input(state, id, Size::Regular).disabled(off)
        };
        let mode = self.tls_mode(cx);
        let name = mode_name(mode);
        let pick = ui::button::off(
            ui::picker::picker(
                "field-tls-mode",
                Size::Regular,
                self.mode_menu.is_some(),
                dialog::background(cx),
                ui::listen(cx, |this: &mut Self, window, cx| {
                    this.toggle_mode_menu(window, cx)
                }),
                cx,
            ),
            working,
        )
        .accessibility_label(name.clone())
        .w(px(280.))
        .child(ui::picker::value(name))
        .child(ui::picker::chevron(cx));
        let unchecked = matches!(mode, Some(TlsMode::Prefer | TlsMode::Require));
        let mode_control = div()
            .relative()
            .child(pick)
            .when_some(self.mode_menu.as_ref(), |this, menu| {
                this.child(ui::menu::below(self.mode_menu(menu, mode, cx), false))
            });
        let client = self.kind.reach().client_certificate;
        let client_off = working || !client;
        let logs_in = self.kind.certificate_logs_in();
        let client_hint: SharedString = if logs_in {
            t!("tls.client_logs_in").into()
        } else if client {
            t!("tls.client_hint").into()
        } else {
            t!("tls.no_client", database = self.kind.name()).into()
        };
        dialog::body()
            .child(self.field(t!("tls.mode").into(), mode_control, self.mode_hint(cx), cx))
            // Stays while the mode checks no certificate (architecture overview, Security).
            .when(unchecked, |body| {
                body.child(ui::message::plain(
                    "tls-warning",
                    Tone::Warn,
                    t!("tls.unchecked").into(),
                    cx,
                ))
            })
            .child(self.field(
                t!("tls.ca_file").into(),
                self.file_field(
                    Pick::CaFile,
                    input(&self.ca_file, "field-ca-file", working),
                    working,
                    cx,
                ),
                Some(t!("tls.ca_hint").into()),
                cx,
            ))
            // What takes no SQL and no certificate has no such fields at all.
            .when(self.kind.takes_sql() || client, |body| {
                let cert = self.file_field(
                    Pick::ClientCert,
                    input(&self.client_cert, "field-client-cert", client_off),
                    client_off,
                    cx,
                );
                let key = self.file_field(
                    Pick::ClientKey,
                    input(&self.client_key, "field-client-key", client_off),
                    client_off,
                    cx,
                );
                let (cert_name, key_name) = (t!("tls.client_cert"), t!("tls.client_key"));
                let hint = "field-client-cert-hint";
                let fields = v_flex()
                    .gap(px(10.))
                    .when(!client, |fields| fields.opacity(0.45));
                body.child(match logs_in {
                    // Of both files, so under the second.
                    true => fields
                        .child(self.field(cert_name.into(), cert, None, cx))
                        .child(self.field_with_hint(key_name.into(), key, hint, client_hint, cx)),
                    false => fields
                        .child(self.field_with_hint(cert_name.into(), cert, hint, client_hint, cx))
                        .child(self.field(key_name.into(), key, None, cx)),
                })
            })
    }

    /// Each mode with a line on what it does. SQL Server has three.
    fn mode_menu(
        &self,
        state: &Entity<MenuState>,
        shown: Option<TlsMode>,
        cx: &mut Context<Self>,
    ) -> Menu {
        let chosen = match self.tls {
            TlsChoice::Legacy => None,
            _ => shown,
        };
        let kind = self.kind.db;
        let modes = kind.reach().tls_modes.iter().copied().enumerate();
        Menu::new(
            "tls-mode-menu",
            state,
            340.,
            ui::listen(cx, |this: &mut Self, window, cx| {
                this.close_menus(window, cx)
            }),
        )
        .items(
            modes
                .map(|(ix, mode)| {
                    MenuItem::new(("tls-mode", ix), mode_name(Some(mode)))
                        .checked(chosen == Some(mode))
                        .detail(mode_does(mode, kind))
                        .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                            this.choose_mode(mode, window, cx)
                        }))
                })
                .collect::<Vec<_>>(),
        )
    }
}

#[cfg(test)]
mod tests {
    use qd_core::{Database, DbKind, TlsMode};

    use super::{TlsChoice, mode_does, mode_name};

    #[test]
    fn the_mode_is_the_default_until_chosen() {
        for default in [TlsMode::VerifyFull, TlsMode::Disable] {
            assert_eq!(TlsChoice::Default.mode(default), Some(default));
            assert_eq!(TlsChoice::Legacy.mode(default), None);
            assert_eq!(
                TlsChoice::Chosen(TlsMode::Require).mode(default),
                Some(TlsMode::Require)
            );
        }
    }

    #[test]
    fn sql_server_takes_the_nearest_mode() {
        let sql_server = Database::from(DbKind::SqlServer);
        assert_eq!(
            TlsChoice::Chosen(TlsMode::Prefer).offered(sql_server),
            TlsChoice::Chosen(TlsMode::Require)
        );
        assert_eq!(
            TlsChoice::Chosen(TlsMode::VerifyCa).offered(sql_server),
            TlsChoice::Chosen(TlsMode::VerifyFull)
        );
        assert_eq!(
            TlsChoice::Chosen(TlsMode::Disable).offered(sql_server),
            TlsChoice::Chosen(TlsMode::Disable)
        );
        assert_eq!(
            TlsChoice::Chosen(TlsMode::VerifyCa).offered(DbKind::Postgres.into()),
            TlsChoice::Chosen(TlsMode::VerifyCa)
        );
        assert_eq!(TlsChoice::Legacy.offered(sql_server), TlsChoice::Legacy);
        // SQLite offers none; the choice waits for another type.
        assert_eq!(
            TlsChoice::Chosen(TlsMode::Prefer).offered(DbKind::Sqlite.into()),
            TlsChoice::Chosen(TlsMode::Prefer)
        );
    }

    #[test]
    fn names() {
        assert_eq!(mode_name(None), "Off");
        assert_eq!(
            mode_name(Some(TlsMode::VerifyFull)),
            "Verify CA and host name"
        );
        assert_eq!(
            mode_does(TlsMode::Require, DbKind::Postgres.into()),
            "Always encrypted. Certificate not checked."
        );
    }

    #[test]
    fn off_says_sql_server_still_encrypts_the_sign_in() {
        assert_eq!(
            mode_does(TlsMode::Disable, DbKind::SqlServer.into()),
            "Only the sign-in is encrypted."
        );
        for kind in [DbKind::Postgres, DbKind::MySql] {
            assert_eq!(
                mode_does(TlsMode::Disable, kind.into()),
                "Not encrypted.",
                "{kind:?}"
            );
        }
        assert_eq!(
            mode_does(TlsMode::Require, DbKind::SqlServer.into()),
            mode_does(TlsMode::Require, DbKind::Postgres.into())
        );
    }

    #[test]
    fn what_each_mode_does_on_each_database() {
        let mut said = String::new();
        for kind in DbKind::ALL {
            said.push_str(&format!("{kind:?}\n"));
            for mode in TlsMode::ALL {
                said.push_str(&format!("  {mode:?}: {}\n", mode_does(mode, kind.into())));
            }
        }
        insta::assert_snapshot!(said);
    }
}
