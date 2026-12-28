//! Create Index… of a collection of documents: the keys, the name and the options, with the command
//! as the database's shell writes it under them. An index that makes the server delete documents is
//! looked at first: where there are such documents now, the user reads how many and types the name
//! of the collection.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{
    EditorState, Enter, IndentInline, InputEvent, InputState, OutdentInline,
};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{IndexKey, IndexPart, KeyOrder, NewDocumentIndex};
use qd_store::{Environment, SavedConnection};
use rust_i18n::t;

use crate::bulk_dialog::problem_line;
use crate::dialog::{self, Confirm, Dismiss};
use crate::documents_tab::{DocumentsView, ReviewedIndex, documents_said, index_age};
use crate::environments;
use crate::highlight;
use crate::result::count;
use crate::suggest::{self, Suggest};
use crate::table_tab::{field_editor, one_line};
use crate::theme::{self, HIT_LG, ICON_SM, TEXT_SM, color, tokens};
use crate::ui::button::Look;
use crate::ui::menu::{Menu, MenuItem, MenuState};
use crate::ui::toggle::Checkbox;
use crate::ui::{self, Size, Tone};

const WIDTH: f32 = 620.;
/// The line of a field of code, inside its border.
const LINE: f32 = HIT_LG - 2.;
const ORDER_WIDTH: f32 = 150.;
const ORDER_MENU_WIDTH: f32 = 200.;
const UNIT_WIDTH: f32 = 100.;
const AFTER_WIDTH: f32 = 80.;
/// How long the typing stops before the app says what is wrong.
const CHECK_AFTER: Duration = Duration::from_millis(700);

#[derive(Clone)]
pub struct IndexAsk {
    /// The tab of the collection.
    pub view: Entity<DocumentsView>,
    pub saved: SavedConnection,
    /// The environment of the connection, when that counts as production.
    pub production: Option<Environment>,
}

pub enum IndexDialogEvent {
    /// The server is at it, and the tab follows that.
    Started,
    Closed,
}

/// A field of code that holds one line.
struct Line {
    editor: Entity<EditorState>,
    suggest: Entity<Suggest>,
    _edits: Subscription,
}

struct KeyRow {
    id: usize,
    path: Line,
    order: KeyOrder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit {
    Seconds,
    Minutes,
    Hours,
    Days,
}

impl Unit {
    const ALL: [Self; 4] = [Self::Seconds, Self::Minutes, Self::Hours, Self::Days];

    fn seconds(self) -> u64 {
        match self {
            Self::Seconds => 1,
            Self::Minutes => 60,
            Self::Hours => 3_600,
            Self::Days => 86_400,
        }
    }

    fn name(self) -> SharedString {
        match self {
            Self::Seconds => t!("indexes.seconds"),
            Self::Minutes => t!("indexes.minutes"),
            Self::Hours => t!("indexes.hours"),
            Self::Days => t!("indexes.days"),
        }
        .into()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuOf {
    /// The order of the key with this number.
    Order(usize),
    Unit,
}

/// What the fields say together.
enum Read {
    /// A field that is needed is empty.
    NotYet,
    Wrong(IndexPart, SharedString),
    Index {
        index: NewDocumentIndex,
        command: SharedString,
        expires: bool,
    },
}

enum Stage {
    Form,
    /// The server is asked what is in the way; dropping it stops that.
    Looking {
        _task: Task<()>,
    },
    /// Documents would be deleted.
    Agree(Agree),
}

struct Agree {
    reviewed: ReviewedIndex,
    name: SharedString,
    field: Entity<InputState>,
    _typing: Subscription,
}

pub struct IndexDialog {
    ask: IndexAsk,
    /// `shop.orders`.
    name: SharedString,
    keys: Vec<KeyRow>,
    /// The number of the next key.
    next: usize,
    index_name: Entity<InputState>,
    unique: bool,
    filters: bool,
    condition: Line,
    expires: bool,
    after: Entity<InputState>,
    unit: Unit,
    read: Read,
    /// The last command that the fields made: it stays, dimmed, while they make none.
    command: Option<SharedString>,
    /// What is wrong is said once the typing stops.
    says: bool,
    /// Why the server's answer lets no index be made, or why it did not begin.
    refused: Option<SharedString>,
    menu: Option<(MenuOf, Entity<MenuState>)>,
    stage: Stage,
    focus: FocusHandle,
    scroll: ScrollHandle,
    _checking: Option<Task<()>>,
    _events: [Subscription; 3],
}

impl EventEmitter<IndexDialogEvent> for IndexDialog {}

impl Line {
    fn new(
        language: Option<&'static str>,
        suggest: impl FnOnce(Entity<EditorState>, &mut Context<IndexDialog>) -> Entity<Suggest>,
        window: &mut Window,
        cx: &mut Context<IndexDialog>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .indent_guides(false)
                .scroll_beyond_last_line(Some(0))
                .cursor_surrounding_lines(Some(0));
            if let Some(language) = language {
                editor = editor.language(language);
                editor.set_highlighter_factory(highlight::factory(), cx);
            }
            editor.set_soft_wrap(false, window, cx);
            editor
        });
        let edits = cx.subscribe_in(
            &editor,
            window,
            |this, editor, event: &InputEvent, window, cx| {
                if !matches!(event, InputEvent::Change) {
                    return;
                }
                let text = editor.read(cx).value();
                // Lines come only with a paste.
                if let std::borrow::Cow::Owned(line) = one_line(&text) {
                    let line = line.trim().to_owned();
                    editor.update(cx, |editor, cx| {
                        let end = line.len();
                        editor.set_value(line, window, cx);
                        editor.set_selected_range(end..end, cx);
                    });
                }
                this.edited(window, cx);
            },
        );
        Self {
            suggest: suggest(editor.clone(), cx),
            editor,
            _edits: edits,
        }
    }

