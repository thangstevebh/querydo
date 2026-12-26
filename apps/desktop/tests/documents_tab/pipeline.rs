//! Pipeline of a tab of documents: what each press sends, and that nothing is sent without one.

use gpui_kit::component::input::EditorState;
use gpui_kit::{ClipboardItem, ElementId, Entity, Focusable as _};
use qd_desktop::RunScript;
use qd_store::DocumentsPage;

use super::filter::{appears, front_tab, said, sales, to_front, typed};
use super::*;

pub const BY_STATUS: &str = "[\n  {$match: {gift: false}},\n  {$group: {_id: '$status', n: {$sum: 1}}},\n  {$sort: {n: -1}},\n]";

/// What the server makes of the stages the tests send to `sales`.
pub fn aggregate_sales(command: &Document) -> Reply {
    let mut found = sales();
    for stage in command.get_array("pipeline").unwrap() {
        let stage = stage.as_document().unwrap();
        let (name, value) = stage.iter().next().unwrap();
        match name.as_str() {
            "$match" if value.to_string().contains("$gtt") => {
                return refused(2, "BadValue", "unknown operator: $gtt");
            }
            "$match" => {
                let wanted = value.as_document().unwrap().clone();
                found.retain(|sale| {
                    wanted
                        .iter()
                        .all(|(key, value)| sale.get(key) == Some(value))
                });
            }
            "$group" => {
                let mut groups: Vec<Document> = Vec::new();
                for sale in &found {
                    let status = sale.get("status").unwrap();
                    let known = groups.iter_mut();
                    let known = known
                        .into_iter()
                        .find(|group| group.get("_id") == Some(status));
                    match known {
                        Some(group) => {
                            let n = group.get_i32("n").unwrap();
                            group.insert("n", n + 1);
                        }
                        None => groups.push(doc! { "_id": status.clone(), "n": 1 }),
                    }
                }
                found = groups;
            }
            "$sort" => found.sort_by_key(|group| -group.get_i32("n").unwrap_or_default()),
            _ => {}
        }
    }
    list("shop.sales", found)
}

/// The names of the stages of each pipeline sent, in the order they came.
pub fn sent(server: &Server) -> Vec<Vec<String>> {
    let seen = server.fake.seen();
    only_reads(&seen);
    let stages = |seen: &Seen| -> Vec<String> {
        let stages = seen.command.get_array("pipeline").unwrap().iter();
        stages
            .map(|stage| stage.as_document().unwrap().keys().next().unwrap().clone())
            .collect()
    };
    seen.iter()
        .filter(|seen| seen.name() == "aggregate")
        .map(stages)
        .collect()
}

fn editor(cx: &mut TestAppContext, window: AnyWindowHandle) -> Entity<EditorState> {
    cx.update_window(window, |_, window, cx| {
        documents(window, cx, |view| view.pipeline_editor().clone())
    })
    .unwrap()
}

pub fn text(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    let editor = editor(cx, window);
    cx.update(|cx| editor.read(cx).value().to_string())
}

/// Puts `marked` in the editor with the caret at `|`, as a paste would.
pub fn write(cx: &mut TestAppContext, window: AnyWindowHandle, marked: &str) {
    let editor = editor(cx, window);
    let caret = marked.find('|');
    let put = marked.replacen('|', "", 1);
    act(cx, window, move |window, cx| {
        editor.update(cx, |editor, cx| {
            editor.focus(window, cx);
            let all = 0..editor.value().len();
            editor.set_selected_range(all, cx);
            editor.replace(put, window, cx);
            if let Some(caret) = caret {
                editor.set_selected_range(caret..caret, cx);
            }
        });
        window.render_frame(cx);
    });
}

pub fn caret_at(cx: &mut TestAppContext, window: AnyWindowHandle, word: &str) {
    let editor = editor(cx, window);
    let at = text(cx, window).find(word).unwrap();
    act(cx, window, move |window, cx| {
        editor.update(cx, |editor, cx| editor.set_selected_range(at..at, cx));
        window.render_frame(cx);
    });
}

