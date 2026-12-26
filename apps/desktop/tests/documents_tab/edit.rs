//! Editing cells of documents: what a cell takes, the kind beside it, and the document that comes
//! of it, before anything is sent.

use std::collections::VecDeque;
use std::sync::Mutex;

use qd_core::ConnectionConfig;
use qd_store::{AddOptions, Environment, Prompt};

use super::columns::{add, open_branch, panel_of, place_of};
use super::filter::{said, to_front};
use super::*;

/// The columns of `orders` in the grid, after the row numbers.
pub const ID: usize = 1;
pub const STATUS: usize = 2;
pub const TOTAL: usize = 3;
pub const NUMBER: usize = 4;
pub const COUPON: usize = 5;
pub const ADDRESS: usize = 6;
pub const ITEMS: usize = 7;

struct Shelf {
    orders: Vec<Document>,
    /// As they were when the transaction under way began.
    before: Option<Vec<Document>>,
    /// Answers in the place of the next command of the name, which does nothing then.
    instead: VecDeque<(&'static str, Reply)>,
    /// The server is gone from the first command of this name on, and whether it did that one.
    dies_at: Option<(&'static str, bool)>,
    dead: bool,
}

/// A server whose `shop.orders` can be written to.
pub struct Books {
    pub fake: Fake,
    shelf: Arc<Mutex<Shelf>>,
}

fn decimal(text: &str) -> Bson {
    Bson::Decimal128(text.parse().unwrap())
}

fn three_orders() -> Vec<Document> {
    let item = |sku: &str, quantity: i32| doc! { "sku": sku, "quantity": quantity };
    vec![
        doc! {
            "_id": 1, "status": "paid", "total": decimal("84.19"), "number": 1, "coupon": "WELCOME",
            "address": { "city": "Hue", "zip": 7 }, "items": [item("S1", 2), item("S2", 1)],
        },
        doc! {
            "_id": 2, "status": "sent", "total": decimal("163.38"), "number": 2,
            "coupon": Bson::Null, "address": { "city": "Turin", "zip": 8 }, "items": [],
        },
        doc! { "_id": 3, "status": "open", "total": decimal("242.57"), "number": 3 },
    ]
}

/// The value at a path, `address.city` or `items.0.sku`.
fn at<'a>(document: &'a Document, path: &str) -> Option<&'a Bson> {
    let mut steps = path.split('.');
    let first = document.get(steps.next()?)?;
    steps.try_fold(first, |value, step| match value {
        Bson::Document(inside) => inside.get(step),
        Bson::Array(items) => items.get(step.parse::<usize>().ok()?),
        _ => None,
    })
}

fn matches(document: &Document, filter: &Document) -> bool {
    filter.iter().all(|(key, wanted)| {
        if key == "$and" {
            let all = wanted.as_array().unwrap().iter();
            let mut all = all.map(|filter| filter.as_document().unwrap());
            return all.all(|filter| matches(document, filter));
        }
        let found = at(document, key);
        let asked = wanted.as_document().and_then(|asked| asked.iter().next());
        match asked {
            Some((operator, value)) if operator == "$in" => {
                let any = value.as_array().unwrap();
                found.is_some_and(|found| any.contains(found))
            }
            Some((operator, value)) if operator == "$exists" => {
                found.is_some() == value.as_bool().unwrap()
            }
            Some((operator, value)) if operator == "$type" => {
                let null = found == Some(&Bson::Null);
                assert_eq!(value.as_str(), Some("null"));
                null
            }
            _ => found == Some(wanted),
        }
    })
}

fn put(document: &mut Document, path: &str, to: Option<&Bson>) {
    let (key, rest) = match path.split_once('.') {
        Some((key, rest)) => (key, Some(rest)),
        None => (path, None),
    };
    match (rest, to) {
        (Some(rest), _) => match document.get_mut(key).unwrap() {
            Bson::Array(items) => {
                let (item, rest) = rest.split_once('.').unwrap_or((rest, ""));
                let item = &mut items[item.parse::<usize>().unwrap()];
                match (item, to) {
                    (Bson::Document(item), _) if !rest.is_empty() => put(item, rest, to),
                    (item, to) => *item = to.unwrap().clone(),
                }
            }
            inside => put(inside.as_document_mut().unwrap(), rest, to),
        },
        (None, Some(to)) => {
            document.insert(key, to.clone());
        }
        (None, None) => {
            document.remove(key);
        }
    }
}