    fn text(&self, cx: &App) -> String {
        self.editor.read(cx).value().trim().to_owned()
    }

    fn focus(&self, window: &mut Window, cx: &mut App) {
        self.editor
            .update(cx, |editor, cx| editor.focus(window, cx));
    }
}

impl IndexDialog {
    pub fn new(ask: IndexAsk, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = ask.view.read(cx).name().to_string().into();
        let index_name = cx.new(|cx| InputState::new(window, cx));
        let after = cx.new(|cx| InputState::new(window, cx));
        let typed = |this: &mut Self,
                     _: &Entity<InputState>,
                     event: &InputEvent,
                     window: &mut Window,
                     cx: &mut Context<Self>| {
            if matches!(event, InputEvent::Change) {
                this.edited(window, cx);
            }
        };
        let events = [
            cx.subscribe_in(&index_name, window, typed),
            cx.subscribe_in(&after, window, typed),
            // The number of documents and the keys may come while the dialog is open.
            cx.observe(&ask.view, |_, _, cx| cx.notify()),
        ];
        let keys = ask
            .view
            .update(cx, |_, cx| DocumentsView::index_condition_keys(cx));
        let condition = Line::new(
            Some(highlight::DOCUMENT),
            |editor, cx| cx.new(|cx| Suggest::of_documents(editor, keys, cx)),
            window,
            cx,
        );
        let mut dialog = Self {
            ask,
            name,
            keys: Vec::new(),
            next: 0,
            index_name,
            unique: false,
            filters: false,
            condition,
            expires: false,
            after,
            unit: Unit::Days,
            read: Read::NotYet,
            command: None,
            says: false,
            refused: None,
            menu: None,
            stage: Stage::Form,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            _checking: None,
            _events: events,
        };
        dialog.add_key(window, cx);
        dialog
    }

    /// The editor of the key at `row`, from 0.
    pub fn key_editor(&self, row: usize) -> Option<&Entity<EditorState>> {
        self.keys.get(row).map(|key| &key.path.editor)
    }

    pub fn condition_editor(&self) -> &Entity<EditorState> {
        &self.condition.editor
    }

    fn add_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let names = self
            .ask
            .view
            .update(cx, |_, cx| DocumentsView::index_keys(cx));
        let path = Line::new(
            None,
            |editor, cx| cx.new(|cx| Suggest::of_names(editor, names, cx)),
            window,
            cx,
        );
        path.focus(window, cx);
        self.keys.push(KeyRow {
            id: self.next,
            path,
            order: KeyOrder::Ascending,
        });
        self.next += 1;
        self.edited(window, cx);
    }

    /// The last key stays.
    fn remove_key(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.keys.iter().position(|key| key.id == id);
        let Some(at) = at.filter(|_| self.keys.len() > 1) else {
            return;
        };
        self.keys.remove(at);
        self.keys[at.min(self.keys.len() - 1)]
            .path
            .focus(window, cx);
        self.edited(window, cx);
    }

    fn toggle(&mut self, part: IndexPart, window: &mut Window, cx: &mut Context<Self>) {
        match part {
            IndexPart::Filter => {
                self.filters = !self.filters;
                if self.filters {
                    self.condition.focus(window, cx);
                }
            }
            IndexPart::Expiry => {
                self.expires = !self.expires;
                if self.expires {
                    self.after.update(cx, |after, cx| after.focus(window, cx));
                }
            }
            _ => self.unique = !self.unique,
        }
        self.edited(window, cx);
    }
}

