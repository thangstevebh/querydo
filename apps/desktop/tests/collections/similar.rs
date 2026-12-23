//! Points similar to one.

use super::*;

/// The bodies of the searches, with the connection each came over.
fn searches(server: &Server) -> Vec<(usize, Json)> {
    let seen = server.fake.seen();
    assert_only_reads(&seen);
    seen.iter()
        .filter(|seen| seen.path.ends_with("/points/query"))
        .map(|seen| (seen.connection, seen.json()))
        .collect()
}

fn last_search(server: &Server) -> Json {
    searches(server).pop().expect("a search").1
}

async fn search_after(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    server: &Server,
    before: usize,
) {
    settle(cx, window, "a search", |window, cx| {
        searches(server).len() > before && !view(window, cx).read(cx).is_reading()
    })
    .await;
}

/// The menu of the cell at `row`, open.
fn row_menu(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize) {
    act(cx, window, |window, cx| {
        window.right_click(cell(row, 1), cx);
        window.render_frame(cx);
    });
}

async fn find_similar(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    server: &Server,
    row: usize,
) {
    let before = searches(server).len();
    row_menu(cx, window, row);
    click_on(cx, window, "menu-find-similar");
    search_after(cx, window, server, before).await;
}

fn results(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    act(cx, window, |window, cx| {
        fill(window, "similar-results", text, cx)
    });
}

/// The points a search shows, by id.
fn ids(window: &Window, cx: &App) -> Vec<String> {
    let table = view(window, cx).read(cx).shown_table().expect("points");
    let grid = table.read(cx).delegate();
    (0..grid.row_count())
        .filter_map(|row| grid.point(row))
        .map(|id| id.to_string())
        .collect()
}

/// The search takes the place of the list over the second connection; a result is searched from in
/// turn; All Points brings the list back where it was, still open for more points.
#[gpui_kit::test]
async fn a_row_finds_similar_points_and_all_points_brings_the_list_back(cx: &mut TestAppContext) {
    let server = Server::start(1200);
    let (window, _saved) = products(cx, &server).await;
    label_starting(cx, window, "result-rows", "200 points loaded").await;
    row_menu(cx, window, 1);
    act(cx, window, |window, _| {
        assert_eq!(
            window.find("menu-find-similar").label(),
            Some("Find Similar Points")
        );
        assert_ne!(window.find("menu-find-similar").disabled(), Some(true));
        assert!(!shows(window, "similar-bar"));
    });
    press(cx, window, "escape");
    act(cx, window, |window, cx| {
        window.scroll(
            "result-grid",
            ScrollDelta::Pixels(point(px(0.), px(-2000.))),
            cx,
        );
        window.render_frame(cx);
    });
    let place = |window: &Window, cx: &App| {
        let table = view(window, cx).read(cx).shown_table().expect("points");
        let table = table.read(cx);
        (
            table
                .vertical_scroll_handle
                .0
                .borrow()
                .base_handle
                .offset()
                .y,
            table.delegate().row_count(),
        )
    };
    let kept = check(cx, window, |window, cx| place(window, cx));
    assert!(kept.0 < px(-1000.));
    let row = check(cx, window, |window, _| {
        let first = (0..200).find(|row| window.try_find(cell(*row, 1)).is_some());
        first.expect("a row in sight") + 5
    });
    let reads = point_reads(&server).len();
    find_similar(cx, window, &server, row).await;
    let point = row as u64 + 1;
    act(cx, window, |window, cx| {
        assert_eq!(
            label(window, "similar-to"),
            format!("Similar to point {point}")
        );
        assert_eq!(ids(window, cx), ["2", "3", "4"]);
        assert_eq!(label(window, "result-rows"), "3 points");
        assert!(!shows(window, "similar-vector"), "one vector: no choice");
        let score = head(window, cx, "score");
        assert_eq!(score, ("column-head", 1usize).into(), "after the id");
        assert_eq!(
            window.find(score).description(),
            Some("Cosine: a higher score is closer.")
        );
    });
    let (connection, body) = searches(&server).pop().unwrap();
    assert_ne!(connection, tab_connection(&server), "the list stays open");
    assert_eq!(
        (&body["query"], &body["limit"], body.get("filter")),
        (&json!(point), &json!(20), None)
    );

    // The order is the score's, and the score is no key of the payload.
    let score = check(cx, window, |window, cx| head(window, cx, "score"));
    act(cx, window, |window, cx| {
        window.right_click(score, cx);
        window.render_frame(cx);
    });
    act(cx, window, |window, _| {
        assert_eq!(
            window.find("menu-sort-ascending").description(),
            Some("Similar points come in the order of their score.")
        );
        assert_eq!(window.find("menu-filter").disabled(), Some(true));
        assert_eq!(
            window.find("menu-filter").description(),
            Some("The score is not in the payload.")
        );
    });
    press(cx, window, "escape");
    let rank = check(cx, window, |window, cx| head(window, cx, "rank"));
    click_on(cx, window, rank);
    pause(cx).await;
    assert_eq!(searches(&server).len(), 1, "a head does not sort");

    find_similar(cx, window, &server, 2).await;
    assert_eq!(last_search(&server)["query"], json!(4));
    act(cx, window, |window, _| {
        assert_eq!(label(window, "similar-to"), "Similar to point 4");
    });

    click_on(cx, window, "similar-all");
    pause(cx).await;
    act(cx, window, |window, cx| {
        assert!(!shows(window, "similar-bar"));
        assert_eq!(place(window, cx), kept, "the same place in the same points");
        assert!(label(window, "result-rows").starts_with("200 points loaded"));
    });
    assert_eq!(point_reads(&server).len(), reads, "without a read");
    for _ in 0..10 {
        act(cx, window, |window, cx| {
            window.scroll("result-grid", ScrollDelta::Pixels(point_down()), cx);
            window.render_frame(cx);
        });
        pause(cx).await;
    }
    assert!(point_reads(&server).len() > reads, "more of it comes");
}