impl Shelf {
    fn answer(&mut self, seen: &Seen) -> Option<Reply> {
        let command = &seen.command;
        if let Some((_, done)) = self.dies_at.take_if(|(name, _)| *name == seen.name()) {
            if done {
                self.answer(seen);
            }
            self.dead = true;
        }
        if self.dead {
            return Some(Reply::Close);
        }
        let instead = self
            .instead
            .iter()
            .position(|(name, _)| *name == seen.name());
        if let Some(at) = instead.filter(|_| seen.connection > 0) {
            return self.instead.remove(at).map(|(_, reply)| reply);
        }
        if command.get_bool("startTransaction").unwrap_or_default() {
            self.before = Some(self.orders.clone());
        }
        let ok = || Some(doc! { "ok": 1.0 }.into());
        match seen.name() {
            "find" if command.get_str("find").unwrap() == "orders" => {
                let filter = command.get_document("filter").cloned().unwrap_or_default();
                let found = self.orders.iter().filter(|it| matches(it, &filter));
                let mut found: Vec<Document> = found.cloned().collect();
                let sort = command.get_document("sort").ok();
                if sort.is_some_and(|sort| sort.values().next() == Some(&Bson::Int32(-1))) {
                    found.reverse();
                }
                Some(list("shop.orders", found))
            }
            "update" => {
                let update = command.get_array("updates").unwrap()[0].as_document();
                let update = update.unwrap();
                let filter = update.get_document("q").unwrap();
                let mut changed = 0;
                if let Some(order) = self.orders.iter_mut().find(|it| matches(it, filter)) {
                    changed = 1;
                    let change = update.get_document("u").unwrap();
                    for (key, to) in change.get_document("$set").into_iter().flatten() {
                        put(order, key, Some(to));
                    }
                    for (key, _) in change.get_document("$unset").into_iter().flatten() {
                        put(order, key, None);
                    }
                }
                Some(doc! { "n": changed, "nModified": changed, "ok": 1.0 }.into())
            }
            "insert" => {
                let new = command.get_array("documents").unwrap()[0].as_document();
                self.orders.push(new.unwrap().clone());
                Some(doc! { "n": 1, "ok": 1.0 }.into())
            }
            "delete" => {
                let before = self.orders.len();
                for delete in command.get_array("deletes").unwrap() {
                    let delete = delete.as_document().unwrap();
                    assert_eq!(delete.get("limit"), Some(&Bson::Int32(1)));
                    let filter = delete.get_document("q").unwrap();
                    self.orders.retain(|it| !matches(it, filter));
                }
                Some(doc! { "n": (before - self.orders.len()) as i32, "ok": 1.0 }.into())
            }
            "commitTransaction" => {
                self.before = None;
                ok()
            }
            "abortTransaction" => match self.before.take() {
                Some(before) => {
                    self.orders = before;
                    ok()
                }
                None => Some(refused(
                    256,
                    "TransactionCommitted",
                    "Transaction 1 has been committed.",
                )),
            },
            "endSessions" => ok(),
            _ => None,
        }
    }
}

impl Books {
    /// A replica set, whose transactions hold a save together.
    pub fn open() -> Self {
        let mut shop = Shop::new(3).of_process(1);
        shop.hello.insert("setName", "rs0");
        Self::on(shop)
    }

    /// A server on its own, without transactions.
    pub fn alone() -> Self {
        Self::on(Shop::new(3).of_process(1))
    }

    fn on(mut shop: Shop) -> Self {
        let shelf = Arc::new(Mutex::new(Shelf {
            orders: three_orders(),
            before: None,
            instead: VecDeque::new(),
            dies_at: None,
            dead: false,
        }));
        let answers = shelf.clone();
        let mut runs = true;
        let fake = SERVERS.block_on(serve(move |seen: &Seen| {
            if fake::is_look(&seen.command) && !std::mem::take(&mut runs) {
                return list("admin.$cmd.aggregate", Vec::new());
            }
            if let Some(answer) = answers.lock().unwrap().answer(seen) {
                return answer;
            }
            match seen.name() {
                "listCollections" => {
                    let table = |name: &str, kind: &str, options: Document| doc! { "name": name, "type": kind, "options": options };
                    let days = doc! { "timeseries": { "timeField": "at" } };
                    let mut found = vec![
                        table("orders", "collection", doc! {}),
                        table("paid", "view", doc! { "viewOn": "orders", "pipeline": [] }),
                        table("days", "timeseries", days),
                    ];
                    let filter = seen.command.get_document("filter");
                    let name = filter.and_then(|filter| filter.get_str("name"));
                    if let Ok(name) = name {
                        found.retain(|it| it.get_str("name").unwrap() == name);
                    }
                    list("shop.$cmd.listCollections", found)
                }
                _ => shop.answer(seen),
            }
        }));
        Self { fake, shelf }
    }