/// What the fields say.
impl IndexDialog {
    fn edited(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let usual = self.usual_name(cx).unwrap_or_default();
        self.index_name
            .update(cx, |name, cx| name.set_placeholder(usual, window, cx));
        self.read = self.read(cx);
        if let Read::Index { command, .. } = &self.read {
            self.command = Some(command.clone());
        }
        self.says = false;
        self.refused = None;
        self._checking = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CHECK_AFTER).await;
                let waits = this.update(cx, |this, cx| {
                    // A word half typed is being chosen from the menu.
                    let mut fields = this.keys.iter().map(|key| &key.path);
                    if fields.any(|field| field.suggest.read(cx).is_open())
                        || this.condition.suggest.read(cx).is_open()
                    {
                        return true;
                    }
                    this.says = true;
                    cx.notify();
                    false
                });
                if !matches!(waits, Ok(true)) {
                    return;
                }
            }
        }));
        cx.notify();
    }

    fn read(&self, cx: &App) -> Read {
        let view = self.ask.view.read(cx);
        let Some(texts) = view.document_texts() else {
            return Read::NotYet;
        };
        let keys: Vec<IndexKey> = self
            .keys
            .iter()
            .map(|key| IndexKey {
                path: key.path.text(cx),
                order: key.order.clone(),
            })
            .collect();
        if keys.iter().any(|key| key.path.is_empty()) {
            return Read::NotYet;
        }
        let filter = match self.filters {
            false => None,
            true => {
                let text = self.condition.text(cx);
                if text.is_empty() {
                    return Read::NotYet;
                }
                match view.read_index_condition(&text) {
                    Ok(Some(filter)) => Some(filter),
                    Ok(None) => {
                        let why = t!("indexes.no_condition").into();
                        return Read::Wrong(IndexPart::Filter, why);
                    }
                    Err(why) => return Read::Wrong(IndexPart::Filter, why),
                }
            }
        };
        let expires_after_seconds = match self.expires {
            false => None,
            true => match seconds(&self.after.read(cx).value(), self.unit) {
                Ok(None) => return Read::NotYet,
                Ok(seconds) => seconds,
                Err(NotANumber) => {
                    let why = t!("indexes.not_a_number").into();
                    return Read::Wrong(IndexPart::Expiry, why);
                }
            },
        };
        let index = NewDocumentIndex {
            keys,
            name: self.index_name.read(cx).value().trim().to_owned(),
            unique: self.unique,
            filter,
            expires_after_seconds,
        };
        match texts.index_command(&view.name().collection, &index) {
            Ok(command) => Read::Index {
                index,
                command: command.text.into(),
                expires: command.expires,
            },
            Err(problem) => Read::Wrong(problem.part, problem.said.into()),
        }
    }

    /// The name that the server's own tools would give an index on these keys.
    pub fn usual_name(&self, cx: &App) -> Option<SharedString> {
        let view = self.ask.view.read(cx);
        let keys = self.keys.iter().map(|key| IndexKey {
            path: key.path.text(cx),
            order: key.order.clone(),
        });
        let index = NewDocumentIndex {
            keys: keys.collect(),
            name: String::new(),
            unique: false,
            filter: None,
            expires_after_seconds: None,
        };
        let command = view
            .document_texts()?
            .index_command(&view.name().collection, &index);
        command.ok().map(|command| command.name.into())
    }

    /// What is wrong with `part`, once it may be said.
    fn wrong(&self, part: IndexPart) -> Option<SharedString> {
        match &self.read {
            Read::Wrong(at, why) if self.says && *at == part => Some(why.clone()),
            _ => None,
        }
    }
}

struct NotANumber;

/// `None` while nothing is typed.
fn seconds(text: &str, unit: Unit) -> Result<Option<u64>, NotANumber> {
    let digits: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ',')
        .collect();
    if digits.is_empty() {
        return Ok(None);
    }
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(NotANumber);
    }
    // A number too long for this is too long for the server as well, which says how long it may be.
    let number: u64 = digits.parse().unwrap_or(u64::MAX);
    Ok(Some(number.saturating_mul(unit.seconds())))
}

fn order_name(order: &KeyOrder) -> SharedString {
    match order {
        KeyOrder::Ascending => t!("indexes.ascending").into(),
        KeyOrder::Descending => t!("indexes.descending").into(),
        KeyOrder::Special(kind) => match kind.as_str() {
            "text" => t!("indexes.text").into(),
            "2dsphere" => t!("indexes.places").into(),
            "hashed" => t!("indexes.hashed").into(),
            other => other.to_owned().into(),
        },
    }
}

