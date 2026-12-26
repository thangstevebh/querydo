//! Filter… of a collection: 300 wide under a column's header, a chip, or Add Condition. The
//! comparisons Qdrant can make on the key in a picker, then the values: one, two for `is between`,
//! a list with Add Value. Add Condition first takes the key: one of those known, or one typed,
//! `size.w`, whose type the user chooses. Values are checked against the key's kind before Apply.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use qd_core::{Condition, FilterOp, TextMatch, ValueKind};
use rust_i18n::t;

use crate::dialog::{self, Confirm, Dismiss};
use crate::filter_box::WIDTH;
use crate::point_filter::{self, Guess, Key, LeftOut, Op, Values};
use crate::theme::{HIT_LG, ICON_SM, TEXT, TEXT_SM, TEXT_XS, code_font, color, tokens};
use crate::ui::button::{Look, off, regular};
use crate::ui::menu::{Menu, MenuItem, MenuState};
use crate::ui::segmented::Segmented;
use crate::ui::{self, Size};

const PADDING: f32 = 10.;
/// The kinds a key typed in Add Condition can be compared as.
const KINDS: [ValueKind; 4] = [
    ValueKind::Text,
    ValueKind::Float,
    ValueKind::Datetime,
    ValueKind::Bool,
];

pub enum PointBoxEvent {
    /// The condition, and whether its key holds arrays.
    Apply(Condition, bool),
    /// Clear: the condition goes.
    Clear,
    Cancel,
    /// A press outside closed it.
    Dismissed,
}

/// A key Add Condition offers as it is typed: a column, or a key with an index.
#[derive(Clone, Debug)]
pub struct KnownKey {
    pub name: String,
    /// `datetime · index`
    pub detail: String,
    pub guess: Guess,
}

/// What every box of a collection needs from its tab.
#[derive(Clone)]
pub struct Setup {
    /// What Add Condition offers.
    pub keys: Vec<KnownKey>,
    /// How `contains` finds text on a key, from the server's version and the key's index.
    pub text_match: Rc<dyn Fn(&Key) -> TextMatch>,
    /// The server's product, for what it cannot do.
    pub database: SharedString,
}

/// What the box filters by.
enum Target {
    Key(Key),
    /// The kind is chosen in the box: the points loaded do not show it, or the key was typed.
    Choose {
        path: Vec<String>,
        array: bool,
        kind: ValueKind,
        typed: bool,
    },
    /// Add Condition before a key is chosen.
    None,
}

pub struct PointFilterBox {
    title: SharedString,
    type_name: SharedString,
    target: Target,
    /// Opened from a condition: Clear shows.
    had: bool,
    op: Op,
    /// Of `is between`, until the comparison is chosen from the menu.
    left_out: LeftOut,
    fields: Vec<Entity<InputState>>,
    /// The fields the focus left, or `Enter` was pressed in.
    checked: Vec<bool>,
    menu: Option<Entity<MenuState>>,
    /// Add Condition: the key typed, the keys it finds, the one the keys are on.
    key_field: Option<Entity<InputState>>,
    keys: Vec<KnownKey>,
    found: Vec<usize>,
    at: usize,
    listing: bool,
    text_match: Rc<dyn Fn(&Key) -> TextMatch>,
    database: SharedString,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PointBoxEvent> for PointFilterBox {}

impl PointFilterBox {
    /// Filter… of a column, or of a chip's condition.
    pub fn new(
        guess: Guess,
        type_name: SharedString,
        current: Option<&Condition>,
        setup: Setup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let Setup {
            keys,
            text_match,
            database,
        } = setup;
        let mut this = Self {
            title: SharedString::default(),
            type_name,
            target: Target::None,
            had: current.is_some(),
            op: Op::Equals,
            left_out: LeftOut::default(),
            fields: Vec::new(),
            checked: Vec::new(),
            menu: None,
            key_field: None,
            keys,
            found: Vec::new(),
            at: 0,
            listing: false,
            text_match,
            database,
            focus: cx.focus_handle(),
            _subscriptions: Vec::new(),
        };
        match guess {
            Guess::Add { prefix } => {
                this.title = t!("point_filter.add_condition").into();
                this.open_key_field(&prefix, window, cx);
            }
            guess => {
                let (op, values) = match (current, &guess) {
                    (Some(current), Guess::Known(key)) => point_filter::op_of(current, key.array),
                    (Some(current), Guess::Ask { array, .. }) => {
                        point_filter::op_of(current, *array)
                    }
                    _ => (Op::Equals, Vec::new()),
                };
                this.take_guess(guess, current, window, cx);
                if let Some(current) = current {
                    this.op = op;
                    if let FilterOp::Range(range) = &current.op {
                        this.left_out = LeftOut::of(range);
                    }
                }
                this.set_fields(&values, window, cx);
            }
        }
        this
    }