    /// The next command `name` for a tab gets `reply`, and does nothing.
    pub fn instead(&self, name: &'static str, reply: Reply) {
        self.shelf.lock().unwrap().instead.push_back((name, reply));
    }

    pub fn order(&self, id: i32) -> Option<Document> {
        let shelf = self.shelf.lock().unwrap();
        let mut orders = shelf.orders.iter();
        orders.find(|it| it.get("_id") == Some(&id.into())).cloned()
    }

    pub fn orders(&self) -> Vec<Document> {
        self.shelf.lock().unwrap().orders.clone()
    }

    /// The server has these orders and no others.
    pub fn holds(&self, orders: Vec<Document>) {
        self.shelf.lock().unwrap().orders = orders;
    }

    pub fn dies_at(&self, name: &'static str, done: bool) {
        self.shelf.lock().unwrap().dies_at = Some((name, done));
    }

    pub fn comes_back(&self) {
        self.shelf.lock().unwrap().dead = false;
    }

    /// Another program changes an order.
    pub fn change(&self, id: i32, path: &str, to: Option<Bson>) {
        let mut shelf = self.shelf.lock().unwrap();
        let mut orders = shelf.orders.iter_mut();
        let order = orders.find(|it| it.get("_id") == Some(&id.into()));
        put(order.unwrap(), path, to.as_ref());
    }

    /// Another program deletes an order.
    pub fn delete(&self, id: i32) {
        let mut shelf = self.shelf.lock().unwrap();
        shelf.orders.retain(|it| it.get("_id") != Some(&id.into()));
    }

    /// The commands of the tab that write, and those around them.
    pub fn writes(&self) -> Vec<String> {
        let seen = self.fake.seen();
        let names = seen.iter().map(|seen| seen.name().to_owned());
        names
            .filter(|name| {
                matches!(
                    &name[..],
                    "update" | "insert" | "delete" | "commitTransaction" | "abortTransaction"
                )
            })
            .collect()
    }

    pub fn finds(&self) -> usize {
        let seen = self.fake.seen();
        seen.iter().filter(|seen| seen.name() == "find").count()
    }
}

pub struct Setup {
    pub read_only: bool,
    pub environment: Option<Environment>,
}

pub const WRITABLE: Setup = Setup {
    read_only: false,
    environment: None,
};

/// The tab of `orders` over a connection as `setup` says, in front.
pub async fn orders_as(
    cx: &mut TestAppContext,
    books: &Books,
    setup: Setup,
    name: &str,
) -> (AnyWindowHandle, Saved) {
    let (window, saved) = opened(cx, books, setup, name).await;
    settle(cx, window, "the documents", |window, _| {
        shows(window, "result-rows")
    })
    .await;
    // The keys of the grid go to a window in front.
    to_front(cx, window).await;
    (window, saved)
}

/// The same while it reads.
pub async fn opened(
    cx: &mut TestAppContext,
    books: &Books,
    setup: Setup,
    name: &str,
) -> (AnyWindowHandle, Saved) {
    let saved = store(&[]);
    let environment = setup.environment.map(|environment| environment.id);
    let url = format!("{}/shop", books.fake.url());
    let (config, _) = ConnectionConfig::from_url(&url).unwrap();
    let options = AddOptions {
        environment,
        read_only: setup.read_only,
        ..AddOptions::default()
    };
    saved
        .store
        .add("shop-dev", &config, options, None, Prompt::Never)
        .unwrap();
    let window = open(cx, &saved);
    open_tree(cx, window).await;
    open_shop(cx, window, name);
    (window, saved)
}

pub async fn orders(cx: &mut TestAppContext, books: &Books) -> (AnyWindowHandle, Saved) {
    orders_as(cx, books, WRITABLE, "orders").await
}