fn point_down() -> gpui_kit::Point<gpui_kit::Pixels> {
    point(px(0.), px(-4000.))
}

/// Results and Exact go with the next `↵` or Run; a number out of range sends nothing.
#[gpui_kit::test]
async fn results_and_exact_wait_for_enter_or_run(cx: &mut TestAppContext) {
    let server = Server::start(30);
    let (window, _saved) = products(cx, &server).await;
    find_similar(cx, window, &server, 0).await;
    click_on(cx, window, "similar-exact");
    results(cx, window, "5");
    pause(cx).await;
    assert_eq!(searches(&server).len(), 1, "nothing is asked before Run");
    press(cx, window, "enter");
    search_after(cx, window, &server, 1).await;
    let body = last_search(&server);
    assert_eq!(body["limit"], json!(5));
    assert_eq!(body["params"]["exact"], json!(true));

    for wrong in ["0", "1001", "2.5", "many"] {
        results(cx, window, wrong);
        press(cx, window, "cmd-enter");
        pause(cx).await;
        act(cx, window, |window, _| {
            assert_eq!(
                label(window, "collection-problem"),
                "Results takes a whole number from 1 to 1,000.",
                "{wrong}"
            );
        });
    }
    assert_eq!(searches(&server).len(), 2);
    results(cx, window, "1,000");
    pause(cx).await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "collection-problem"), "typing takes it away")
    });
    press(cx, window, "cmd-enter");
    search_after(cx, window, &server, 2).await;
    assert_eq!(last_search(&server)["limit"], json!(1000));

    // The next search of the tab has them still.
    click_on(cx, window, "similar-all");
    find_similar(cx, window, &server, 0).await;
    let body = last_search(&server);
    assert_eq!(body["limit"], json!(1000));
    assert_eq!(body["params"]["exact"], json!(true));
}

/// The points of one search never show under the name of another: Results refused before the
/// next search was sent leaves none.
#[gpui_kit::test]
async fn a_search_refused_before_it_is_sent_shows_no_points_of_another(cx: &mut TestAppContext) {
    let server = Server::start(30);
    let (window, _saved) = products(cx, &server).await;
    find_similar(cx, window, &server, 0).await;
    let mut from = String::new();
    act(cx, window, |window, cx| from = ids(window, cx)[1].clone());
    results(cx, window, "many");
    press(cx, window, "enter");
    pause(cx).await;
    act(cx, window, |window, cx| {
        assert!(shows(window, "collection-problem"));
        assert!(
            !ids(window, cx).is_empty(),
            "the search shown is still this one"
        );
    });

    row_menu(cx, window, 1);
    click_on(cx, window, "menu-find-similar");
    pause(cx).await;
    act(cx, window, |window, cx| {
        let view = view(window, cx).read(cx);
        assert_eq!(
            view.similar_to().map(ToString::to_string),
            Some(from.clone())
        );
        assert!(view.shown_table().is_none());
        assert_eq!(
            label(window, "collection-problem"),
            "Results takes a whole number from 1 to 1,000."
        );
        assert!(!shows(window, "collection-load"));
    });
    assert_eq!(searches(&server).len(), 1);

    results(cx, window, "5");
    press(cx, window, "enter");
    search_after(cx, window, &server, 1).await;
    assert_eq!(last_search(&server)["query"].to_string(), from);
    act(cx, window, |window, cx| {
        assert!(!shows(window, "collection-problem"));
        assert!(!ids(window, cx).is_empty());
    });
}

