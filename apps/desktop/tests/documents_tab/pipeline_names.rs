//! What the editor of a pipeline puts in for the user: the stages, the keys of the documents, and
//! the filter and sort of Data. None of it asks the server.

use gpui_kit::Modifiers;

use super::filter::{self, appears, front_tab, typed};
use super::pipeline::{
    BY_STATUS, arrow, caret_at, open_pipeline, pipeline_of, problem, ran, sent, text, write,
};
use super::sort::{TOTAL, click_head};
use super::*;

/// With the caret in the first stage, its name not typed yet.
const BLANK: &str = "[\n  {|}\n]";

fn offered(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        suggestions(window)
    })
    .unwrap()
}

fn footer(cx: &mut TestAppContext, window: AnyWindowHandle) -> Option<String> {
    filter::said(cx, window, "suggest-footer")
}

/// What is selected in the editor.
fn selected(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    cx.update_window(window, |_, window, cx| {
        documents(window, cx, |view| {
            let editor = view.pipeline_editor().read(cx);
            editor.selected_text().to_string()
        })
    })
    .unwrap()
}

fn has_start(cx: &mut TestAppContext, window: AnyWindowHandle) -> bool {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        shows(window, "pipeline-start")
    })
    .unwrap()
}

#[gpui_kit::test]
async fn the_editor_suggests_the_stages(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = pipeline_of(cx, &server).await;
    write(cx, window, BLANK);
    assert!(offered(cx, window).is_empty(), "no word is typed yet");
    typed(cx, window, "$");
    let all = offered(cx, window);
    assert_eq!(all[..3], ["$addFields", "$bucket", "$bucketAuto"]);
    assert!(all.is_sorted(), "{all:?}");
    typed(cx, window, "g");
    assert_eq!(
        offered(cx, window)[..3],
        ["$group", "$geoNear", "$graphLookup"]
    );
    act(cx, window, |window, _| {
        assert_eq!(
            [0, 1, 2].map(|ix| {
                let row = window.find(suggestion(ix));
                row.description().unwrap_or_default().to_owned()
            }),
            [
                "one document for each _id",
                "nearest first",
                "follows links in a collection"
            ]
        );
    });
    // What goes in stands under the list.
    typed(cx, window, "ro");
    assert_eq!(offered(cx, window)[0], "$group");
    assert_eq!(footer(cx, window).as_deref(), Some("$group: {_id: null}"));
    press(cx, window, "enter");
    assert_eq!(text(cx, window), "[\n  {$group: {_id: null}}\n]");
    assert_eq!(selected(cx, window), "null", "typed over next");
    typed(cx, window, "1");
    assert_eq!(text(cx, window), "[\n  {$group: {_id: 1}}\n]");

    // A name without its `$`, chosen with Tab; the sample runs as it is.
    write(cx, window, BLANK);
    typed(cx, window, "limi");
    assert_eq!(offered(cx, window), ["$limit"]);
    press(cx, window, "tab");
    assert_eq!(text(cx, window), "[\n  {$limit: 10}\n]");
    assert_eq!(selected(cx, window), "10");
    pause(cx).await;
    assert!(server.asked().is_empty(), "{:?}", server.asked());
    press(cx, window, "cmd-enter");
    ran(cx, window, &server, 1).await;
    assert_eq!(sent(&server), [["$limit"]]);

    // Undo takes the stage out again.
    write(cx, window, BLANK);
    typed(cx, window, "$so");
    press(cx, window, "enter");
    assert!(text(cx, window).starts_with("[\n  {$sort"));
    press(cx, window, "cmd-z");
    assert!(!text(cx, window).contains("$sort"));
}

/// A stage that has its value keeps it, and one stage has one name.
#[gpui_kit::test]
async fn a_name_is_changed_alone(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = pipeline_of(cx, &server).await;
    write(cx, window, "[{$|: {total: 1}}]");
    typed(cx, window, "sor");
    assert_eq!(offered(cx, window), ["$sort", "$sortByCount"]);
    press(cx, window, "enter");
    assert_eq!(text(cx, window), "[{$sort: {total: 1}}]");
    assert_eq!(selected(cx, window), "");
    write(cx, window, "[{$sort: {total: 1}, |}]");
    typed(cx, window, "$m");
    assert!(offered(cx, window).is_empty());
    press(cx, window, "cmd-i");
    assert!(offered(cx, window).is_empty());
}