/// The tab of `sales` at Pipeline, opened from the tree: Data was not read.
pub async fn pipeline_of(cx: &mut TestAppContext, server: &Server) -> (AnyWindowHandle, Saved) {
    let (window, saved) = tree(cx, server).await;
    to_front(cx, window).await;
    open_pipeline(cx, window, "sales");
    (window, saved)
}

pub fn open_pipeline(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
    act(cx, window, |window, cx| {
        let ix = place(window, cx, &["shop-dev", "shop", name]);
        let id = reveal(window, ix, cx);
        window.right_click(id, cx);
        window.render_frame(cx);
    });
    click(cx, window, "menu-open-pipeline");
}

/// Waits for the end of the read that makes `runs` of them.
pub async fn ran(cx: &mut TestAppContext, window: AnyWindowHandle, server: &Server, runs: usize) {
    settle(cx, window, "the pipeline", |window, cx| {
        sent(server).len() == runs && documents(window, cx, |view| !view.is_running())
    })
    .await;
}

pub fn problem(cx: &mut TestAppContext, window: AnyWindowHandle) -> Option<String> {
    said(cx, window, "pipeline-problem")
}

pub fn arrow(stage: usize) -> ElementId {
    ("pipeline-run", stage).into()
}

/// Each with what stands under its name.
fn column_names(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        documents(window, cx, |view| heads(view, cx))
    })
    .unwrap()
}

fn heads(view: &qd_desktop::documents_tab::DocumentsView, cx: &App) -> Vec<String> {
    let table = view.shown_table().unwrap();
    let grid = table.read(cx).delegate();
    let columns = grid.columns().iter().enumerate();
    columns
        .map(|(col, column)| format!("{}, {}", column.name, grid.under_name(col)))
        .collect()
}

#[gpui_kit::test]
async fn open_pipeline_opens_the_part_and_sends_nothing(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = pipeline_of(cx, &server).await;
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["sales"]);
        assert_eq!(window.find("page-pipeline").selected(), Some(true));
        assert_eq!(window.find("page-data").selected(), Some(false));
        assert_eq!(label(window, "pipeline-stages"), "No stages");
        let run = shown_key("cmd-enter");
        let to_stage = shown_key("cmd-shift-enter");
        assert_eq!(
            label(window, "pipeline-not-run"),
            format!(
                "Results appear here.\nRun {run} runs every stage. Run to Stage {to_stage} stops at the cursor."
            )
        );
        assert!(!shows(window, "run-script"));
        assert_eq!(window.find("run-to-stage").disabled(), Some(true));
        assert!(!window.find("run").disabled().unwrap_or_default());
        assert!(!shows(window, "documents-bar"), "the filter is of Data");
        assert!(!window.is_action_available(&RunScript, cx));
        let editor = documents(window, cx, |view| view.pipeline_editor().clone());
        assert!(editor.focus_handle(cx).is_focused(window));
    });
    // The caret is where the first stage goes.
    typed(cx, window, "{$limit: 2");
    assert!(text(cx, window).starts_with("[\n  {$limit: 2"));
    pause(cx).await;
    // Data was not asked for either: it waits for Load.
    click(cx, window, "page-data");
    pause(cx).await;
    act(cx, window, |window, _| {
        assert!(shows(window, "collection-load"));
        assert!(shows(window, "run-script"));
        assert!(!shows(window, "run-to-stage"));
    });
    assert!(server.asked().is_empty(), "{:?}", server.asked());
}