/// Results starts at the collection's own limit when that is under 20.
#[gpui_kit::test]
async fn results_stay_within_the_limit_of_the_collection(cx: &mut TestAppContext) {
    let server = Server::with(30, |data| data.max_limit = Some(10));
    let (window, _saved) = products(cx, &server).await;
    find_similar(cx, window, &server, 0).await;
    assert_eq!(last_search(&server)["limit"], json!(10));
    results(cx, window, "11");
    press(cx, window, "enter");
    pause(cx).await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "collection-problem"),
            "Results takes a whole number from 1 to 10."
        );
    });
    assert_eq!(searches(&server).len(), 1);
}

/// The conditions of the list go with the search; those edited in it end with it and are not kept
/// in the workspace.
#[gpui_kit::test]
async fn conditions_of_a_search_end_with_it(cx: &mut TestAppContext) {
    let server = Server::start(300);
    let (window, _saved) = products(cx, &server).await;
    let reads = point_reads(&server).len();
    add_condition(cx, window, "ran", "0").await;
    read_after(cx, window, &server, reads).await;
    let rank = check(cx, window, |window, cx| head(window, cx, "rank"));
    let reads = point_reads(&server).len();
    click_on(cx, window, rank);
    read_after(cx, window, &server, reads).await;
    label_starting(cx, window, "points-left-out", "150 points").await;
    let record = |window: &Window, cx: &App| view(window, cx).read(cx).record(0);
    let kept = check(cx, window, |window, cx| record(window, cx));

    find_similar(cx, window, &server, 0).await;
    let of_rank = json!({ "key": "rank", "match": { "value": 0 } });
    assert_eq!(
        last_search(&server)["filter"],
        json!({ "must": [of_rank.clone()] })
    );
    act(cx, window, |window, _| {
        assert_eq!(label(window, ("point-chip", 0usize)), "rank = 0");
        assert!(!shows(window, "point-sort"), "the order is the score's");
        assert!(!shows(window, "points-left-out"));
    });
    let before = searches(&server).len();
    add_condition(cx, window, "n", "7").await;
    search_after(cx, window, &server, before).await;
    let of_n = json!({ "key": "n", "match": { "value": 7 } });
    assert_eq!(
        last_search(&server)["filter"],
        json!({ "must": [of_rank, of_n] })
    );
    act(cx, window, |window, cx| {
        assert!(shows_chip(window, 1));
        assert_eq!(record(window, cx), kept);
    });

    // Properties and Visualize go by the list's; back in Data, the search has its own again.
    click_on(cx, window, "page-visualize");
    act(cx, window, |window, _| assert!(!shows_chip(window, 1)));
    click_on(cx, window, "page-data");
    act(cx, window, |window, _| {
        assert!(shows_chip(window, 1));
        assert!(shows(window, "similar-bar"));
    });

    let reads = point_reads(&server).len();
    click_on(cx, window, "similar-all");
    pause(cx).await;
    act(cx, window, |window, cx| {
        assert_eq!(label(window, ("point-chip", 0usize)), "rank = 0");
        assert!(!shows_chip(window, 1));
        assert_eq!(label(window, "point-sort"), "rank ascending");
        assert!(label(window, "points-left-out").starts_with("150 points"));
        assert_eq!(record(window, cx), kept);
    });
    assert_eq!(point_reads(&server).len(), reads);
}

fn shows_chip(window: &Window, ix: usize) -> bool {
    window.try_find(("point-chip", ix)).is_some()
}