/// A double-click, which opens the editor of a cell that can be edited.
pub fn open_cell(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, col: usize) {
    act(cx, window, |window, cx| {
        window.click(cell(row, col), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, cx| {
        window.double_click(cell(row, col), cx);
        window.render_frame(cx);
    });
    frame(cx, window);
}

pub fn frame(cx: &mut TestAppContext, window: AnyWindowHandle) {
    act(cx, window, |window, cx| window.render_frame(cx));
}

/// `text` in the place of what the editor holds.
pub fn retype(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    press(cx, window, "cmd-a");
    act(cx, window, |window, cx| {
        window.input(text, cx);
        window.render_frame(cx);
    });
}

/// Types `text` in a cell and keeps it.
pub fn type_in(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    (row, col): (usize, usize),
    text: &str,
) {
    open_cell(cx, window, row, col);
    retype(cx, window, text);
    press(cx, window, "enter");
    frame(cx, window);
}

pub fn text_at(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize, col: usize) -> String {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        cell_text(window, row, col)
    })
    .unwrap()
}

pub fn choose(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    (row, col): (usize, usize),
    item: &'static str,
) {
    act(cx, window, |window, cx| {
        window.right_click(cell(row, col), cx);
        window.render_frame(cx);
    });
    click(cx, window, item);
    frame(cx, window);
}

/// Which items of the cell's menu are off.
fn off(cx: &mut TestAppContext, window: AnyWindowHandle, (row, col): (usize, usize)) -> [bool; 4] {
    act(cx, window, |window, cx| {
        window.right_click(cell(row, col), cx);
        window.render_frame(cx);
    });
    let off = cx
        .update_window(window, |_, window, _| {
            let items = [
                "menu-edit-cell",
                "menu-set-null",
                "menu-remove-key",
                "menu-revert",
            ];
            items.map(|item| window.find(item).disabled() == Some(true))
        })
        .unwrap();
    press(cx, window, "escape");
    off
}

#[gpui_kit::test]
async fn a_typed_value_keeps_the_kind_of_the_one_before(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "cursor-position"), "shop.orders");
        assert_eq!(label(window, "edit-state"), "shop.orders · editable");
        assert!(!shows(window, "edit-bar"));
    });
    open_cell(cx, window, 0, TOTAL);
    assert_eq!(said(cx, window, "cell-kind").unwrap(), "Type: decimal");
    retype(cx, window, "150");
    press(cx, window, "enter");
    assert_eq!(text_at(cx, window, 0, TOTAL), "150");
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");
    act(cx, window, |window, _| {
        assert_eq!(unsaved_dot(window), 1, "the dot of the tab");
    });

    // Two cells of one document are one document.
    type_in(cx, window, (0, STATUS), "sent");
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");
    type_in(cx, window, (2, NUMBER), "30");
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "2 documents changed");

    // What was there typed again is no edit.
    type_in(cx, window, (2, NUMBER), "3");
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");

    assert_eq!(
        books.writes(),
        [""; 0],
        "nothing is sent before the preview"
    );
    click(cx, window, "discard-edits");
    frame(cx, window);
    assert_eq!(text_at(cx, window, 0, TOTAL), "84.19");
    assert_eq!(text_at(cx, window, 0, STATUS), "paid");
    act(cx, window, |window, _| {
        assert!(!shows(window, "edit-bar"));
        assert_eq!(unsaved_dot(window), 0);
    });
}

fn unsaved_dot(window: &Window) -> usize {
    let dots = (0usize..3).filter(|ix| window.try_find(("edits", *ix)).is_some());
    dots.count()
}