#[gpui_kit::test]
async fn run_sends_every_stage_and_run_to_stage_those_up_to_the_cursor(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = pipeline_of(cx, &server).await;
    write(cx, window, BY_STATUS);
    act(cx, window, |window, _| {
        assert_eq!(label(window, "pipeline-stages"), "3 stages");
    });
    press(cx, window, "cmd-enter");
    ran(cx, window, &server, 1).await;
    assert_eq!(sent(&server), [["$match", "$group", "$sort"]]);
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "2 documents");
        assert!(!shows(window, "pipeline-after"), "every stage ran");
        assert_eq!(cell_text(window, 0, 1), "open");
    });
    // An index of the collection says nothing of what $group made.
    assert_eq!(
        column_names(cx, window),
        ["_id, string", "n, int", "other keys, object"]
    );

    caret_at(cx, window, "$match");
    press(cx, window, "cmd-shift-enter");
    ran(cx, window, &server, 2).await;
    assert_eq!(sent(&server)[1], ["$match"]);
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "pipeline-after"),
            "Documents after stage 1 of 3, $match. Stages 2 and 3 did not run."
        );
    });
    let heads = column_names(cx, window);
    assert_eq!(
        heads[..2],
        ["_id, int · index", "customer_id, objectId · index"]
    );

    // The button does the same, and so does an arrow for its stage, wherever the cursor is.
    caret_at(cx, window, "$group");
    click(cx, window, "run-to-stage");
    ran(cx, window, &server, 3).await;
    assert_eq!(sent(&server)[2], ["$match", "$group"]);
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "pipeline-after"),
            "Documents after stage 2 of 3, $group. Stage 3 did not run."
        );
        assert_eq!(
            window.find(arrow(0)).label(),
            Some("Run stage 1 and show what comes out.")
        );
        assert_eq!(
            window.find(arrow(2)).label(),
            Some("Run stages 1–3 and show what comes out.")
        );
        window.click(arrow(0), cx);
    });
    ran(cx, window, &server, 4).await;
    assert_eq!(sent(&server)[3], ["$match"]);
    act(cx, window, |window, cx| {
        let editor = documents(window, cx, |view| view.pipeline_editor().clone());
        assert!(
            editor.focus_handle(cx).is_focused(window),
            "an arrow leaves the caret"
        );
        window.click(arrow(2), cx);
    });
    ran(cx, window, &server, 5).await;
    assert_eq!(sent(&server)[4].len(), 3);
    assert_eq!(said(cx, window, "pipeline-after"), None);

    // No stage has the cursor.
    let end = text(cx, window).len();
    let editor = editor(cx, window);
    act(cx, window, move |window, cx| {
        editor.update(cx, |editor, cx| editor.set_selected_range(end..end, cx));
        window.render_frame(cx);
        assert_eq!(window.find("run-to-stage").disabled(), Some(true));
    });
    press(cx, window, "cmd-shift-enter");
    pause(cx).await;
    assert_eq!(sent(&server).len(), 5);
}

/// A pipeline without a stage gives the documents as they are.
#[gpui_kit::test]
async fn no_stage_reads_every_document(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = pipeline_of(cx, &server).await;
    press(cx, window, "cmd-enter");
    ran(cx, window, &server, 1).await;
    assert!(sent(&server)[0].is_empty());
    label_starting(cx, window, "result-rows", "3 documents").await;
    assert_eq!(said(cx, window, "pipeline-after"), None);
}

#[gpui_kit::test]
async fn a_stage_that_does_not_only_read_is_marked_and_never_sent(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = pipeline_of(cx, &server).await;
    for (stage, marked, why) in [
        (
            "{$out: 'paid_orders'}",
            "$out",
            "$out writes to a collection, and querydo only reads from MongoDB.",
        ),
        (
            "{$unionWith: {coll: 'old', pipeline: [{$merge: 'all'}]}}",
            "$merge",
            "$merge writes to a collection, and querydo only reads from MongoDB.",
        ),
        (
            "{$changeStream: {}}",
            "$changeStream",
            "$changeStream never ends, so querydo does not run it.",
        ),
        ("{$foo: 1}", "$foo", "querydo does not know $foo."),
    ] {
        write(cx, window, &format!("[\n  {{$limit: 2}},\n  {stage}|\n]"));
        assert_eq!(problem(cx, window), None, "said while typing");
        appears(cx, window, "pipeline-problem").await;
        assert_eq!(problem(cx, window).as_deref(), Some(why));
        for key in ["cmd-enter", "cmd-shift-enter"] {
            press(cx, window, key);
            let said = problem(cx, window).unwrap();
            assert!(said.contains(marked), "{said}");
            assert!(
                said.contains("not sent") || said.ends_with("Nothing was sent."),
                "{said}"
            );
        }
    }
    pause(cx).await;
    assert!(server.asked().is_empty(), "{:?}", server.asked());

    // The stage before it runs, and the mark stays.
    act(cx, window, |window, cx| window.click(arrow(0), cx));
    ran(cx, window, &server, 1).await;
    assert_eq!(sent(&server), [["$limit"]]);
    assert_eq!(
        problem(cx, window).as_deref(),
        Some("querydo does not know $foo.")
    );
    assert_eq!(
        said(cx, window, "pipeline-after").as_deref(),
        Some("Documents after stage 1 of 2, $limit. Stage 2 did not run.")
    );
}