/// The filter of the list changed in Visualize while a search was in Data: All Points reads it.
#[gpui_kit::test]
async fn the_list_reads_again_when_its_filter_changed_meanwhile(cx: &mut TestAppContext) {
    let server = Server::start(300);
    let (window, _saved) = products(cx, &server).await;
    find_similar(cx, window, &server, 0).await;
    click_on(cx, window, "page-visualize");
    let reads = point_reads(&server).len();
    add_condition(cx, window, "ran", "0").await;
    pause(cx).await;
    assert_eq!(point_reads(&server).len(), reads, "Visualize waits for Run");
    click_on(cx, window, "page-data");
    act(cx, window, |window, _| assert!(!shows_chip(window, 0)));
    click_on(cx, window, "similar-all");
    read_after(cx, window, &server, reads).await;
    assert_eq!(
        last_read(&server)["filter"],
        json!({ "must": [{ "key": "rank", "match": { "value": 0 } }] })
    );
}

/// A Run of the list stopped by a search goes on with All Points.
#[gpui_kit::test]
async fn a_read_the_search_stopped_runs_again_with_all_points(cx: &mut TestAppContext) {
    let server = Server::start(30);
    let (window, _saved) = products(cx, &server).await;
    server.set(HANGS);
    press(cx, window, "cmd-enter");
    settle(cx, window, "the second read", |_, _| server.reads() == 2).await;
    find_similar(cx, window, &server, 0).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "3 points");
        assert_eq!(window.find("cancel").disabled(), Some(true));
    });
    server.set(ANSWERS);
    click_on(cx, window, "similar-all");
    label_starting(cx, window, "result-rows", "30 points").await;
    settle(cx, window, "the read", |_, _| server.reads() == 3).await;
}

/// With several vectors the bar offers them, the first one first; a point without the one chosen
/// says so, and the choice stays for the next search of the tab.
#[gpui_kit::test]
async fn several_vectors_are_a_choice_and_a_missing_one_says_so(cx: &mut TestAppContext) {
    let server = Server::answering(
        30,
        |data| {
            data.vectors = json!({
                "text": { "size": 4, "distance": "Dot" },
                "image": { "size": 3, "distance": "Euclid" }
            });
        },
        |seen| {
            let body = seen.json();
            let missing = body["using"] == "image" && body["query"] == json!(1);
            (seen.path.ends_with("/points/query") && missing).then(|| {
                refused(
                    404,
                    "Not found: Vector with name image for point 1 not found",
                )
            })
        },
    );
    let (window, _saved) = products(cx, &server).await;
    find_similar(cx, window, &server, 0).await;
    assert_eq!(last_search(&server)["using"], "text");
    act(cx, window, |window, _| {
        assert_eq!(label(window, "similar-vector"), "text");
    });

    click_on(cx, window, "similar-vector");
    settle(cx, window, "the vectors", |window, _| {
        shows(window, "similar-vector-menu")
    })
    .await;
    click_on(cx, window, ("similar-vector-item", 1usize));
    pause(cx).await;
    assert_eq!(searches(&server).len(), 1, "a choice waits for Run");
    act(cx, window, |window, _| {
        assert_eq!(label(window, "similar-vector"), "image");
    });
    press(cx, window, "cmd-enter");
    let refusal = "Point 1 has no image vector. Choose another vector.";
    label_starting(cx, window, "collection-problem", refusal).await;
    act(cx, window, |window, _| {
        assert!(!shows(window, "result-grid"), "no points of another vector");
        assert!(shows(window, "similar-bar"));
        assert!(!shows(window, "collection-load"));
    });

    click_on(cx, window, "similar-all");
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "30 points");
        assert!(!shows(window, "collection-problem"));
    });
    find_similar(cx, window, &server, 1).await;
    assert_eq!(last_search(&server)["using"], "image");
    act(cx, window, |window, cx| {
        let score = head(window, cx, "score");
        assert_eq!(
            window.find(score).description(),
            Some("Euclid: a lower score is closer.")
        );
    });
}

#[gpui_kit::test]
async fn a_collection_without_vectors_finds_no_similar_points(cx: &mut TestAppContext) {
    let server = Server::with(3, |data| data.vectors = json!({}));
    let (window, _saved) = products(cx, &server).await;
    row_menu(cx, window, 0);
    act(cx, window, |window, _| {
        assert_eq!(window.find("menu-find-similar").disabled(), Some(true));
        assert_eq!(
            window.find("menu-find-similar").description(),
            Some("This collection has no vectors.")
        );
    });
}