/// Going on.
impl IndexDialog {
    /// Create Index, and `Enter` in a field. A field that is needed and empty takes the focus.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.stage, Stage::Form) {
            return;
        }
        let Read::Index { index, .. } = &self.read else {
            self.says = true;
            self.go_to_empty(window, cx);
            return cx.notify();
        };
        let (index, saved) = (index.clone(), self.ask.saved.clone());
        let looking = self
            .ask
            .view
            .update(cx, |view, cx| view.review_index(index, &saved, cx));
        self.refused = None;
        self.menu = None;
        let task = cx.spawn_in(window, async move |this, cx| {
            let looked = looking.await;
            let _ = this.update_in(cx, |this, window, cx| match looked {
                Ok(reviewed) => match reviewed.plan.name_to_type() {
                    None => this.create(&reviewed, None, window, cx),
                    Some(name) => {
                        let name = name.to_owned().into();
                        this.ask_first(reviewed, name, window, cx)
                    }
                },
                Err(why) => this.back(Some(why), window, cx),
            });
        });
        self.stage = Stage::Looking { _task: task };
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn go_to_empty(&self, window: &mut Window, cx: &mut Context<Self>) {
        let mut keys = self.keys.iter().map(|key| &key.path);
        if let Some(empty) = keys.find(|path| path.text(cx).is_empty()) {
            empty.focus(window, cx);
        } else if self.filters && self.condition.text(cx).is_empty() {
            self.condition.focus(window, cx);
        } else if self.expires && self.after.read(cx).value().trim().is_empty() {
            self.after.update(cx, |after, cx| after.focus(window, cx));
        }
    }

    /// The form as it was, with why there is no index.
    fn back(&mut self, why: Option<SharedString>, window: &mut Window, cx: &mut Context<Self>) {
        self.stage = Stage::Form;
        self.refused = why;
        if let Some(key) = self.keys.first() {
            key.path.focus(window, cx);
        }
        cx.notify();
    }

    fn ask_first(
        &mut self,
        reviewed: ReviewedIndex,
        name: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let field = cx.new(|cx| InputState::new(window, cx));
        field.update(cx, |field, cx| field.focus(window, cx));
        let typing = cx.subscribe(&field, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.refused = None;
                cx.notify();
            }
        });
        self.scroll = ScrollHandle::new();
        self.stage = Stage::Agree(Agree {
            reviewed,
            name,
            field,
            _typing: typing,
        });
        cx.notify();
    }

    /// Create Index and Delete.
    fn agree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Stage::Agree(agree) = &self.stage else {
            return;
        };
        if !agree.is_agreed(cx) {
            return;
        }
        let (reviewed, name) = (agree.reviewed.clone(), agree.name.clone());
        self.create(&reviewed, Some(&name), window, cx);
    }

    fn create(
        &mut self,
        reviewed: &ReviewedIndex,
        typed: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = self.ask.saved.clone();
        let began = self.ask.view.update(cx, |view, cx| {
            view.create_index(reviewed, typed, &saved, window, cx)
        });
        match began {
            Ok(()) => cx.emit(IndexDialogEvent::Started),
            Err(why) => self.back(Some(why), window, cx),
        }
    }

    /// `Enter` where no field took it. Where documents would be deleted it does nothing, not even
    /// in the field of the name: that takes a click, or `Tab` and `Space`.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.submit(window, cx);
    }

    /// `Esc` and Cancel. What was typed is not lost with a look at the server.
    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.stage {
            Stage::Looking { .. } => self.back(None, window, cx),
            _ => cx.emit(IndexDialogEvent::Closed),
        }
    }

    fn shown_command(&self) -> Option<SharedString> {
        match &self.stage {
            Stage::Agree(agree) => Some(agree.reviewed.plan.command().to_owned().into()),
            _ => match &self.read {
                Read::Index { command, .. } => Some(command.clone()),
                _ => None,
            },
        }
    }

    fn copy(&self, cx: &mut Context<Self>) {
        if let Some(command) = self.shown_command() {
            cx.write_to_clipboard(ClipboardItem::new_string(command.to_string()));
        }
    }

    fn open_menu(&mut self, of: MenuOf, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.as_ref().is_some_and(|(open, _)| *open == of) {
            return self.close_menu(window, cx);
        }
        let (items, checked) = match of {
            MenuOf::Order(id) => {
                let orders = self.orders(cx);
                let key = self.keys.iter().find(|key| key.id == id);
                let now = key.and_then(|key| orders.iter().position(|it| *it == key.order));
                (orders.len(), now)
            }
            MenuOf::Unit => {
                let now = Unit::ALL.iter().position(|it| *it == self.unit);
                (Unit::ALL.len(), now)
            }
        };
        self.menu = Some((of, ui::menu::open(items, checked, window, cx)));
        cx.notify();
    }

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, state)) = self.menu.take() {
            ui::menu::restore_focus(&state, window, cx);
            cx.notify();
        }
    }

    fn orders(&self, cx: &App) -> Vec<KeyOrder> {
        let texts = self.ask.view.read(cx).document_texts();
        texts.map(|texts| texts.index_orders()).unwrap_or_default()
    }
}