#[gpui_kit::test]
async fn a_name_almost_right_is_put_right_by_a_button(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = pipeline_of(cx, &server).await;
    write(cx, window, "[{$grop: {_id: '$status', n: {$sum: 1}}}]");
    press(cx, window, "cmd-enter");
    assert_eq!(
        problem(cx, window).as_deref(),
        Some("querydo does not know $grop, so it was not sent. Did you mean $group?")
    );
    act(cx, window, |window, _| {
        assert_eq!(window.find("pipeline-fix").label(), Some("Use $group"));
    });
    click(cx, window, "pipeline-fix");
    let fixed = "[{$group: {_id: '$status', n: {$sum: 1}}}]";
    assert_eq!(text(cx, window), fixed);
    assert_eq!(problem(cx, window), None);
    pause(cx).await;
    assert!(server.asked().is_empty(), "{:?}", server.asked());
    press(cx, window, "cmd-z");
    assert!(
        text(cx, window).starts_with("[{$grop:"),
        "an edit like others"
    );
    press(cx, window, "cmd-shift-z");
    press(cx, window, "cmd-enter");
    ran(cx, window, &server, 1).await;
    assert_eq!(sent(&server), [["$group"]]);
}

/// While a later stage is half typed, those before it run.
#[gpui_kit::test]
async fn a_half_typed_stage_leaves_those_before_it(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = pipeline_of(cx, &server).await;
    write(
        cx,
        window,
        "[\n  {$match: {gift: false}},\n  {$group: {_id: '$sta",
    );
    act(cx, window, |window, _| {
        assert_eq!(label(window, "pipeline-stages"), "2 stages");
    });
    press(cx, window, "cmd-enter");
    let said = problem(cx, window).unwrap();
    assert!(said.ends_with("Nothing was sent."), "{said}");
    pause(cx).await;
    assert!(server.asked().is_empty());
    caret_at(cx, window, "$match");
    press(cx, window, "cmd-shift-enter");
    ran(cx, window, &server, 1).await;
    assert_eq!(sent(&server), [["$match"]]);
    label_starting(cx, window, "result-rows", "2 documents").await;
}

/// The editor waits with its brackets there, and what people copy has its own.
#[gpui_kit::test]
async fn a_pasted_pipeline_takes_the_place_of_the_empty_brackets(cx: &mut TestAppContext) {
    const WHOLE: &str = "\n[\n  {$match: {status: 'paid'}},\n  {$limit: 5}\n]\n";
    let server = Server::start(3);
    let (window, _saved) = pipeline_of(cx, &server).await;
    let blank = text(cx, window);
    let paste = |cx: &mut TestAppContext, pasted: &str| {
        cx.write_to_clipboard(ClipboardItem::new_string(pasted.into()));
        press(cx, window, "cmd-v");
    };
    paste(cx, WHOLE);
    assert_eq!(text(cx, window), WHOLE);
    press(cx, window, "cmd-enter");
    ran(cx, window, &server, 1).await;
    assert_eq!(sent(&server), [["$match", "$limit"]]);
    press(cx, window, "cmd-z");
    assert_eq!(text(cx, window), blank);

    // A stage goes where the caret waits for it.
    write(cx, window, &blank.replace("  \n", "  |\n"));
    paste(cx, "{$limit: 5},");
    assert_eq!(text(cx, window), "[\n  {$limit: 5},\n]");
    // An array beside stages is the user's to place.
    paste(cx, "[1]");
    assert_eq!(text(cx, window), "[\n  {$limit: 5},[1]\n]");
}