/// A point deleted since the read; the list is still there behind All Points.
#[gpui_kit::test]
async fn a_point_gone_since_the_read_is_not_searched_from(cx: &mut TestAppContext) {
    let server = Server::answering(
        3,
        |_| {},
        |seen| {
            let of = seen.path.ends_with("/points/query");
            of.then(|| refused(404, "Not found: No point with id 1 found"))
        },
    );
    let (window, _saved) = products(cx, &server).await;
    find_similar(cx, window, &server, 0).await;
    act(cx, window, |window, _| {
        assert_eq!(
            label(window, "collection-problem"),
            "Point 1 is no longer in this collection."
        );
        assert!(!shows(window, "collection-gone"));
    });
    click_on(cx, window, "similar-all");
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "3 points");
    });
}

#[gpui_kit::test]
async fn a_point_alone_has_nothing_to_compare(cx: &mut TestAppContext) {
    let server = Server::answering(
        1,
        |_| {},
        |seen| {
            let of = seen.path.ends_with("/points/query");
            of.then(|| ok(r#"{"points":[]}"#))
        },
    );
    let (window, _saved) = products(cx, &server).await;
    find_similar(cx, window, &server, 0).await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "data-empty"), "No other point to compare.");
        assert_eq!(label(window, "result-rows"), "0 points");
    });
}

/// `⌘.` ends a search that waits, over its own connection; the list goes on.
#[gpui_kit::test]
async fn cancel_stops_a_search_and_not_the_list(cx: &mut TestAppContext) {
    let server = Server::answering(
        1200,
        |_| {},
        |seen| {
            let of = seen.path.ends_with("/points/query");
            of.then_some(Reply::Hang)
        },
    );
    let (window, _saved) = products(cx, &server).await;
    row_menu(cx, window, 0);
    click_on(cx, window, "menu-find-similar");
    settle(cx, window, "the search", |window, _| {
        searches(&server).len() == 1 && shows(window, "collection-waiting")
    })
    .await;
    act(cx, window, |window, _| {
        assert!(shows(window, "similar-bar"));
        assert_ne!(window.find("cancel").disabled(), Some(true));
    });
    press(cx, window, "cmd-.");
    label_starting(cx, window, "collection-cancelled", "Cancelled after").await;
    let reads = point_reads(&server).len();
    click_on(cx, window, "similar-all");
    label_starting(cx, window, "result-rows", "200 points loaded").await;
    for _ in 0..10 {
        act(cx, window, |window, cx| {
            window.scroll("result-grid", ScrollDelta::Pixels(point_down()), cx);
            window.render_frame(cx);
        });
        pause(cx).await;
    }
    assert!(
        point_reads(&server).len() > reads,
        "the list was not closed"
    );
}

/// Reopened, the tab shows its list.
#[gpui_kit::test]
async fn a_search_does_not_come_back_with_the_tab(cx: &mut TestAppContext) {
    let server = Server::start(3);
    let dir = empty_dir();
    let saved = store(&[("vectors", &server.url())]);
    start(cx, &saved, Some(workspace(&dir)));
    let window = open_window(cx);
    list(cx, window).await;
    double_click(cx, window, &["vectors", "products"]);
    label_starting(cx, window, "result-rows", "3 points").await;
    find_similar(cx, window, &server, 0).await;
    let window = again(cx, window, &dir).await;
    act(cx, window, |window, _| {
        assert_eq!(tabs(window), ["products"]);
        assert!(!shows(window, "similar-bar"));
        assert!(shows(window, "collection-load"));
    });
    press(cx, window, "cmd-enter");
    label_starting(cx, window, "result-rows", "3 points").await;
    assert_eq!(searches(&server).len(), 1);
}

/// The value panel shows the point of a result, as it does in the list.
#[gpui_kit::test]
async fn a_result_shows_its_point_in_the_value_panel(cx: &mut TestAppContext) {
    let server = Server::start(30);
    let (window, _saved) = products(cx, &server).await;
    find_similar(cx, window, &server, 0).await;
    act(cx, window, |window, cx| {
        window.click(cell(0, 1), cx);
        keys(window, &["space"], cx);
        window.render_frame(cx);
        window.click(cell(1, 0), cx);
        window.render_frame(cx);
    });
    label_starting(cx, window, "value-head", "Point 3").await;
    settle(cx, window, "the payload", |window, cx| {
        panel_text(window, cx).contains("\"p3\"")
    })
    .await;
    act(cx, window, |window, _| {
        assert_eq!(label(window, "result-rows"), "3 points");
    });
}