#[gpui_kit::test]
async fn a_stage_suggests_the_keys_of_the_documents(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    let reads = server.asked().len();
    open_pipeline(cx, window, "sales");

    // From the name of the stage to a condition, as the filter of Data has it.
    write(cx, window, BLANK);
    typed(cx, window, "$mat");
    press(cx, window, "enter");
    assert_eq!(text(cx, window), "[\n  {$match: {}}\n]");
    typed(cx, window, "cus");
    assert_eq!(offered(cx, window), ["customer_id"]);
    act(cx, window, |window, _| {
        let row = window.find(suggestion(0));
        assert_eq!(row.description(), Some("objectId · index"));
    });
    press(cx, window, "enter");
    assert_eq!(
        text(cx, window),
        "[\n  {$match: {customer_id: ObjectId('')}}\n]"
    );

    write(cx, window, "[{$sort: {|}}]");
    typed(cx, window, "tot");
    press(cx, window, "enter");
    assert_eq!(text(cx, window), "[{$sort: {total: 1}}]");

    write(
        cx,
        window,
        "[{$match: {gift: false}}, {$group: {_id: '|'}}]",
    );
    typed(cx, window, "$ci");
    assert_eq!(offered(cx, window), ["address.city"]);
    press(cx, window, "enter");
    assert_eq!(
        text(cx, window),
        "[{$match: {gift: false}}, {$group: {_id: '$address.city'}}]"
    );

    // $group makes other keys, and nothing is said of them.
    for after in [
        "[{$group: {_id: '$status'}}, {$sort: {|}}]",
        "[{$project: {status: 1}}, {$match: {|}}]",
        "[{$lookup: {from: 'x', pipeline: [{$match: {|}}], as: 'x'}}]",
        "[{$match: {status: '|'}}]",
    ] {
        write(cx, window, after);
        typed(cx, window, "st");
        assert!(offered(cx, window).is_empty(), "{after}");
        press(cx, window, "cmd-i");
        assert_eq!(footer(cx, window), None, "{after}");
    }
    pause(cx).await;
    assert_eq!(server.asked().len(), reads, "{:?}", server.asked());
}

/// Data was not read: the documents of a pipeline that left their keys alone will do.
#[gpui_kit::test]
async fn the_keys_come_from_a_pipeline_that_keeps_them(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = pipeline_of(cx, &server).await;
    write(cx, window, "[{$match: {|}}]");
    typed(cx, window, "cus");
    assert!(offered(cx, window).is_empty());
    press(cx, window, "cmd-i");
    assert_eq!(
        footer(cx, window).as_deref(),
        Some("The keys are known once documents are read.")
    );
    // Those of $group are not the keys of the collection.
    write(cx, window, BY_STATUS);
    press(cx, window, "cmd-enter");
    ran(cx, window, &server, 1).await;
    write(cx, window, "[{$match: {|}}]");
    typed(cx, window, "n");
    assert!(offered(cx, window).is_empty());

    write(cx, window, BY_STATUS);
    act(cx, window, |window, cx| window.click(arrow(0), cx));
    ran(cx, window, &server, 2).await;
    write(cx, window, "[{$match: {|}}]");
    typed(cx, window, "cus");
    assert_eq!(offered(cx, window), ["customer_id"]);
    act(cx, window, |window, _| {
        let row = window.find(suggestion(0));
        assert_eq!(row.description(), Some("objectId · index"));
    });
    // A run that makes other keys leaves those.
    write(cx, window, BY_STATUS);
    press(cx, window, "cmd-enter");
    ran(cx, window, &server, 3).await;
    write(cx, window, "[{$sort: {|}}]");
    typed(cx, window, "cus");
    assert_eq!(offered(cx, window), ["customer_id"]);
    assert_eq!(server.count("find"), 0);
}