    /// Add Condition.
    pub fn add(setup: Setup, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new(
            Guess::Add {
                prefix: String::new(),
            },
            SharedString::default(),
            None,
            setup,
            window,
            cx,
        )
    }

    fn take_guess(
        &mut self,
        guess: Guess,
        current: Option<&Condition>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.target = match guess {
            Guess::Known(key) => {
                self.title = key.name().into();
                Target::Key(key)
            }
            Guess::Ask { path, array } => {
                self.title = path.join(".").into();
                let kind = current
                    .and_then(|current| match &current.key {
                        qd_core::FilterKey::Payload { kind, .. } => Some(*kind),
                        qd_core::FilterKey::Id => None,
                    })
                    .unwrap_or(ValueKind::Text);
                Target::Choose {
                    path,
                    array,
                    kind,
                    typed: false,
                }
            }
            Guess::Add { prefix } => {
                self.open_key_field(&prefix, window, cx);
                Target::None
            }
        };
        if let Some(key) = self.key() {
            self.op = Op::first(&key);
        }
    }

    fn open_key_field(&mut self, prefix: &str, window: &mut Window, cx: &mut Context<Self>) {
        let field = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("point_filter.key"))
                .default_value(prefix.to_owned())
        });
        self._subscriptions.push(cx.subscribe_in(
            &field,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.key_typed(cx),
                InputEvent::PressEnter { .. } => this.choose_found(window, cx),
                InputEvent::Blur | InputEvent::Focus => {}
            },
        ));
        self.key_field = Some(field);
        self.key_typed(cx);
    }

    /// The keys the text typed finds: those that start with it, then those that hold it.
    fn key_typed(&mut self, cx: &mut Context<Self>) {
        let typed = self.key_text(cx).to_lowercase();
        let mut first = Vec::new();
        let mut then = Vec::new();
        for (ix, key) in self.keys.iter().enumerate() {
            let name = key.name.to_lowercase();
            if name.starts_with(&typed) {
                first.push(ix);
            } else if name.contains(&typed) {
                then.push(ix);
            }
        }
        first.extend(then);
        self.found = first;
        self.at = 0;
        self.listing = true;
        if !matches!(self.target, Target::None) && self.key_field.is_some() {
            self.target = Target::None;
            self.title = t!("point_filter.add_condition").into();
        }
        cx.notify();
    }

    fn key_text(&self, cx: &App) -> String {
        self.key_field
            .as_ref()
            .map(|field| field.read(cx).value().trim().to_owned())
            .unwrap_or_default()
    }

    /// The rows of the list: the keys found, then Use … as a key.
    fn rows(&self, cx: &App) -> usize {
        self.found.len() + usize::from(!self.key_text(cx).is_empty())
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let rows = self.rows(cx);
        if !self.listing || rows == 0 {
            return;
        }
        self.at = (self.at as isize + by).clamp(0, rows as isize - 1) as usize;
        cx.notify();
    }

    fn choose_found(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.listing {
            self.apply(window, cx);
            return;
        }
        self.choose_row(self.at, window, cx);
    }

    fn choose_row(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.key_text(cx);
        let guess = match self.found.get(row) {
            Some(&ix) => self.keys[ix].guess.clone(),
            None if typed.is_empty() => return,
            None => {
                let known = self.keys.iter().find(|key| key.name == typed);
                match known {
                    Some(key) => key.guess.clone(),
                    None => {
                        let path = point_filter::path_of(&typed);
                        self.title = typed.clone().into();
                        self.target = Target::Choose {
                            path,
                            array: false,
                            kind: ValueKind::Text,
                            typed: true,
                        };
                        self.op = Op::Equals;
                        self.listing = false;
                        self.set_fields(&[], window, cx);
                        self.focus(window, cx);
                        return;
                    }
                }
            }
        };
        let name = match &guess {
            Guess::Known(key) => key.name(),
            Guess::Ask { path, .. } => path.join("."),
            Guess::Add { prefix } => prefix.clone(),
        };
        if let Guess::Add { prefix } = &guess {
            if let Some(field) = &self.key_field {
                let prefix = prefix.clone();
                field.update(cx, |field, cx| field.set_value(prefix, window, cx));
            }
            return;
        }
        if let Some(field) = &self.key_field {
            field.update(cx, |field, cx| field.set_value(name, window, cx));
        }
        self.listing = false;
        self.take_guess(guess, None, window, cx);
        self.set_fields(&[], window, cx);
        self.focus(window, cx);
    }

    /// The key and kind the condition is about, once known.
    fn key(&self) -> Option<Key> {
        match &self.target {
            Target::Key(key) => Some(key.clone()),
            Target::Choose {
                path, array, kind, ..
            } => Some(Key::payload(path.clone(), *kind, *array)),
            Target::None => None,
        }
    }

    /// The value fields for the comparison, with `values` in them.
    fn set_fields(&mut self, values: &[String], window: &mut Window, cx: &mut Context<Self>) {
        let wanted = match self.op.values() {
            Values::None => 0,
            Values::One => 1,
            Values::Two => 2,
            Values::Many => values.len().max(1),
        };
        while self.fields.len() < wanted {
            self.push_field(window, cx);
        }
        self.fields.truncate(wanted);
        for (ix, field) in self.fields.iter().enumerate() {
            if let Some(value) = values.get(ix) {
                let value = value.clone();
                field.update(cx, |field, cx| field.set_value(value, window, cx));
            }
        }
        self.checked = vec![false; self.fields.len()];
        cx.notify();
    }

    fn push_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.fields.len();
        let field = cx.new(|cx| InputState::new(window, cx));
        self._subscriptions.push(cx.subscribe_in(
            &field,
            window,
            move |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => {
                    if let Some(checked) = this.checked.get_mut(ix) {
                        *checked = true;
                    }
                    this.apply(window, cx);
                }
                InputEvent::Blur => {
                    if let Some(checked) = this.checked.get_mut(ix) {
                        *checked = true;
                    }
                    cx.notify();
                }
                InputEvent::Focus => {}
            },
        ));
        self.fields.push(field);
        self.checked.push(false);
    }

    fn add_value(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.push_field(window, cx);
        if let Some(field) = self.fields.last() {
            field.update(cx, |field, cx| field.focus(window, cx));
        }
        cx.notify();
    }

    /// The keys go to the key field while there is no key, else to the first value.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        if let (Target::None, Some(field)) = (&self.target, &self.key_field) {
            field.update(cx, |field, cx| field.focus(window, cx));
            return;
        }
        match self.fields.first() {
            Some(field) => field.update(cx, |field, cx| field.focus(window, cx)),
            None => window.focus(&self.focus, cx),
        }
    }

    pub fn op(&self) -> Op {
        self.op
    }

    fn texts(&self, cx: &App) -> Vec<String> {
        let texts: Vec<String> = self
            .fields
            .iter()
            .map(|field| field.read(cx).value().to_string())
            .collect();
        if self.op.values() != Values::Many {
            return texts;
        }
        // An empty field of a list is one more not filled in, not a value.
        let filled: Vec<String> = texts
            .iter()
            .filter(|text| !text.trim().is_empty())
            .cloned()
            .collect();
        if filled.is_empty() { texts } else { filled }
    }

    /// The condition of the fields, or why there is none.
    pub fn condition(&self, cx: &App) -> Result<(Condition, bool), point_filter::Problem> {
        let none = point_filter::Problem {
            field: 0,
            text: None,
        };
        let key = self.key().ok_or(none.clone())?;
        if let qd_core::FilterKey::Payload { path, .. } = &key.key
            && !point_filter::can_filter(path)
        {
            return Err(none);
        }
        let texts = self.texts(cx);
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        point_filter::condition(&key, self.op, &texts, self.left_out)
            .map(|condition| (condition, key.array))
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.condition(cx) {
            Ok((condition, array)) => cx.emit(PointBoxEvent::Apply(condition, array)),
            Err(_) => {
                self.checked = vec![true; self.fields.len()];
                self.focus(window, cx);
                cx.notify();
            }
        }
    }

    fn press_outside(&mut self, cx: &mut Context<Self>) {
        if self.menu.is_none() {
            cx.emit(PointBoxEvent::Dismissed);
        }
    }

    fn toggle_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_some() {
            self.close_menu(window, cx);
            return;
        }
        let Some(key) = self.key() else {
            return;
        };
        let ops = Op::of(&key);
        let checked = ops.iter().position(|op| *op == self.op);
        self.menu = Some(ui::menu::open(ops.len(), checked, window, cx));
        cx.notify();
    }

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu.take() {
            ui::menu::restore_focus(&menu, window, cx);
            cx.notify();
        }
    }

    fn choose_op(&mut self, op: Op, window: &mut Window, cx: &mut Context<Self>) {
        self.op = op;
        self.left_out = LeftOut::default();
        let kept = self.texts(cx);
        self.set_fields(&kept, window, cx);
        self.focus(window, cx);
    }

    fn choose_kind(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Target::Choose { kind, .. } = &mut self.target {
            *kind = KINDS[ix];
        }
        if let Some(key) = self.key()
            && !Op::of(&key).contains(&self.op)
        {
            self.op = Op::first(&key);
        }
        let kept = self.texts(cx);
        self.set_fields(&kept, window, cx);
    }

    fn render_menu(&self, menu: &Entity<MenuState>, key: &Key, cx: &mut Context<Self>) -> Menu {
        let close = ui::listen(cx, |this: &mut Self, window, cx| {
            this.close_menu(window, cx)
        });
        let text = (self.text_match)(key);
        let items = Op::of(key).iter().enumerate().map(|(ix, &op)| {
            MenuItem::new(("point-filter-op-item", ix), op.name(text))
                .checked(op == self.op)
                .rule_before(op.after_rule(key))
                .on_choose(ui::listen(cx, move |this: &mut Self, window, cx| {
                    this.close_menu(window, cx);
                    this.choose_op(op, window, cx)
                }))
        });
        Menu::new(
            "point-filter-op-menu",
            menu,
            WIDTH - 2. * PADDING - 2.,
            close,
        )
        .items(items)
    }

    /// What is wrong with a value, once its field was left or `Enter` pressed; a key Qdrant
    /// cannot filter by, at once.
    fn problem(&self, cx: &App) -> Option<SharedString> {
        if let Some(key) = self.key()
            && let qd_core::FilterKey::Payload { path, .. } = &key.key
            && !point_filter::can_filter(path)
        {
            return Some(t!("point_filter.quote", database = self.database).into());
        }
        if matches!(self.target, Target::None) {
            let typed = self.key_text(cx);
            if !point_filter::can_filter(&point_filter::path_of(&typed)) {
                return Some(t!("point_filter.quote", database = self.database).into());
            }
            return None;
        }
        let problem = self.condition(cx).err()?;
        let text = problem.text?;
        self.checked
            .get(problem.field)
            .copied()
            .unwrap_or(true)
            .then(|| text.into())
    }

    fn note(&self, cx: &App) -> Option<SharedString> {
        let key = self.key()?;
        let first = self
            .fields
            .first()
            .map(|field| field.read(cx).value().to_string())
            .unwrap_or_default();
        let text = (self.text_match)(&key);
        point_filter::note(&key, self.op, self.left_out, text, &first).map(Into::into)
    }

    fn key_list(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.listing || self.key_field.is_none() {
            return None;
        }
        let tokens = tokens(cx);
        let typed = self.key_text(cx);
        let mut list = v_flex()
            .id("point-filter-keys")
            .test_support()
            .w_full()
            .py(px(4.))
            .bg(color(tokens.bg))
            .border_1()
            .border_color(color(tokens.edge));
        let row = |id: ElementId, on: bool| {
            h_flex()
                .id(id)
                .test_support()
                .h(px(28.))
                .px(px(8.))
                .gap(px(8.))
                .cursor_pointer()
                .when(on, |row| row.bg(color(tokens.sel)))
                .hover(|row| row.bg(color(tokens.hover)))
        };
        for (row_ix, &ix) in self.found.iter().enumerate().take(12) {
            let key = &self.keys[ix];
            let label: SharedString = key.name.clone().into();
            list = list.child(
                row(("point-filter-key", row_ix).into(), self.at == row_ix)
                    .aria_label(label.clone())
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .child(
                        div()
                            .flex_none()
                            .font_family(code_font(cx))
                            .text_size(px(TEXT_XS))
                            .text_color(color(tokens.fg2))
                            .child(key.detail.clone()),
                    )
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.choose_row(row_ix, window, cx)),
                    ),
            );
        }
        if !typed.is_empty() {
            let use_ix = self.found.len();
            let label: SharedString = t!("point_filter.use_key", key = typed).into();
            if use_ix > 0 {
                list = list.child(div().my(px(4.)).h(px(1.)).bg(color(tokens.line)));
            }
            list = list.child(
                row("point-filter-use-key".into(), self.at == use_ix)
                    .aria_label(label.clone())
                    .child(label)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.choose_row(use_ix, window, cx)),
                    ),
            );
        }
        (self.rows(cx) > 0).then(|| list.into_any_element())
    }

    fn field(&self, ix: usize) -> AnyElement {
        let id = SharedString::from(format!("point-filter-value-{ix}"));
        ui::input::input(&self.fields[ix], id, Size::Regular)
            .w_full()
            .into_any_element()
    }
}

