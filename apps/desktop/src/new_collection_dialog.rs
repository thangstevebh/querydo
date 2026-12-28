//! New Collection… of a database: a name, and the command that makes it. The server does not say
//! when a name is taken, so the engine looks first, and the field says it.

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::v_flex;
use gpui_kit::*;
use qd_core::CollectionName;
use qd_engine::{CollectionError, DocumentTexts};
use qd_store::{Environment, SavedConnection};
use rust_i18n::t;

use crate::bridge::EngineBridge;
use crate::bulk_dialog::problem_line;
use crate::dialog::{self, Confirm, Dismiss};
use crate::environments;
use crate::theme;
use crate::ui::button::Look;
use crate::ui::{self, Size, Tone};

const WIDTH: f32 = 480.;

#[derive(Clone)]
pub struct NewCollectionAsk {
    pub saved: SavedConnection,
    /// The environment of the connection, when that counts as production.
    pub production: Option<Environment>,
    pub database: String,
}

pub enum NewCollectionDialogEvent {
    Create(CollectionName),
    Closed,
}

pub struct NewCollectionDialog {
    ask: NewCollectionAsk,
    texts: Option<DocumentTexts>,
    field: Entity<InputState>,
    /// The command for the name typed; none for a name there can't be.
    command: Option<SharedString>,
    /// What is wrong with the name typed.
    problem: Option<SharedString>,
    /// Why the last try made nothing, when it is not the name.
    failed: Option<SharedString>,
    /// The command is on its way, and can't be called back.
    creating: bool,
    focus: FocusHandle,
    scroll: ScrollHandle,
    _typing: Subscription,
}

impl EventEmitter<NewCollectionDialogEvent> for NewCollectionDialog {}

impl NewCollectionDialog {
    pub fn new(ask: NewCollectionAsk, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let field = cx.new(|cx| InputState::new(window, cx));
        field.update(cx, |field, cx| field.focus(window, cx));
        let typing = cx.subscribe(&field, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.typed(cx);
            }
        });
        let engine = cx.global::<EngineBridge>().engine();
        Self {
            texts: engine.document_texts(ask.saved.config.kind),
            ask,
            field,
            command: None,
            problem: None,
            failed: None,
            creating: false,
            focus,
            scroll: ScrollHandle::new(),
            _typing: typing,
        }
    }

    pub fn name_field(&self) -> &Entity<InputState> {
        &self.field
    }

    fn name(&self, cx: &App) -> CollectionName {
        let name = self.field.read(cx).value();
        CollectionName::new(&*self.ask.database, &*name)
    }

    fn typed(&mut self, cx: &mut Context<Self>) {
        let name = self.name(cx);
        self.failed = None;
        self.command = None;
        self.problem = None;
        if let Some(texts) = self.texts.as_ref().filter(|_| !name.collection.is_empty()) {
            match texts.collection_command(&name) {
                Ok(command) => self.command = Some(command.into()),
                Err(why) => self.problem = Some(why.into()),
            }
        }
        cx.notify();
    }

    fn is_ready(&self) -> bool {
        self.command.is_some() && self.problem.is_none() && !self.creating
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        if self.is_ready() {
            self.creating = true;
            self.failed = None;
            cx.emit(NewCollectionDialogEvent::Create(self.name(cx)));
            cx.notify();
        }
    }

    /// Nothing was made, or not for certain. The name stays, to be changed or tried again.
    pub fn not_created(&mut self, why: NotCreated, window: &mut Window, cx: &mut Context<Self>) {
        self.creating = false;
        match why {
            NotCreated::Collection(
                error @ (CollectionError::Taken { .. } | CollectionError::Problem(_)),
            ) => {
                self.command = None;
                self.problem = Some(error.to_string().into());
            }
            why => self.failed = Some(why.text()),
        }
        self.field.update(cx, |field, cx| field.focus(window, cx));
        cx.notify();
    }

    fn copy(&self, cx: &mut Context<Self>) {
        if let Some(command) = &self.command {
            cx.write_to_clipboard(ClipboardItem::new_string(command.to_string()));
        }
    }
}