#[gpui_kit::test]
async fn what_the_server_refuses_is_said_under_the_editor(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = pipeline_of(cx, &server).await;
    write(cx, window, "[{$match: {total: {$gtt: 5}}}]");
    press(cx, window, "cmd-enter");
    let refused = "MongoDB refused the pipeline: unknown operator: $gtt";
    label_starting(cx, window, "pipeline-problem", refused).await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "collection-problem"), "said once");
        assert!(!shows(window, "pipeline-fix"));
        assert!(shows(window, "pipeline-not-run"));
    });
    // The words go with the text they are about.
    write(cx, window, "[{$match: {gift: true}}]");
    assert_eq!(problem(cx, window), None);
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "result-rows", "1 document").await;
}

/// Each part has its text, its documents and its connection.
#[gpui_kit::test]
async fn data_stays_as_it_was_while_a_pipeline_runs(cx: &mut TestAppContext) {
    let server = Server::on("aggregate", Shop::new(3));
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    let table = |window: &Window, cx: &App| {
        documents(window, cx, |view| {
            view.shown_table().map(|table| table.entity_id())
        })
    };
    let data = cx
        .update_window(window, |_, window, cx| table(window, cx))
        .unwrap();
    let reads = server.count("find");
    server.set(HANGS);
    open_pipeline(cx, window, "sales");
    act(cx, window, |window, cx| {
        assert_eq!(tabs(window), ["sales"], "the same tab");
        assert_eq!(table(window, cx), None);
        assert_eq!(label(window, "status-session"), "Not connected");
    });
    write(cx, window, BY_STATUS);
    press(cx, window, "cmd-enter");
    appears(cx, window, "collection-waiting").await;

    // Data can be read meanwhile.
    click(cx, window, "page-data");
    act(cx, window, |window, cx| {
        assert_eq!(table(window, cx), data);
        assert_eq!(label(window, "result-rows"), "3 documents");
        assert!(!window.find("run").disabled().unwrap_or_default());
        assert_eq!(window.find("cancel").disabled(), Some(true));
    });
    press(cx, window, "cmd-enter");
    settle(cx, window, "the other read", |window, cx| {
        server.count("find") == reads + 1 && documents(window, cx, |view| !view.is_running())
    })
    .await;

    // Cancel is for the part in front, and leaves the documents of the other.
    click(cx, window, "page-pipeline");
    act(cx, window, |window, _| {
        assert_eq!(window.find("run").disabled(), Some(true));
        assert_eq!(window.find("run-to-stage").disabled(), Some(true));
        assert!(!window.find("cancel").disabled().unwrap_or_default());
    });
    press(cx, window, "cmd-.");
    label_starting(cx, window, "collection-cancelled", "Cancelled after ").await;
    server.set(ANSWERS);
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "result-rows", "2 documents").await;
    click(cx, window, "page-data");
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "3 documents")
    });
    // The tree has the first one.
    let seen = server.fake.seen();
    let of = |name: &str| {
        let seen = seen
            .iter()
            .filter(|seen| seen.name() == name && seen.connection > 0);
        let mut used: Vec<usize> = seen.map(|seen| seen.connection).collect();
        used.dedup();
        used
    };
    assert_eq!(of("find").len(), 1);
    assert!(of("aggregate").iter().all(|one| !of("find").contains(one)));
}