/// Nothing is marked while a name is being chosen, and a run closes the menu.
#[gpui_kit::test]
async fn the_menu_goes_with_escape_and_with_a_run(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = pipeline_of(cx, &server).await;
    write(cx, window, "[{$limit: 2}, {|}]");
    typed(cx, window, "$gro");
    assert_eq!(offered(cx, window), ["$group"]);
    for _ in 0..5 {
        pause(cx).await;
    }
    assert_eq!(problem(cx, window), None, "a name half typed");
    assert_eq!(offered(cx, window), ["$group"]);
    press(cx, window, "escape");
    assert!(offered(cx, window).is_empty());
    appears(cx, window, "pipeline-problem").await;
    act(cx, window, |window, _| {
        assert!(shows(window, "pipeline-pane"), "the editor stays")
    });

    typed(cx, window, "u");
    assert_eq!(offered(cx, window), ["$group"]);
    press(cx, window, "cmd-enter");
    assert!(offered(cx, window).is_empty());
    assert!(problem(cx, window).is_some());
    assert_eq!(text(cx, window), "[{$limit: 2}, {$grou}]", "nothing chosen");
    pause(cx).await;
    assert!(server.asked().is_empty());

    // The menu is of the editor: another part has none of it.
    write(cx, window, "[{|}]");
    typed(cx, window, "$gro");
    assert_eq!(offered(cx, window), ["$group"]);
    click(cx, window, "page-data");
    assert!(offered(cx, window).is_empty());
    click(cx, window, "page-pipeline");
    assert!(offered(cx, window).is_empty());
}

#[gpui_kit::test]
async fn a_pipeline_starts_from_the_filter_of_data(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    open_pipeline(cx, window, "sales");
    assert!(!has_start(cx, window), "every document is shown");
    write(cx, window, BY_STATUS);

    click(cx, window, "page-data");
    filter::send(cx, window, &server, "{status: 'paid'}").await;
    // The box of the filter lies over the heads.
    press(cx, window, "escape");
    click_head(cx, window, &server, TOTAL, Modifiers::none()).await;
    let asked = server.asked().len();
    click(cx, window, "page-pipeline");
    assert!(has_start(cx, window));
    act(cx, window, |window, _| {
        assert_eq!(
            window.find("pipeline-start").label(),
            Some("Start from Filter")
        );
        assert!(!window.find("pipeline-start").disabled().unwrap_or_default());
    });
    click(cx, window, "pipeline-start");
    let rest = &BY_STATUS["[\n".len()..];
    let started =
        format!("[\n  {{$match: {{status: 'paid'}}}},\n  {{$sort: {{total: 1}}}},\n{rest}");
    assert_eq!(text(cx, window), started, "what was there stays");
    act(cx, window, |window, cx| {
        assert_eq!(label(window, "pipeline-stages"), "5 stages");
        let editor = documents(window, cx, |view| view.pipeline_editor().clone());
        assert!(gpui_kit::Focusable::focus_handle(&editor, cx).is_focused(window));
    });
    pause(cx).await;
    assert_eq!(server.asked().len(), asked, "nothing runs by itself");

    // One step back, and one forward.
    press(cx, window, "cmd-z");
    assert_eq!(text(cx, window), BY_STATUS);
    press(cx, window, "cmd-shift-z");
    assert_eq!(text(cx, window), started);
    // The caret is in the last stage put in.
    caret_at(cx, window, "$group");
    press(cx, window, "cmd-z");
    click(cx, window, "pipeline-start");
    press(cx, window, "cmd-shift-enter");
    ran(cx, window, &server, 1).await;
    assert_eq!(sent(&server), [["$match", "$sort"]]);
    label_starting(cx, window, "result-rows", "2 documents").await;

    // Collapsed, there is no text to see it go into.
    click(cx, window, "pipeline-collapse");
    assert!(!has_start(cx, window));
}

/// An empty pipeline has the two stages and a line for the next one.
#[gpui_kit::test]
async fn an_empty_pipeline_starts_from_the_filter(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let (window, _saved) = front_tab(cx, &server, "sales").await;
    filter::send(cx, window, &server, "{gift: false}").await;
    open_pipeline(cx, window, "sales");
    let blank = text(cx, window);
    click(cx, window, "pipeline-start");
    assert_eq!(text(cx, window), "[\n  {$match: {gift: false}},\n  \n]");
    typed(cx, window, "{$gro");
    assert_eq!(offered(cx, window), ["$group"]);
    press(cx, window, "escape");
    write(cx, window, &blank);

    // What is in the field counts, sent or not; what cannot be read has the button off.
    click(cx, window, "page-data");
    filter::write(cx, window, "{gift: }");
    open_pipeline(cx, window, "sales");
    act(cx, window, |window, cx| {
        assert_eq!(window.find("pipeline-start").disabled(), Some(true));
        window.click("pipeline-start", cx);
    });
    assert_eq!(text(cx, window), blank);
    for none in ["{}", ""] {
        click(cx, window, "page-data");
        filter::write(cx, window, none);
        open_pipeline(cx, window, "sales");
        assert!(!has_start(cx, window), "{none:?} keeps every document");
    }
    assert!(sent(&server).is_empty());
}