#[gpui_kit::test]
async fn a_text_that_is_no_value_of_the_kind_stays_in_the_editor(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    open_cell(cx, window, 0, NUMBER);
    assert_eq!(said(cx, window, "cell-kind").unwrap(), "Type: int");
    retype(cx, window, "3000000000");
    assert_eq!(said(cx, window, "cell-problem"), None, "not while typing");
    press(cx, window, "enter");
    let problem = said(cx, window, "cell-problem").expect("why it can't be kept");
    assert!(problem.starts_with("3000000000 "), "{problem}");
    act(cx, window, |window, _| {
        let lines = window.find("cell-problem").bounds().size.height / px(12. * 1.45);
        assert!(lines > 2., "the reason is cut after its first line");
    });
    assert!(said(cx, window, "cell-editor").is_some());
    // The text would be lost with the documents.
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");

    // Another kind, by the keys: the problem follows it.
    press(cx, window, "alt-down");
    frame(cx, window);
    let kinds = cx
        .update_window(window, |_, window, _| {
            let kinds = (0usize..).map_while(|ix| window.try_find(("kind", ix)));
            let kinds = kinds.map(|kind| kind.label().unwrap_or_default().to_owned());
            kinds.collect::<Vec<_>>()
        })
        .unwrap();
    assert_eq!(kinds.len(), 9, "{kinds:?}");
    assert!(kinds[2].starts_with("long"), "{kinds:?}");
    act(cx, window, |window, cx| {
        window.click(("kind", 2usize), cx);
        window.render_frame(cx);
    });
    frame(cx, window);
    assert_eq!(said(cx, window, "cell-kind").unwrap(), "Type: long");
    assert_eq!(said(cx, window, "cell-problem"), None);
    press(cx, window, "enter");
    frame(cx, window);
    assert_eq!(said(cx, window, "cell-editor"), None);
    assert_eq!(text_at(cx, window, 0, NUMBER), "3000000000");

    // Escape leaves the cell as it was, whatever was typed.
    open_cell(cx, window, 1, NUMBER);
    retype(cx, window, "two");
    press(cx, window, "enter");
    assert!(said(cx, window, "cell-problem").is_some());
    press(cx, window, "escape");
    frame(cx, window);
    assert_eq!(said(cx, window, "cell-editor"), None);
    assert_eq!(text_at(cx, window, 1, NUMBER), "2");
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");
}

/// The kind stands beside the text, and a column as narrow as its numbers has no room for both.
#[gpui_kit::test]
async fn a_narrow_cell_gets_room_to_type(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    for col in [STATUS, TOTAL, NUMBER, COUPON] {
        open_cell(cx, window, 0, col);
        act(cx, window, |window, _| {
            let editor = window.find("cell-editor").bounds();
            let (kind, below) = (window.find("cell-kind"), window.find(cell(1, col)));
            let text = kind.bounds().left() - editor.left();
            assert!(text >= px(90.), "{text} for the text of column {col}");
            assert!((editor.left() - below.bounds().left()).abs() < px(2.));
            assert_eq!(editor.size.height, below.bounds().size.height);
            assert!(editor.right() <= window.viewport_size().width);
        });
        press(cx, window, "escape");
        frame(cx, window);
    }
    // A click on the part that lies over the next cell is one on the editor.
    open_cell(cx, window, 0, NUMBER);
    click(cx, window, "cell-kind");
    frame(cx, window);
    assert!(said(cx, window, "cell-kinds").is_some());
    act(cx, window, |window, cx| {
        window.click(("kind", 2usize), cx);
        window.render_frame(cx);
    });
    frame(cx, window);
    assert_eq!(said(cx, window, "cell-kind").unwrap(), "Type: long");
}

/// Changing the kind alone is an edit too: `1` as an int and `1` as a long look the same.
#[gpui_kit::test]
async fn another_kind_of_the_same_text_is_an_edit(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    open_cell(cx, window, 0, NUMBER);
    click(cx, window, "cell-kind");
    frame(cx, window);
    act(cx, window, |window, cx| {
        window.click(("kind", 2usize), cx);
        window.render_frame(cx);
    });
    press(cx, window, "enter");
    frame(cx, window);
    assert_eq!(text_at(cx, window, 0, NUMBER), "1");
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");
}