/// A click on a head sends nothing: a stage sorts and filters what comes out of a pipeline.
#[gpui_kit::test]
async fn the_heads_say_that_a_stage_sorts_and_filters(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = pipeline_of(cx, &server).await;
    write(cx, window, "[{$match: {gift: false}}]");
    press(cx, window, "cmd-enter");
    ran(cx, window, &server, 1).await;
    act(cx, window, |window, cx| {
        window.click(("column-head", 1usize), cx);
        window.render_frame(cx);
        window.right_click(("column-head", 1usize), cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, _| {
        for (item, why) in [
            ("menu-sort-ascending", "Sort with a stage."),
            ("menu-sort-descending", "Sort with a stage."),
            ("menu-filter", "Filter with a stage."),
        ] {
            let item = window.find(item);
            assert_eq!(item.disabled(), Some(true));
            assert_eq!(item.description(), Some(why));
        }
        let copy = window.find("menu-copy-column").disabled();
        assert!(!copy.unwrap_or_default());
    });
    press(cx, window, "escape");
    pause(cx).await;
    assert_eq!(sent(&server).len(), 1);
}

/// A column added at Data shows where the documents are the same; one added at Pipeline is its own.
#[gpui_kit::test]
async fn the_columns_added_go_with_their_part(cx: &mut TestAppContext) {
    const CITY: &str = "address.city, string";
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    let city = || vec!["address".to_owned(), "city".to_owned()];
    let has = |cx: &mut TestAppContext| column_names(cx, window).iter().any(|name| name == CITY);
    add_column(cx, window, city()).await;
    open_pipeline(cx, window, "sales");
    write(cx, window, BY_STATUS);
    act(cx, window, |window, cx| window.click(arrow(0), cx));
    ran(cx, window, &server, 1).await;
    assert!(has(cx));
    assert!(removable(cx, window).is_empty(), "it is of Data");
    press(cx, window, "cmd-enter");
    ran(cx, window, &server, 2).await;
    assert!(!has(cx), "$group made the keys");

    click(cx, window, "page-data");
    assert_eq!(removable(cx, window), [CITY]);
    act(cx, window, |window, cx| {
        let view = front_view(window, cx);
        let heads = documents(window, cx, |view| heads(view, cx));
        let col = heads.iter().position(|head| head == CITY).unwrap();
        view.update(cx, |view, cx| view.remove_column(col, cx));
    });
    assert!(!has(cx));
    click(cx, window, "page-pipeline");
    write(cx, window, "[{$match: {gift: false}}]");
    press(cx, window, "cmd-enter");
    ran(cx, window, &server, 3).await;
    assert!(!has(cx));
    add_column(cx, window, city()).await;
    assert_eq!(removable(cx, window), [CITY]);
    press(cx, window, "cmd-enter");
    ran(cx, window, &server, 4).await;
    assert_eq!(removable(cx, window), [CITY], "it stays for the next run");
    click(cx, window, "page-data");
    assert!(!has(cx));
}

fn front_view(window: &Window, cx: &App) -> Entity<qd_desktop::documents_tab::DocumentsView> {
    let main = main_window(window, cx).read(cx);
    main.active_documents().unwrap().clone()
}

async fn add_column(cx: &mut TestAppContext, window: AnyWindowHandle, key: Vec<String>) {
    let added = key.clone();
    act(cx, window, move |window, cx| {
        front_view(window, cx).update(cx, |view, cx| view.add_column(added, cx));
    });
    settle(cx, window, "the column", |window, cx| {
        documents(window, cx, |view| view.has_column(&key, cx))
    })
    .await;
}

/// The heads whose menu has Remove Column.
fn removable(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    let names = column_names(cx, window);
    let added = cx.update_window(window, |_, window, cx| {
        documents(window, cx, |view| {
            let table = view.shown_table().unwrap();
            let served = table.read(cx).delegate().served.as_ref();
            served.map_or_else(Vec::new, |served| served.added.clone())
        })
    });
    let added = added.unwrap().into_iter();
    added.map(|col| names[col].clone()).collect()
}

/// The text and the part in front come back with the app, and nothing runs.
#[gpui_kit::test]
async fn the_pipeline_comes_back_and_does_not_run(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let dir = empty_dir();
    let url = format!("{}/shop", server.fake.url());
    let saved = store(&[("shop-dev", &url)]);
    start(cx, &saved, Some(workspace(&dir)));
    let window = open_window(cx);
    open_tree(cx, window).await;
    open_pipeline(cx, window, "sales");
    let half = "[\n  {$match: {gift: false}},\n  {$grop: {_id: '$sta\n";
    write(cx, window, half);
    open_pipeline(cx, window, "orders");
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["sales", "orders"]);
        window.remove_window();
    });
    cx.run_until_parked();
    cx.update(|cx| {
        drop(cx.remove_global::<Workspaces>());
        let workspace = workspace(&dir);
        let kept = |at: usize| {
            let tab = &workspace.index.documents[at];
            (tab.page, tab.pipeline.clone())
        };
        assert_eq!(kept(0), (DocumentsPage::Pipeline, half.to_owned()));
        assert_eq!(
            kept(1),
            (DocumentsPage::Pipeline, String::new()),
            "brackets alone are no text"
        );
        cx.set_global(workspace);
    });
    let window = open_window(cx);
    tree_shows(cx, window, &["shop-dev"]).await;
    act(cx, window, |window, cx| show_tab(window, "sales", cx));
    assert_eq!(text(cx, window), half);
    appears(cx, window, "pipeline-problem").await;
    act(cx, window, |window, _| {
        assert_eq!(window.find("page-pipeline").selected(), Some(true));
        assert_eq!(label(window, "pipeline-stages"), "2 stages");
        assert!(shows(window, "pipeline-not-run"));
        assert_eq!(label(window, "status-session"), "Not connected");
    });
    pause(cx).await;
    assert!(server.asked().is_empty(), "{:?}", server.asked());
    act(cx, window, |window, cx| window.click(arrow(0), cx));
    label_starting(cx, window, "result-rows", "2 documents").await;
    assert_eq!(server.count("find"), 0);
}