impl Agree {
    fn is_agreed(&self, cx: &App) -> bool {
        self.field.read(cx).value() == self.name
    }
}

impl Render for IndexDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let agrees = matches!(self.stage, Stage::Agree(_));
        let icon = match agrees {
            true => IconName::Trash,
            false => IconName::ListOrdered,
        };
        let title: SharedString = self.title().into();
        let badge = self.ask.production.as_ref().map(|environment| {
            let Environment { label, color, .. } = environment;
            (label.clone().into(), environments::badge(label, *color, cx))
        });
        let place = t!("bulk.place", place = self.ask.saved.name);
        let documents = self.ask.view.read(cx).documents_about();
        let place = match documents.filter(|_| !agrees) {
            Some(documents) => format!("{place} · {}", about(documents)),
            None => place.into_owned(),
        };
        let body = match &self.stage {
            Stage::Agree(agree) => self.agree_body(agree, cx),
            _ => self.form(window, cx),
        };
        dialog::panel("index-dialog", WIDTH, cx)
            .max_h(dialog::max_height(window, cx))
            .key_context(dialog::CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.dismiss(window, cx)))
            .test_support()
            .aria_label(title.clone())
            .child(
                dialog::title(icon, None, title.clone())
                    .id("index-title")
                    .test_support()
                    .aria_label(title),
            )
            .child(dialog::explanation_with("index-place", &place, badge, cx))
            .child(body)
            .child(self.footer(cx))
            .focus_trap("index-dialog", &self.focus)
    }
}

/// `about 1,000,000 documents`.
pub(crate) fn about(documents: u64) -> String {
    match documents {
        1 => t!("indexes.about_one").into(),
        _ => t!("indexes.about", documents = count(documents as usize)).into(),
    }
}

impl IndexDialog {
    fn title(&self) -> String {
        match &self.stage {
            Stage::Agree(agree) => {
                let expired = agree.reviewed.plan.expired().unwrap_or_default();
                t!(
                    "indexes.create_and_delete",
                    documents = documents_said(expired)
                )
                .into()
            }
            _ => t!("indexes.create_on", name = self.name).into(),
        }
    }