/// Why there is no new collection.
#[derive(Clone, Debug)]
pub enum NotCreated {
    /// There was no connection to ask over.
    NotConnected(SharedString),
    Collection(CollectionError),
}

impl NotCreated {
    pub fn text(&self) -> SharedString {
        match self {
            Self::NotConnected(why) => why.clone(),
            Self::Collection(error) => error.to_string().into(),
        }
    }
}

impl Render for NewCollectionDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title: SharedString = t!("collections.create_in", database = self.ask.database).into();
        let badge = self.ask.production.as_ref().map(|environment| {
            let Environment { label, color, .. } = environment;
            (label.clone().into(), environments::badge(label, *color, cx))
        });
        let place = t!("bulk.place", place = self.ask.saved.name);
        dialog::panel("new-collection-dialog", WIDTH, cx)
            .max_h(dialog::max_height(window, cx))
            .key_context(dialog::CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &Confirm, _, cx| this.create(cx)))
            .on_action(
                cx.listener(|_, _: &Dismiss, _, cx| cx.emit(NewCollectionDialogEvent::Closed)),
            )
            .test_support()
            .aria_label(title.clone())
            .child(
                dialog::title(IconName::Table2, None, title.clone())
                    .id("new-collection-title")
                    .test_support()
                    .aria_label(title),
            )
            .child(dialog::explanation_with(
                "new-collection-place",
                &place,
                badge,
                cx,
            ))
            .child(self.body(cx))
            .child(self.footer(cx))
            .focus_trap("new-collection-dialog", &self.focus)
    }
}

impl NewCollectionDialog {
    fn body(&self, cx: &mut Context<Self>) -> Div {
        let field = ui::input::input(&self.field, "new-collection-name", Size::Regular)
            .font_family(theme::code_font(cx))
            .disabled(self.creating);
        let problem = self.problem.clone();
        let problem = problem.map(|why| problem_line("new-collection-problem", why, cx));
        let field = v_flex().child(field).children(problem);
        let command = self.command.clone();
        let command =
            command.map(|command| dialog::whole_commands("new-collection-command", command, cx));
        let waiting = self.creating.then(|| {
            let name = self.field.read(cx).value();
            let text: SharedString = t!("collections.creating", name = name).into();
            ui::spinner::waiting(text.clone(), cx)
                .id("new-collection-waiting")
                .test_support()
                .aria_label(text)
        });
        let failed = self.failed.clone();
        let failed =
            failed.map(|why| ui::message::plain("new-collection-error", Tone::Err, why, cx));
        let content = v_flex()
            .gap(px(10.))
            .child(ui::field::field(t!("collections.name"), field, cx))
            .children(command)
            .children(waiting)
            .children(failed);
        dialog::body().min_h_0().child(dialog::scrolling(
            "new-collection-body",
            &self.scroll,
            content,
        ))
    }

    fn footer(&self, cx: &mut Context<Self>) -> Div {
        let copy = self.command.is_some().then(|| {
            let icon = Some(IconName::Copy);
            let label = t!("result.copy");
            ui::button::button("new-collection-copy", icon, label, Look::Plain, cx)
                .on_click(cx.listener(|this, _, _, cx| this.copy(cx)))
        });
        // The dialog can go meanwhile, and the command goes on.
        let cancel = match self.creating {
            true => t!("bulk.close"),
            false => t!("dialog.cancel"),
        };
        let cancel = ui::button::button("new-collection-cancel", None, cancel, Look::Plain, cx)
            .on_click(cx.listener(|_, _, _, cx| cx.emit(NewCollectionDialogEvent::Closed)));
        let label = t!("collections.create_button");
        let create = ui::button::button("new-collection-run", None, label, Look::Primary, cx)
            .on_click(cx.listener(|this, _, _, cx| this.create(cx)));
        dialog::footer(cx)
            .children(copy)
            .child(div().flex_1())
            .child(cancel)
            .child(ui::button::off(create, !self.is_ready()))
    }
}