#[gpui_kit::test]
async fn null_no_key_and_a_revert_are_three_things(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    assert_eq!(off(cx, window, (0, COUPON)), [false, false, false, true]);
    assert_eq!(off(cx, window, (2, COUPON)), [false, false, true, true]);
    choose(cx, window, (0, COUPON), "menu-remove-key");
    assert_eq!(text_at(cx, window, 0, COUPON), "—");
    assert_eq!(off(cx, window, (0, COUPON)), [false, false, true, false]);
    choose(cx, window, (0, COUPON), "menu-set-null");
    assert_eq!(text_at(cx, window, 0, COUPON), "NULL");
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");

    press(cx, window, "cmd-z");
    assert_eq!(text_at(cx, window, 0, COUPON), "—");
    press(cx, window, "cmd-z");
    assert_eq!(text_at(cx, window, 0, COUPON), "WELCOME");
    assert_eq!(said(cx, window, "edit-bar"), None);

    // A key the document does not have takes the kind most of the column have.
    open_cell(cx, window, 2, COUPON);
    assert_eq!(said(cx, window, "cell-kind").unwrap(), "Type: string");
    retype(cx, window, "SUMMER");
    press(cx, window, "enter");
    frame(cx, window);
    assert_eq!(text_at(cx, window, 2, COUPON), "SUMMER");
    choose(cx, window, (2, COUPON), "menu-revert");
    assert_eq!(text_at(cx, window, 2, COUPON), "—");
    assert_eq!(said(cx, window, "edit-bar"), None);

    // The id of a document is what finds it.
    assert_eq!(off(cx, window, (0, ID)), [true, true, true, true]);
    open_cell(cx, window, 0, ID);
    assert_eq!(said(cx, window, "cell-editor"), None);
    let why = said(cx, window, "edit-warning").expect("why it can't be edited");
    assert!(why.contains("_id"), "{why}");
}