    fn line(
        &self,
        id: impl Into<ElementId>,
        label: SharedString,
        line: &Line,
        wrong: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = tokens(cx);
        let focused = line.editor.focus_handle(cx).is_focused(window);
        let border = match (wrong, focused) {
            (true, _) => tokens.err,
            (false, true) => tokens.accent,
            (false, false) => tokens.edge,
        };
        suggest::keys(div().id(id), &line.suggest)
            .test_support()
            .aria_label(label)
            .flex_1()
            .min_w_0()
            .h(px(HIT_LG))
            .px(px(5.))
            .border_1()
            .border_color(color(border))
            .bg(cx.theme().input_background())
            .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                this.submit(window, cx);
                cx.stop_propagation();
            }))
            .capture_action(|_: &IndentInline, window, cx| {
                window.focus_next(cx);
                cx.stop_propagation();
            })
            .capture_action(|_: &OutdentInline, window, cx| {
                window.focus_prev(cx);
                cx.stop_propagation();
            })
            .child(field_editor(&line.editor, LINE, cx).h(px(LINE)))
            .children(suggest::menu(&line.suggest, "", None, window, cx))
            .into_any_element()
    }

    fn key_row(&self, at: usize, window: &Window, cx: &mut Context<Self>) -> Div {
        let tokens = tokens(cx);
        let key = &self.keys[at];
        let id = key.id;
        let wrong = self.wrong(IndexPart::Key(at));
        let label = t!("indexes.key", number = at + 1).into();
        let path = self.line(
            ("index-key", at),
            label,
            &key.path,
            wrong.is_some(),
            window,
            cx,
        );
        let open = self.menu.as_ref();
        let open = open.filter(|(of, _)| *of == MenuOf::Order(id));
        let state = open.map(|(_, state)| state.clone());
        let name = order_name(&key.order);
        let order = ui::picker::picker(
            ("index-order", at),
            Size::Regular,
            state.is_some(),
            dialog::background(cx),
            ui::listen(cx, move |this: &mut Self, window, cx| {
                this.open_menu(MenuOf::Order(id), window, cx)
            }),
            cx,
        )
        .w(px(ORDER_WIDTH))
        .accessibility_label(name.clone())
        .child(ui::picker::value(name))
        .child(ui::picker::chevron(cx));
        let menu = state.map(|state| ui::menu::below(self.order_menu(id, &state, cx), false));
        let remove = ui::button::icon_button(
            ("index-key-remove", at),
            IconName::X,
            ICON_SM,
            t!("indexes.remove_key", number = at + 1),
        )
        .ghost()
        .disabled(self.keys.len() == 1)
        .on_click(cx.listener(move |this, _, window, cx| this.remove_key(id, window, cx)));
        let row = h_flex()
            .gap(px(6.))
            .child(
                div()
                    .w(px(14.))
                    .flex_none()
                    .text_right()
                    .text_size(px(TEXT_SM))
                    .text_color(color(tokens.fg2))
                    .child((at + 1).to_string()),
            )
            .child(path)
            .child(div().relative().flex_none().child(order).children(menu))
            .child(remove);
        v_flex()
            .child(row)
            .children(wrong.map(|why| problem_line("index-key-problem", why, cx)))
    }

    fn order_menu(&self, id: usize, state: &Entity<MenuState>, cx: &Context<Self>) -> Menu {
        let now = self.keys.iter().find(|key| key.id == id);
        let now = now.map(|key| key.order.clone());
        let close = ui::listen(cx, |this: &mut Self, window, cx| {
            this.close_menu(window, cx)
        });
        let mut special = false;
        let orders = self.orders(cx).into_iter().enumerate();
        let items = orders.map(|(ix, order)| {
            // The first of the kinds stands apart from the two directions.
            let kind = matches!(order, KeyOrder::Special(_));
            let first = kind && !std::mem::replace(&mut special, kind);
            MenuItem::new(("index-order-item", ix), order_name(&order))
                .checked(now.as_ref() == Some(&order))
                .rule_before(first)
                .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                    this.close_menu(window, cx);
                    if let Some(key) = this.keys.iter_mut().find(|key| key.id == id) {
                        key.order = order.clone();
                    }
                    this.edited(window, cx);
                }))
        });
        let items: Vec<MenuItem> = items.collect();
        Menu::new("index-order-menu", state, ORDER_MENU_WIDTH, close).items(items)
    }

    fn keys_field(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let mut rows = v_flex().gap(px(6.));
        for at in 0..self.keys.len() {
            rows = rows.child(self.key_row(at, window, cx));
        }
        let add = ui::button::small_button(
            "index-add-key",
            Some(IconName::Plus),
            t!("indexes.add_key"),
            Look::Plain,
            dialog::background(cx),
            cx,
        )
        .on_click(cx.listener(|this, _, window, cx| this.add_key(window, cx)));
        let add = h_flex()
            .pl(px(20.))
            .child(ui::button::off(add, self.expires));
        let hint = (!self.expires).then(|| ui::field::hint(t!("indexes.keys_hint"), cx));
        let wrong = self.wrong(IndexPart::Keys);
        rows.child(add)
            .children(hint)
            .children(wrong.map(|why| problem_line("index-keys-problem", why, cx)))
    }

    fn options(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let tokens = tokens(cx);
        let part = |id, label: std::borrow::Cow<'static, str>, on, part| {
            let toggle = ui::listen(cx, move |this: &mut Self, window, cx| {
                this.toggle(part, window, cx)
            });
            Checkbox::new(id, label, on, dialog::background(cx), toggle)
        };
        let unique = part(
            "index-unique",
            t!("indexes.unique"),
            self.unique,
            IndexPart::Unique,
        );
        let filters = part(
            "index-filters",
            t!("indexes.filters"),
            self.filters,
            IndexPart::Filter,
        );
        let expires = part(
            "index-expires",
            t!("indexes.expires"),
            self.expires,
            IndexPart::Expiry,
        );
        let wrong = |part, id| {
            let why = self.wrong(part);
            why.map(|why| problem_line(id, why, cx))
        };
        let of_unique = wrong(IndexPart::Unique, "index-unique-problem");
        let of_filter = wrong(IndexPart::Filter, "index-condition-problem");
        let of_expiry = wrong(IndexPart::Expiry, "index-after-problem");
        let condition = self.filters.then(|| {
            let label = t!("indexes.condition").into();
            let wrong = of_filter.is_some();
            let line = self.line("index-condition", label, &self.condition, wrong, window, cx);
            v_flex()
                .pl(px(21.))
                .child(h_flex().child(line))
                .children(of_filter)
        });
        let after = self.expires.then(|| {
            let open = self.menu.as_ref().filter(|(of, _)| *of == MenuOf::Unit);
            let state = open.map(|(_, state)| state.clone());
            let unit = ui::picker::picker(
                "index-unit",
                Size::Regular,
                state.is_some(),
                dialog::background(cx),
                ui::listen(cx, |this: &mut Self, window, cx| {
                    this.open_menu(MenuOf::Unit, window, cx)
                }),
                cx,
            )
            .w(px(UNIT_WIDTH))
            .accessibility_label(self.unit.name())
            .child(ui::picker::value(self.unit.name()))
            .child(ui::picker::chevron(cx));
            let menu = state.map(|state| ui::menu::below(self.unit_menu(&state, cx), false));
            let key = self.keys.first().map(|key| key.path.text(cx));
            let key = key.filter(|key| !key.is_empty());
            let hint = key.map(|key| {
                let text: SharedString = t!("indexes.after_key", key = key).into();
                div()
                    .id("index-after-hint")
                    .test_support()
                    .aria_label(text.clone())
                    .min_w_0()
                    .truncate()
                    .text_size(px(TEXT_SM))
                    .text_color(color(tokens.fg2))
                    .child(text)
            });
            let line = h_flex()
                .gap(px(6.))
                .child(
                    ui::input::input(&self.after, "index-after", Size::Regular)
                        .w(px(AFTER_WIDTH))
                        .flex_none(),
                )
                .child(div().relative().flex_none().child(unit).children(menu))
                .children(hint);
            v_flex().pl(px(21.)).child(line).children(of_expiry)
        });
        v_flex()
            .items_start()
            .gap(px(2.))
            .child(unique)
            .children(of_unique)
            .child(filters)
            .children(condition.map(|it| it.w_full()))
            .child(expires)
            .children(after.map(|it| it.w_full()))
    }

    fn unit_menu(&self, state: &Entity<MenuState>, cx: &Context<Self>) -> Menu {
        let close = ui::listen(cx, |this: &mut Self, window, cx| {
            this.close_menu(window, cx)
        });
        let units = Unit::ALL.into_iter().enumerate();
        let items = units.map(|(ix, unit)| {
            MenuItem::new(("index-unit-item", ix), unit.name())
                .checked(unit == self.unit)
                .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                    this.close_menu(window, cx);
                    this.unit = unit;
                    this.edited(window, cx);
                }))
        });
        let items: Vec<MenuItem> = items.collect();
        Menu::new("index-unit-menu", state, 140., close).items(items)
    }

    fn form(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let wrong = self.wrong(IndexPart::Name);
        let name = ui::input::input(&self.index_name, "index-name", Size::Regular)
            .font_family(theme::code_font(cx))
            .when(wrong.is_some(), |input| {
                input.border_color(color(tokens(cx).err))
            });
        let name = v_flex()
            .child(name)
            .children(wrong.map(|why| problem_line("index-name-problem", why, cx)));
        let command = self.command.clone().map(|command| {
            let made = matches!(self.read, Read::Index { .. });
            div()
                .when(!made, |this| this.opacity(0.45))
                .child(dialog::whole_commands("index-command", command, cx))
        });
        let fields = v_flex()
            .gap(px(10.))
            .child(ui::field::field(
                t!("indexes.keys"),
                self.keys_field(window, cx),
                cx,
            ))
            .child(ui::field::field(t!("indexes.name"), name, cx))
            .child(ui::field::field_24(
                t!("indexes.options"),
                self.options(window, cx),
                cx,
            ))
            .children(command);
        let refused = self.refused.clone();
        let refused = refused.map(|why| ui::message::plain("index-error", Tone::Err, why, cx));
        let looking = matches!(self.stage, Stage::Looking { .. }).then(|| {
            let text: SharedString = t!("indexes.looking").into();
            let line = ui::spinner::waiting(text.clone(), cx);
            line.id("index-looking").test_support().aria_label(text)
        });
        dialog::body()
            .min_h_0()
            .child(dialog::scrolling("index-form", &self.scroll, fields))
            .children(refused)
            .children(looking)
    }

    fn agree_body(&self, agree: &Agree, cx: &mut Context<Self>) -> Div {
        let plan = &agree.reviewed.plan;
        let expired = plan.expired().unwrap_or_default();
        let after = agree.reviewed.index.expires_after_seconds;
        let key = agree.reviewed.index.keys.first();
        let key = key.map(|key| key.path.clone()).unwrap_or_default();
        let all = self.ask.view.read(cx).documents_about();
        let these = match all.filter(|all| *all > expired) {
            Some(all) => t!(
                "indexes.expired_of",
                expired = count(expired as usize),
                all = about(all),
                name = self.name
            ),
            None => t!(
                "indexes.expired_all",
                documents = documents_said(expired),
                name = self.name
            ),
        };
        let age = match after.unwrap_or_default() {
            0 => t!("indexes.past_the_time", key = key),
            seconds => t!("indexes.older_than", age = index_age(seconds)),
        };
        let them = match expired {
            1 => t!("indexes.starts_to_delete_one"),
            _ => t!("indexes.starts_to_delete"),
        };
        let are = match expired {
            1 => t!("indexes.is"),
            _ => t!("indexes.are"),
        };
        let text: SharedString = format!("{these} {are} {age}. {them}").into();
        let command: SharedString = plan.command().to_owned().into();
        let label = t!("bulk.type_name", name = agree.name);
        let type_name = h_flex()
            .flex_none()
            .gap(px(10.))
            .child(dialog::marked("index-type-name", &label, cx))
            .child(
                ui::input::input(&agree.field, "index-agree", Size::Regular)
                    .font_family(theme::code_font(cx))
                    .flex_1(),
            );
        let refused = self.refused.clone();
        let refused = refused.map(|why| ui::message::plain("index-error", Tone::Err, why, cx));
        let command = dialog::whole_commands("index-command", command, cx);
        dialog::body()
            .min_h_0()
            .child(dialog::scrolling("index-agree-body", &self.scroll, command))
            .child(ui::message::plain("index-expired", Tone::Warn, text, cx))
            .child(type_name)
            .children(refused)
    }

    fn footer(&self, cx: &mut Context<Self>) -> Div {
        let button = |id, icon, label: std::borrow::Cow<'static, str>, look| {
            ui::button::button(id, icon, label, look, cx)
        };
        let copy = button(
            "index-copy",
            Some(IconName::Copy),
            t!("result.copy"),
            Look::Plain,
        )
        .on_click(cx.listener(|this, _, _, cx| this.copy(cx)));
        let cancel = button("index-cancel", None, t!("dialog.cancel"), Look::Plain)
            .on_click(cx.listener(|this, _, window, cx| this.dismiss(window, cx)));
        let footer = dialog::footer(cx)
            .child(ui::button::off(copy, self.shown_command().is_none()))
            .child(div().flex_1());
        if let Stage::Agree(agree) = &self.stage {
            let back = button("index-back", None, t!("bulk.back"), Look::Plain)
                .on_click(cx.listener(|this, _, window, cx| this.back(None, window, cx)));
            let label = t!("indexes.create_and_delete_button");
            let run = button("index-create", None, label, Look::Danger)
                .on_click(cx.listener(|this, _, window, cx| this.agree(window, cx)));
            return footer
                .child(back)
                .child(cancel)
                .child(ui::button::off(run, !agree.is_agreed(cx)));
        }
        let (ready, expires) = match &self.read {
            Read::Index { expires, .. } => (true, *expires),
            _ => (false, self.expires),
        };
        let label = match expires {
            true => t!("indexes.create"),
            false => t!("indexes.create_button"),
        };
        let looking = matches!(self.stage, Stage::Looking { .. });
        let create = button("index-create", None, label, Look::Primary)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        footer
            .child(cancel)
            .child(ui::button::off(create, !ready || looking))
    }
}

#[cfg(test)]
mod tests {
    use super::{NotANumber, Unit, seconds};

    #[test]
    fn a_time_is_a_whole_number_of_its_unit() {
        let of = |text, unit| match seconds(text, unit) {
            Ok(seconds) => seconds,
            Err(NotANumber) => Some(1_234_567),
        };
        assert_eq!(of("730", Unit::Days), Some(63_072_000));
        assert_eq!(of(" 1,000 ", Unit::Seconds), Some(1_000));
        assert_eq!(of("0", Unit::Hours), Some(0));
        assert_eq!(of("90", Unit::Minutes), Some(5_400));
        assert_eq!(of("", Unit::Days), None);
        assert_eq!(of("  ", Unit::Days), None);
        for wrong in ["-1", "1.5", "a week", "1e3", "\u{663}"] {
            assert_eq!(of(wrong, Unit::Days), Some(1_234_567), "{wrong}");
        }
        assert_eq!(of("99999999999999999999999", Unit::Seconds), Some(u64::MAX));
        assert_eq!(of("9999999999999999999", Unit::Days), Some(u64::MAX));
    }
}