#[gpui_kit::test]
async fn disconnect_closes_both_connections_and_the_question_keeps_the_stage(
    cx: &mut TestAppContext,
) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    open_pipeline(cx, window, "sales");
    write(cx, window, BY_STATUS);
    press(cx, window, "cmd-enter");
    ran(cx, window, &server, 1).await;
    act(cx, window, |window, cx| {
        window.right_click(row(0), cx);
        window.render_frame(cx);
        window.click("menu-disconnect", cx);
    });
    label_starting(cx, window, "status-session", "Not connected").await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "result-rows"), "2 documents");
        assert!(documents(window, cx, |view| !view.is_connected()));
        window.click(arrow(1), cx);
        window.render_frame(cx);
        assert_eq!(
            label(window, "reconnect-explanation"),
            "You disconnected from shop-dev. Run connects again, then runs the pipeline."
        );
    });
    assert_eq!(sent(&server).len(), 1);
    click(cx, window, "reconnect");
    ran(cx, window, &server, 2).await;
    assert_eq!(sent(&server)[1], ["$match", "$group"]);
    label_starting(cx, window, "status-session", "Connected").await;
}

/// Run Again of a result the server dropped goes as far as that one did.
#[gpui_kit::test]
async fn a_dropped_result_runs_again_to_its_stage(cx: &mut TestAppContext) {
    let server = Server::on("getMore", Shop::new(1_200));
    let (window, _saved) = tree(cx, &server).await;
    to_front(cx, window).await;
    open_pipeline(cx, window, "orders");
    write(cx, window, "[\n  {$match: {}},\n  {$skip: 0},\n]");
    act(cx, window, |window, cx| window.click(arrow(0), cx));
    label_starting(
        cx,
        window,
        "result-rows",
        "200 documents loaded · scroll for more",
    )
    .await;
    server.set(FORGETS);
    scroll_down(cx, window);
    appears(cx, window, "documents-dropped").await;
    server.set(ANSWERS);
    click(cx, window, "documents-run-again");
    ran(cx, window, &server, 2).await;
    assert_eq!(sent(&server), [["$match"], ["$match"]]);
    // More of them come as the grid scrolls, with no number of the whole collection.
    scroll_down(cx, window);
    settle(cx, window, "more documents", |window, _| {
        !label(window, "result-rows").starts_with("200 ")
    })
    .await;
    act(cx, window, |window, _| {
        assert!(!label(window, "result-rows").contains("about"));
        assert!(!shows(window, "documents-count"));
    });
    assert_eq!(server.count("count"), 0);
}