#[gpui_kit::test]
async fn an_object_opens_on_lines_and_its_problem_names_one(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    open_cell(cx, window, 0, ADDRESS);
    assert!(said(cx, window, "cell-area").is_some());
    assert_eq!(said(cx, window, "cell-kind").unwrap(), "Type: object");
    retype(cx, window, "{\n  city: Hanoi\n}");
    press(cx, window, "cmd-enter");
    let problem = said(cx, window, "cell-problem").expect("why it can't be kept");
    assert!(problem.starts_with("Line 2: "), "{problem}");
    retype(cx, window, "{\n  city: 'Hanoi',\n  zip: 7\n}");
    assert_eq!(said(cx, window, "cell-problem"), None);
    press(cx, window, "cmd-enter");
    frame(cx, window);
    assert_eq!(said(cx, window, "cell-area"), None);
    let shown = r#"{"city":"Hanoi","zip":7}"#;
    assert_eq!(text_at(cx, window, 0, ADDRESS), shown);

    // The copies take the edit, and the panel shows the document with it.
    choose(cx, window, (0, ADDRESS), "menu-copy-notation");
    cx.run_until_parked();
    assert_eq!(clipboard(cx), "{city: 'Hanoi', zip: 7}");
    act(cx, window, |window, cx| {
        window.click(cell(0, STATUS), cx);
        keys(window, &["space"], cx);
        window.render_frame(cx);
    });
    pick_row(cx, window, 0).await;
    settle(cx, window, "the edited document", |window, cx| {
        let rows = document(window, cx);
        rows.iter()
            .any(|row| *row == format!("+ address {shown} object, changed"))
    })
    .await;
    click(cx, window, "discard-edits");
    act(cx, window, |window, cx| {
        window.click(cell(0, 0), cx);
        window.render_frame(cx);
    });
    settle(cx, window, "the document as it was read", |window, cx| {
        let rows = document(window, cx);
        rows.iter()
            .any(|row| row.contains(r#"{"city":"Hue","zip":7}"#))
    })
    .await;
}

/// An array is edited as a whole; a column with values from inside it is not a place to type in.
#[gpui_kit::test]
async fn an_array_is_edited_as_a_whole(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    panel_of(cx, window, 0).await;
    open_branch(cx, window, "items");
    open_branch(cx, window, "0");
    add(cx, window, "sku", "items.sku").await;
    let skus = place_of(cx, window, "items.sku") + 1;
    open_cell(cx, window, 0, skus);
    assert_eq!(said(cx, window, "cell-editor"), None);
    let why = said(cx, window, "edit-warning").expect("why it can't be edited");
    assert_eq!(why, "items.sku comes from an array. Edit it in the panel.");

    open_cell(cx, window, 0, ITEMS);
    assert_eq!(said(cx, window, "cell-kind").unwrap(), "Type: array");
    retype(cx, window, "[{sku: 'S1', quantity: 5}]");
    press(cx, window, "cmd-enter");
    frame(cx, window);
    let shown = r#"[{"sku":"S1","quantity":5}]"#;
    assert_eq!(text_at(cx, window, 0, ITEMS), shown);
    assert_eq!(text_at(cx, window, 0, skus), r#"["S1"]"#);
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");
    super::save::save(cx, window).await;
    let items = books.order(1).unwrap().get("items").cloned();
    assert_eq!(
        items.unwrap(),
        bson::bson!([{ "sku": "S1", "quantity": 5 }])
    );
}

/// `address` and `address.city` are two cells of one place.
#[gpui_kit::test]
async fn an_edit_shows_in_every_column_of_its_place(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    type_in(cx, window, (0, STATUS), "sent");
    panel_of(cx, window, 1).await;
    open_branch(cx, window, "address");
    add(cx, window, "city", "address.city").await;
    let city = place_of(cx, window, "address.city") + 1;
    let whole = place_of(cx, window, "address") + 1;
    assert_eq!(text_at(cx, window, 0, STATUS), "sent", "the edit stays");
    type_in(cx, window, (0, city), "Hanoi");
    let shown = r#"{"city":"Hanoi","zip":7}"#;
    assert_eq!(text_at(cx, window, 0, whole), shown);
    assert_eq!(said(cx, window, "edit-bar").unwrap(), "1 document changed");
}

#[gpui_kit::test]
async fn what_only_reads_says_why(cx: &mut TestAppContext) {
    let books = Books::open();
    let read_only = Setup {
        read_only: true,
        ..WRITABLE
    };
    let (window, _saved) = orders_as(cx, &books, read_only, "orders").await;
    assert_eq!(
        said(cx, window, "edit-state").unwrap(),
        "Read-only connection"
    );
    let position = said(cx, window, "cursor-position").unwrap();
    assert_eq!(position, "Read only · shop.orders");
    assert_eq!(off(cx, window, (0, STATUS)), [true; 4]);
    open_cell(cx, window, 0, STATUS);
    assert_eq!(said(cx, window, "cell-editor"), None);
    press(cx, window, "cmd-shift-n");
    assert_eq!(text_at(cx, window, 0, STATUS), "paid");
}

#[gpui_kit::test]
async fn a_view_and_a_pipeline_only_read(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders_as(cx, &books, WRITABLE, "paid").await;
    let footer = said(cx, window, "edit-state").unwrap();
    assert_eq!(footer, "Read-only: paid is a view");
    let position = said(cx, window, "cursor-position").unwrap();
    assert_eq!(position, "Read only · shop.paid");
    open_shop(cx, window, "orders");
    settle(cx, window, "the documents", |window, _| {
        label(window, "cursor-position") == "shop.orders"
    })
    .await;
    super::pipeline::open_pipeline(cx, window, "orders");
    press(cx, window, "cmd-enter");
    settle(cx, window, "what comes out", |window, _| {
        shows(window, "result-rows")
    })
    .await;
    let footer = said(cx, window, "edit-state").unwrap();
    assert_eq!(footer, "Read-only: result of a pipeline");
    let position = said(cx, window, "cursor-position").unwrap();
    assert_eq!(position, "Read only · shop.orders");
}

/// The kinds menu takes the keys and gives them back, so the text typed stays.
#[gpui_kit::test]
async fn escape_closes_the_kinds_before_the_editor(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    open_cell(cx, window, 0, STATUS);
    retype(cx, window, "sent");
    press(cx, window, "alt-down");
    frame(cx, window);
    assert!(said(cx, window, "cell-kinds").is_some());
    press(cx, window, "escape");
    frame(cx, window);
    assert_eq!(said(cx, window, "cell-kinds"), None);
    assert!(said(cx, window, "cell-editor").is_some());
    act(cx, window, |window, cx| {
        window.input("!", cx);
        window.render_frame(cx);
    });
    press(cx, window, "enter");
    frame(cx, window);
    assert_eq!(text_at(cx, window, 0, STATUS), "sent!");
}

/// A click elsewhere keeps what was typed, as Enter does.
#[gpui_kit::test]
async fn a_click_on_another_cell_keeps_the_text(cx: &mut TestAppContext) {
    let books = Books::open();
    let (window, _saved) = orders(cx, &books).await;
    open_cell(cx, window, 0, STATUS);
    retype(cx, window, "sent");
    act(cx, window, |window, cx| {
        window.click(cell(2, NUMBER), cx);
        window.render_frame(cx);
    });
    frame(cx, window);
    assert_eq!(text_at(cx, window, 0, STATUS), "sent");
    assert_eq!(said(cx, window, "cell-editor"), None);
}