/// Under a header, a chip, or Add Condition, as a menu is under its picker.
pub fn under(view: impl IntoElement) -> Div {
    crate::filter_box::under(view)
}

impl Render for PointFilterBox {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = tokens(cx);
        let key = self.key();
        let condition = self.condition(cx);
        let menu = self.menu.clone();
        let adding = self.key_field.is_some();
        let head_icon = if adding {
            IconName::Plus
        } else {
            IconName::Funnel
        };
        let mut body = v_flex().gap(px(8.)).p(px(PADDING));
        if let Some(field) = &self.key_field {
            body = body.child(
                ui::input::input(field, "point-filter-key-input", Size::Regular)
                    .w_full()
                    .into_any_element(),
            );
            if let Some(list) = self.key_list(cx) {
                body = body.child(list);
            }
        }
        if let Target::Choose {
            kind, typed, path, ..
        } = &self.target
        {
            let selected = KINDS.iter().position(|one| one == kind).unwrap_or(0);
            body = body.child(
                Segmented::new(
                    "point-filter-kind",
                    selected,
                    tokens.bg,
                    ui::listen_with(cx, |this: &mut Self, ix: usize, window, cx| {
                        this.choose_kind(ix, window, cx)
                    }),
                )
                .choice("point-filter-kind-text", t!("point_filter.kind_text"))
                .choice("point-filter-kind-number", t!("point_filter.kind_number"))
                .choice("point-filter-kind-date", t!("point_filter.kind_date"))
                .choice("point-filter-kind-bool", t!("point_filter.kind_bool")),
            );
            let name = path.join(".");
            let why: SharedString = if *typed {
                t!("point_filter.not_a_column", key = name).into()
            } else {
                t!("point_filter.kind_unknown", key = name).into()
            };
            body = body.child(
                div()
                    .id("point-filter-kind-note")
                    .test_support()
                    .aria_label(why.clone())
                    .text_size(px(TEXT_SM))
                    .text_color(color(tokens.fg2))
                    .child(why),
            );
        }
        if let Some(key) = &key {
            let op_name: SharedString = self.op.name((self.text_match)(key)).into();
            let picker = div()
                .relative()
                .w_full()
                .child(
                    ui::picker::picker(
                        "point-filter-op",
                        Size::Regular,
                        menu.is_some(),
                        tokens.bg,
                        ui::listen(cx, |this: &mut Self, window, cx| {
                            this.toggle_menu(window, cx)
                        }),
                        cx,
                    )
                    .w_full()
                    .accessibility_label(t!("filter.op"))
                    .child(ui::picker::value(op_name))
                    .child(ui::picker::chevron(cx)),
                )
                .when_some(menu, |this, menu| {
                    this.child(ui::menu::below(self.render_menu(&menu, key, cx), false))
                });
            body = body.child(picker);
            let and = || {
                div()
                    .flex_none()
                    .text_size(px(TEXT_SM))
                    .text_color(color(tokens.fg2))
                    .child(t!("filter.and").to_string())
            };
            match self.op.values() {
                Values::None => {}
                Values::One => body = body.child(self.field(0)),
                Values::Two => body = body.child(self.field(0)).child(and()).child(self.field(1)),
                Values::Many => {
                    for ix in 0..self.fields.len() {
                        body = body.child(self.field(ix));
                    }
                    body = body.child(
                        div().child(
                            ui::button::small(
                                "point-filter-add-value",
                                t!("point_filter.add_value"),
                            )
                            .ghost()
                            .icon(Icon::new(IconName::Plus).size(px(ICON_SM)))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add_value(window, cx)),
                            ),
                        ),
                    );
                }
            }
        }
        if let Some(text) = self.problem(cx) {
            body = body.child(
                div()
                    .id("point-filter-problem")
                    .test_support()
                    .aria_label(text.clone())
                    .text_size(px(TEXT_SM))
                    .text_color(color(tokens.err))
                    .child(text),
            );
        }
        if let Some(text) = self.note(cx) {
            body = body.child(
                div()
                    .id("point-filter-note")
                    .test_support()
                    .aria_label(text.clone())
                    .text_size(px(TEXT_SM))
                    .text_color(color(tokens.fg2))
                    .child(text),
            );
        }
        let behind = tokens.panel;
        let clear: SharedString = t!("filter.clear").into();
        let clear = self.had.then(|| {
            Button::new("point-filter-clear")
                .ghost()
                .with_size(px(HIT_LG))
                .h(px(HIT_LG))
                .px(px(10.))
                .text_size(px(TEXT))
                .accessibility_label(clear.clone())
                .child(clear)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(PointBoxEvent::Clear)))
        });
        v_flex()
            .id("point-filter-box")
            .test_support()
            .key_context(dialog::CONTEXT)
            .track_focus(&self.focus)
            .occlude()
            .w(px(WIDTH))
            .bg(color(tokens.bg))
            .border_1()
            .border_color(color(tokens.edge))
            .font_family(cx.theme().font_family.clone())
            .font_weight(FontWeight::NORMAL)
            .text_size(px(TEXT))
            .text_color(color(tokens.fg))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.choose_found(window, cx)))
            .on_action(cx.listener(|_, _: &Dismiss, _, cx| cx.emit(PointBoxEvent::Cancel)))
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                if this.listing {
                    this.step(-1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                if this.listing {
                    this.step(1, cx);
                    cx.stop_propagation();
                }
            }))
            .on_mouse_down_out(
                cx.listener(|this, _: &MouseDownEvent, _, cx| this.press_outside(cx)),
            )
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                h_flex()
                    .id("point-filter-head")
                    .h(px(32.))
                    .px(px(PADDING))
                    .gap(px(8.))
                    .bg(color(tokens.panel))
                    .border_b_1()
                    .border_color(color(tokens.line))
                    .child(
                        Icon::new(head_icon)
                            .size(px(ICON_SM))
                            .flex_none()
                            .text_color(color(tokens.fg2)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.title.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(code_font(cx))
                            .text_size(px(TEXT_XS))
                            .text_color(color(tokens.fg2))
                            .child(self.type_name.clone()),
                    ),
            )
            .child(body)
            .child(
                h_flex()
                    .gap(px(6.))
                    .px(px(PADDING))
                    .py(px(8.))
                    .bg(color(behind))
                    .border_t_1()
                    .border_color(color(tokens.line))
                    .children(clear)
                    .child(div().flex_1())
                    .child(
                        regular(
                            "point-filter-cancel",
                            None,
                            t!("filter.cancel"),
                            Look::Plain,
                            behind,
                            cx,
                        )
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PointBoxEvent::Cancel))),
                    )
                    .child(
                        off(
                            regular(
                                "point-filter-apply",
                                None,
                                t!("filter.apply"),
                                Look::Primary,
                                behind,
                                cx,
                            ),
                            condition.is_err(),
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                    ),
            )
    }
}