/// Collapsed, the pipeline is one line and the documents have its place; a text that cannot be sent
/// opens the editor again, as its mark is there.
#[gpui_kit::test]
async fn the_editor_gives_its_place_to_the_documents(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = pipeline_of(cx, &server).await;
    write(cx, window, BY_STATUS);
    press(cx, window, "cmd-enter");
    ran(cx, window, &server, 1).await;
    let height = |window: &Window| window.find("result-grid").bounds().size.height;
    let before = cx
        .update_window(window, |_, window, _| height(window))
        .unwrap();
    click(cx, window, "pipeline-collapse");
    act(cx, window, |window, cx| {
        window.render_frame(cx);
        assert!(!shows(window, "pipeline-pane"));
        assert!(!shows(window, "pipeline-splitter"));
        assert_eq!(
            label(window, "pipeline-line"),
            "[ {$match: {gift: false}}, {$group: {_id: '$status', n: {$sum: 1}}}, {$sort: {n: -1}}, ]"
        );
        assert!(height(window) > before + px(100.));
    });
    // The keys go to the documents, and Run still runs.
    press(cx, window, "cmd-enter");
    ran(cx, window, &server, 2).await;
    click(cx, window, "pipeline-line");
    act(cx, window, |window, cx| {
        assert!(shows(window, "pipeline-pane"));
        let editor = documents(window, cx, |view| view.pipeline_editor().clone());
        assert!(editor.focus_handle(cx).is_focused(window));
    });
    write(cx, window, "[{$out: 'x'}]");
    click(cx, window, "pipeline-collapse");
    act(cx, window, |window, cx| {
        window.render_frame(cx);
        assert!(!shows(window, "pipeline-pane"));
    });
    press(cx, window, "cmd-enter");
    act(cx, window, |window, _| {
        assert!(shows(window, "pipeline-pane"));
        assert!(shows(window, "pipeline-problem"));
    });
    assert_eq!(sent(&server).len(), 2);
}

/// The line between the editor and the documents goes no further than leaves both their least.
#[gpui_kit::test]
async fn the_line_under_the_editor_is_dragged(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = pipeline_of(cx, &server).await;
    write(cx, window, BY_STATUS);
    press(cx, window, "cmd-enter");
    ran(cx, window, &server, 1).await;
    let height = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            f32::from(window.find("pipeline-pane").bounds().size.height)
        })
        .unwrap()
    };
    let drag = |cx: &mut TestAppContext, by: f32| {
        act(cx, window, move |window, cx| {
            let from = window.find("pipeline-splitter").bounds().center();
            window.drag(from, point(from.x, from.y + px(by)), cx);
            window.render_frame(cx);
        });
    };
    let first = height(cx);
    assert_eq!(first, 126.);
    drag(cx, 60.);
    assert_eq!(height(cx), first + 60.);
    drag(cx, -900.);
    let least = height(cx);
    assert!((60. ..90.).contains(&least), "three lines, not {least}");
    drag(cx, 2_000.);
    act(cx, window, |window, _| {
        let rows = window.find("result-rows").bounds();
        assert!(rows.bottom() <= window.viewport_size().height);
        assert!(window.try_find(("column-head", 0usize)).is_some());
    });
}

/// The two connections of a tab count toward one limit, and the line says so.
#[gpui_kit::test]
async fn a_full_tab_says_that_both_parts_share_the_limit(cx: &mut TestAppContext) {
    let server = Server::start(400_000);
    let url = format!("{}/shop", server.fake.url());
    let saved = store(&[("shop-dev", &url)]);
    let window = open_with_memory_cap(cx, &saved, 1 << 20);
    to_front(cx, window).await;
    open_tree(cx, window).await;
    open_shop(cx, window, "orders");
    settle(cx, window, "the first documents", |window, _| {
        shows(window, "result-rows")
    })
    .await;
    open_pipeline(cx, window, "orders");
    press(cx, window, "cmd-enter");
    settle(cx, window, "a full tab", |window, cx| {
        if shows(window, "result-grid") {
            window.scroll(
                "result-grid",
                ScrollDelta::Pixels(point(px(0.), px(-40_000.))),
                cx,
            );
        }
        window.render_frame(cx);
        shows(window, "collection-capped")
    })
    .await;
    let line = said(cx, window, "collection-capped").unwrap();
    assert!(
        line.ends_with(
            "Data and Pipeline share this limit. Add a stage that keeps fewer documents."
        ),
        "{line}"
    );
    click(cx, window, "page-data");
    assert_eq!(said(cx, window, "collection-capped"), None);
}

/// The collection went while the tab was open.
#[gpui_kit::test]
async fn a_collection_that_is_gone_says_so_at_pipeline_too(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = tree(cx, &server).await;
    open_pipeline(cx, window, "orders");
    server.drop_orders();
    press(cx, window, "cmd-enter");
    label_starting(
        cx,
        window,
        "collection-gone",
        "orders no longer exists on shop-dev.",
    )
    .await;
    assert!(sent(&server).is_empty());
}
