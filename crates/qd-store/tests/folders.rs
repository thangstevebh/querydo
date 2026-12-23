//! Folders of connections in `connections.toml`.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use qd_core::ConnectionConfig;
use qd_store::{
    AddOptions, ConnectionId, ConnectionStore, FolderChoice, FolderId, Listing, MemorySecrets,
    Prompt, SecretError, SecretStore, SkippedKind, StoreError, Update,
};
use secrecy::SecretString;

fn store(name: &str) -> (ConnectionStore, PathBuf) {
    let dir = std::env::temp_dir().join(format!("qd-store-folders-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let secrets = Arc::new(MemorySecrets::default());
    (ConnectionStore::new(&dir, secrets), dir)
}

fn pg() -> ConnectionConfig {
    ConnectionConfig::from_url("postgres://qd@127.0.0.1/qd_test")
        .unwrap()
        .0
}

fn add(store: &ConnectionStore, name: &str, folder: FolderChoice) -> ConnectionId {
    let options = AddOptions {
        folder,
        ..AddOptions::default()
    };
    store
        .add(name, &pg(), options, None, Prompt::Never)
        .unwrap()
        .id
}

fn text(store: &ConnectionStore) -> String {
    fs::read_to_string(store.path()).unwrap()
}

fn path_of(listing: &Listing, folder: Option<FolderId>) -> String {
    let path = folder.map(|id| listing.folder_path(id)).unwrap_or_default();
    let names: Vec<&str> = path.iter().map(|folder| folder.name.as_str()).collect();
    names.join("/")
}

/// Every folder by its path, sorted.
fn folders(store: &ConnectionStore) -> Vec<String> {
    let listing = store.list().unwrap();
    let mut paths: Vec<String> = listing
        .folders
        .iter()
        .map(|folder| path_of(&listing, Some(folder.id)))
        .collect();
    paths.sort();
    paths
}

/// `<folder path>:<name>` of every connection, in file order.
fn placed(store: &ConnectionStore) -> Vec<String> {
    let listing = store.list().unwrap();
    listing
        .connections
        .iter()
        .map(|saved| format!("{}:{}", path_of(&listing, saved.folder), saved.name))
        .collect()
}

fn id_of(store: &ConnectionStore, path: &str) -> FolderId {
    let listing = store.list().unwrap();
    listing
        .folders
        .iter()
        .find(|folder| path_of(&listing, Some(folder.id)) == path)
        .unwrap_or_else(|| panic!("no folder {path}"))
        .id
}

#[test]
fn a_file_without_folders_lists_none() {
    let (store, _) = store("none");
    add(&store, "pg", FolderChoice::Top);
    let listing = store.list().unwrap();
    assert!(listing.folders.is_empty() && listing.skipped_folders.is_empty());
    assert_eq!(listing.connections[0].folder, None);
    let text = text(&store);
    assert!(!text.contains("folder"), "{text}");
}

#[test]
fn folders_are_written_above_the_connections() {
    let (store, _) = store("written");
    let before = add(&store, "top", FolderChoice::Top);
    let acme = store.add_folder("Acme", None).unwrap();
    let shop = store.add_folder("Shop", Some(acme.id)).unwrap();
    let inside = add(&store, "shop-prod", FolderChoice::Id(shop.id));

    let text = text(&store);
    let expected_folders = format!(
        "\n[[folders]]\nid = \"{}\"\nname = \"Acme\"\n\
         \n[[folders]]\nid = \"{}\"\nname = \"Shop\"\nparent = \"{}\"\n",
        acme.id, shop.id, acme.id
    );
    let at = text
        .find(&expected_folders)
        .unwrap_or_else(|| panic!("{text}"));
    assert!(text.find("version = 1").unwrap() < at, "{text}");
    assert!(at < text.find("[[connections]]").unwrap(), "{text}");
    assert!(
        text.contains(&format!("user = \"qd\"\nfolder = \"{}\"\n", shop.id)),
        "{text}"
    );

    let listing = store.list().unwrap();
    assert_eq!(listing.folders, [acme, shop.clone()]);
    assert_eq!(listing.folder(shop.id), Some(&shop));
    let in_folder = |id| {
        let mut all = listing.connections.iter();
        all.find(|saved| saved.id == id).unwrap().folder
    };
    assert_eq!(
        (in_folder(before), in_folder(inside)),
        (None, Some(shop.id))
    );
    assert_eq!(placed(&store), [":top", "Acme/Shop:shop-prod"]);
}

#[test]
fn an_empty_folder_stays() {
    let (store, _) = store("empty");
    store.add_folder("Acme", None).unwrap();
    assert_eq!(folders(&store), ["Acme"]);
    let id = id_of(&store, "Acme");
    store.remove_folder(id).unwrap();
    assert!(folders(&store).is_empty());
    assert!(!text(&store).contains("folders"));
    store.add_folder("Again", None).unwrap();
    assert_eq!(folders(&store), ["Again"]);
}

#[test]
fn names_are_checked_in_the_folder_they_are_in() {
    let (store, _) = store("names");
    let acme = store.add_folder("Acme", None).unwrap();
    let blue = store.add_folder("Bluebird", None).unwrap();
    store.add_folder("Shop", Some(acme.id)).unwrap();
    store.add_folder("Shop", Some(blue.id)).unwrap();
    let said = |error: StoreError| error.to_string();

    let before = text(&store);
    assert_eq!(
        said(store.add_folder("SHOP", Some(acme.id)).unwrap_err()),
        "the folder `Acme` already has a folder named `SHOP`"
    );
    assert_eq!(
        said(store.add_folder("acme", None).unwrap_err()),
        "the top level already has a folder named `acme`"
    );
    assert_eq!(
        said(store.add_folder("a/b", None).unwrap_err()),
        "the folder name must not hold `/`"
    );
    assert!(matches!(
        store.rename_folder(blue.id, "ACME"),
        Err(StoreError::FolderNameTaken { parent: None, .. })
    ));
    assert!(matches!(
        store.rename_folder(blue.id, ""),
        Err(StoreError::InvalidFolderName(_))
    ));
    let gone = FolderId::new();
    assert!(matches!(
        store.rename_folder(gone, "x"),
        Err(StoreError::FolderNotFound(id)) if id == gone
    ));
    assert!(matches!(
        store.add_folder("x", Some(gone)),
        Err(StoreError::FolderNotFound(id)) if id == gone
    ));
    assert_eq!(text(&store), before, "a refused change writes nothing");

    let renamed = store.rename_folder(acme.id, "ACME").unwrap();
    assert_eq!((renamed.id, renamed.name.as_str()), (acme.id, "ACME"));
    assert_eq!(
        folders(&store),
        ["ACME", "ACME/Shop", "Bluebird", "Bluebird/Shop"]
    );
}

#[test]
fn a_path_makes_the_folders_that_are_not_there() {
    let (store, _) = store("path");
    add(&store, "a", FolderChoice::Path("Acme/Shop"));
    add(&store, "b", FolderChoice::Path("acme/SHOP"));
    add(&store, "c", FolderChoice::Path("ACME/Blog"));
    assert_eq!(folders(&store), ["Acme", "Acme/Blog", "Acme/Shop"]);
    assert_eq!(
        placed(&store),
        ["Acme/Shop:a", "Acme/Shop:b", "Acme/Blog:c"]
    );

    let before = text(&store);
    for path in ["", "/", "Acme/", "/Acme", "Acme//x"] {
        let options = AddOptions {
            folder: FolderChoice::Path(path),
            ..AddOptions::default()
        };
        let error = store
            .add("d", &pg(), options, None, Prompt::Never)
            .unwrap_err();
        assert!(
            matches!(error, StoreError::InvalidFolderName(_)),
            "{path}: {error}"
        );
    }
    assert_eq!(text(&store), before);
}

/// Fails to write, as a locked keychain does.
struct NoWrites;

impl SecretStore for NoWrites {
    fn get(&self, _: &str, _: Prompt) -> Result<Option<SecretString>, SecretError> {
        Ok(None)
    }
    fn set(&self, _: &str, _: &SecretString, _: Prompt) -> Result<(), SecretError> {
        Err(SecretError::Other("locked".into()))
    }
    fn delete(&self, _: &str, _: Prompt) -> Result<(), SecretError> {
        Ok(())
    }
}

#[test]
fn a_connection_that_is_not_saved_leaves_no_folder() {
    let (store, dir) = store("unsaved");
    add(&store, "a", FolderChoice::Top);
    let before = text(&store);
    let options = AddOptions {
        folder: FolderChoice::Path("New/Folder"),
        ..AddOptions::default()
    };
    let error = store
        .add("A", &pg(), options, None, Prompt::Never)
        .unwrap_err();
    assert!(matches!(error, StoreError::NameTaken(_)), "{error}");

    let locked = ConnectionStore::new(&dir, Arc::new(NoWrites));
    let password = SecretString::from("x");
    let error = locked
        .add("b", &pg(), options, Some(&password), Prompt::Never)
        .unwrap_err();
    assert!(matches!(error, StoreError::Secret(_)), "{error}");
    assert_eq!(text(&store), before);
}

#[test]
fn update_moves_one_connection() {
    let (store, _) = store("update");
    add(&store, "a", FolderChoice::Path("Acme"));
    let to = |folder| Update {
        folder: Some(folder),
        ..Update::default()
    };
    let updated = store
        .update("a", to(FolderChoice::Path("Acme/Shop")), Prompt::Never)
        .unwrap();
    assert_eq!(updated.saved.folder, Some(id_of(&store, "Acme/Shop")));
    assert_eq!(placed(&store), ["Acme/Shop:a"]);
    let rename = Update {
        name: Some("b"),
        ..Update::default()
    };
    store.update("a", rename, Prompt::Never).unwrap();
    assert_eq!(placed(&store), ["Acme/Shop:b"], "a rename keeps the folder");
    store
        .update("b", to(FolderChoice::Top), Prompt::Never)
        .unwrap();
    assert_eq!(placed(&store), [":b"]);
    assert!(!text(&store).contains("folder = "));
    assert!(matches!(
        store.update("b", to(FolderChoice::Id(FolderId::new())), Prompt::Never),
        Err(StoreError::FolderNotFound(_))
    ));
    assert_eq!(folders(&store), ["Acme", "Acme/Shop"], "empty folders stay");
}

#[test]
fn a_folder_moves_with_all_in_it_and_back() {
    let (store, _) = store("move");
    add(&store, "a", FolderChoice::Path("Acme/Shop/Old"));
    let blue = store.add_folder("Bluebird", None).unwrap().id;
    let shop = id_of(&store, "Acme/Shop");
    let acme = id_of(&store, "Acme");
    let original = text(&store);

    let before = store.move_folder(shop, Some(blue)).unwrap();
    assert_eq!(before, Some(acme));
    assert_eq!(placed(&store), ["Bluebird/Shop/Old:a"]);
    store.move_folder(shop, before).unwrap();
    assert_eq!(text(&store), original);

    assert_eq!(store.move_folder(shop, None).unwrap(), Some(acme));
    assert_eq!(placed(&store), ["Shop/Old:a"]);
    assert_eq!(
        store.move_folder(shop, None).unwrap(),
        None,
        "staying is fine"
    );
}

#[test]
fn a_folder_does_not_move_into_itself_or_onto_a_name() {
    let (store, _) = store("move-refused");
    add(&store, "a", FolderChoice::Path("Acme/Shop/Old"));
    add(&store, "b", FolderChoice::Path("Bluebird/shop"));
    let before = text(&store);
    let acme = id_of(&store, "Acme");
    for inside in ["Acme", "Acme/Shop", "Acme/Shop/Old"] {
        let error = store
            .move_folder(acme, Some(id_of(&store, inside)))
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "the folder `Acme` cannot move into itself or a folder inside it",
            "{inside}"
        );
    }
    let error = store
        .move_folder(id_of(&store, "Acme/Shop"), Some(id_of(&store, "Bluebird")))
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "the folder `Bluebird` already has a folder named `Shop`"
    );
    assert!(matches!(
        store.move_folder(acme, Some(FolderId::new())),
        Err(StoreError::FolderNotFound(_))
    ));
    assert_eq!(text(&store), before);
}

#[test]
fn removing_a_folder_moves_what_is_inside_up() {
    let (store, _) = store("remove");
    add(&store, "crm", FolderChoice::Path("Acme"));
    let dev = add(&store, "shop-dev", FolderChoice::Path("Acme/Shop"));
    add(&store, "deep", FolderChoice::Path("Acme/Shop/Old"));
    let prod = add(&store, "shop-prod", FolderChoice::Path("Acme/Shop"));
    add(&store, "other", FolderChoice::Path("Acme/Old"));
    let shop = id_of(&store, "Acme/Shop");
    let inner = id_of(&store, "Acme/Shop/Old");

    let told = store.list().unwrap().folder_removal(shop).unwrap();
    let removal = store.remove_folder(shop).unwrap();
    assert_eq!(removal, told, "the app says beforehand what will happen");
    assert_eq!(removal.removed.name, "Shop");
    assert_eq!(removal.connections, [dev, prod], "directly inside only");
    assert_eq!(removal.folders.len(), 1);
    assert_eq!(removal.folders[0].id, inner);
    assert_eq!(removal.folders[0].name, "Old");
    assert_eq!(removal.folders[0].new_name.as_deref(), Some("Old 2"));

    assert_eq!(folders(&store), ["Acme", "Acme/Old", "Acme/Old 2"]);
    assert_eq!(
        placed(&store),
        [
            "Acme:crm",
            "Acme:shop-dev",
            "Acme/Old 2:deep",
            "Acme:shop-prod",
            "Acme/Old:other",
        ]
    );

    store.remove_folder(id_of(&store, "Acme")).unwrap();
    assert_eq!(folders(&store), ["Old", "Old 2"]);
    assert_eq!(
        placed(&store),
        [":crm", ":shop-dev", "Old 2:deep", ":shop-prod", "Old:other"]
    );
    assert!(matches!(
        store.remove_folder(shop),
        Err(StoreError::FolderNotFound(_))
    ));
    assert!(store.list().unwrap().folder_removal(shop).is_none());
}

#[test]
fn moved_connections_go_back_each_to_its_folder() {
    let (store, _) = store("undo");
    let a = add(&store, "a", FolderChoice::Path("Acme"));
    let b = add(&store, "b", FolderChoice::Top);
    let c = add(&store, "c", FolderChoice::Path("Bluebird/Old"));
    let stays = add(&store, "stays", FolderChoice::Path("Acme"));
    let shop = store.add_folder("Shop", None).unwrap().id;
    let original = text(&store);

    let moves = [(a, Some(shop)), (b, Some(shop)), (c, Some(shop))];
    let undo = store.move_connections(&moves).unwrap();
    assert_eq!(placed(&store), ["Shop:a", "Shop:b", "Shop:c", "Acme:stays"]);
    store.move_connections(&undo).unwrap();
    assert_eq!(text(&store), original);

    let moved = text(&store);
    let gone = ConnectionId::new();
    assert!(matches!(
        store.move_connections(&[(a, None), (gone, None)]),
        Err(StoreError::ConnectionNotFound(id)) if id == gone
    ));
    assert!(matches!(
        store.move_connections(&[(stays, None), (a, Some(FolderId::new()))]),
        Err(StoreError::FolderNotFound(_))
    ));
    assert_eq!(text(&store), moved, "all of them or none");
}

const ACME: &str = "6f0c0b8e-0000-4000-8000-000000000001";
const SHOP: &str = "6f0c0b8e-0000-4000-8000-000000000002";
const BLOG: &str = "6f0c0b8e-0000-4000-8000-000000000003";
const PG: &str = "0b6f3c1e-0000-4000-8000-000000000004";

fn folder_table(id: &str, name: &str, rest: &str) -> String {
    format!("[[folders]]\nid = \"{id}\"\nname = \"{name}\"\n{rest}\n")
}

fn connection_table(id: &str, name: &str, rest: &str) -> String {
    format!(
        "[[connections]]\nid = \"{id}\"\nname = \"{name}\"\nkind = \"postgres\"\nhost = \"h\"\n\
         {rest}\n"
    )
}

fn write(store: &ConnectionStore, tables: &[String]) {
    fs::write(
        store.path(),
        format!("version = 1\nenvironments = []\n\n{}", tables.join("")),
    )
    .unwrap();
}

#[test]
fn a_broken_folder_is_skipped_and_kept() {
    let (store, _) = store("broken");
    write(
        &store,
        &[
            folder_table("nope", "No id", ""),
            folder_table(ACME, "a/b", ""),
            folder_table(SHOP, "Shop", ""),
            folder_table(SHOP, "Again", "# kept\n"),
            connection_table(PG, "pg", &format!("folder = \"{ACME}\" # was Acme\n")),
        ],
    );
    let original = text(&store);
    let listing = store.list().unwrap();
    let why: Vec<(usize, SkippedKind, String)> = listing
        .skipped_folders
        .iter()
        .map(|skipped| (skipped.line, skipped.kind, skipped.to_string()))
        .collect();
    let folder = SkippedKind::Folder;
    assert_eq!(
        why,
        [
            (
                4,
                folder,
                "line 4: folder `No id`: `id` is not a UUID".to_owned()
            ),
            (
                8,
                folder,
                "line 8: folder `a/b`: the folder name must not hold `/`".to_owned()
            ),
            (
                16,
                folder,
                "line 16: folder `Again`: an earlier folder has this id".to_owned()
            ),
        ]
    );
    assert_eq!(listing.folders.len(), 1);
    assert_eq!(listing.connections[0].folder, None, "shown at the top");

    // A change that is not about the folder leaves the key, so a repaired folder has its
    // connection back.
    let rename = Update {
        name: Some("pg2"),
        ..Update::default()
    };
    store.update("pg", rename, Prompt::Never).unwrap();
    store.rename_folder(SHOP.parse().unwrap(), "Store").unwrap();
    let expected = original
        .replace("\"pg\"", "\"pg2\"")
        .replace("\"Shop\"", "\"Store\"");
    assert_eq!(text(&store), expected);
    fs::write(store.path(), expected.replace("a/b", "Acme")).unwrap();
    assert_eq!(placed(&store), ["Acme:pg2"]);
}

#[test]
fn a_folder_key_that_is_no_id_does_not_lose_the_connection() {
    let (store, _) = store("bad-key");
    write(
        &store,
        &[
            folder_table(ACME, "Acme", "parent = \"nope\"\n"),
            folder_table(SHOP, "Shop", "parent = 3\n"),
            connection_table(PG, "pg", "folder = \"nope\"\n"),
        ],
    );
    let listing = store.list().unwrap();
    assert!(listing.skipped.is_empty() && listing.skipped_folders.is_empty());
    assert_eq!(placed(&store), [":pg"]);
    assert_eq!(folders(&store), ["Acme", "Shop"]);
    store.add_folder("New", None).unwrap();
    let text = text(&store);
    for kept in ["parent = \"nope\"", "parent = 3", "folder = \"nope\""] {
        assert!(text.contains(kept), "{kept}: {text}");
    }
}

#[test]
fn folders_that_hold_each_other_stand_at_the_top() {
    let (store, _) = store("loop");
    let parent = |id: &str| format!("parent = \"{id}\"\n");
    write(
        &store,
        &[
            folder_table(ACME, "Acme", &parent(SHOP)),
            folder_table(SHOP, "Shop", &parent(ACME)),
            folder_table(BLOG, "Blog", &parent(SHOP)),
            connection_table(PG, "pg", &format!("folder = \"{BLOG}\"\n")),
        ],
    );
    let original = text(&store);
    assert_eq!(folders(&store), ["Acme", "Shop", "Shop/Blog"]);
    assert_eq!(placed(&store), ["Shop/Blog:pg"]);
    assert_eq!(text(&store), original);

    // What the app shows is what moves: Shop does not follow Acme into Blog's loop.
    let [acme, shop, blog] = [ACME, SHOP, BLOG].map(|id| id.parse::<FolderId>().unwrap());
    store.move_folder(acme, Some(shop)).unwrap();
    assert_eq!(folders(&store), ["Shop", "Shop/Acme", "Shop/Blog"]);
    assert!(matches!(
        store.move_folder(shop, Some(blog)),
        Err(StoreError::FolderInsideItself(_))
    ));
}

#[test]
fn a_folder_of_a_loop_can_be_removed() {
    let (store, _) = store("loop-remove");
    write(
        &store,
        &[
            folder_table(ACME, "Acme", &format!("parent = \"{SHOP}\"\n")),
            folder_table(SHOP, "Shop", &format!("parent = \"{ACME}\"\n")),
            connection_table(PG, "pg", &format!("folder = \"{ACME}\"\n")),
        ],
    );
    store.remove_folder(ACME.parse().unwrap()).unwrap();
    assert_eq!(folders(&store), ["Shop"]);
    assert_eq!(placed(&store), [":pg"]);
}

#[test]
fn folders_written_another_way_are_refused() {
    let (store, _) = store("shape");
    for (line, problem) in [("folders = 3", true), ("folders = []", false)] {
        fs::write(store.path(), format!("version = 1\n{line}\n")).unwrap();
        match store.list() {
            Err(StoreError::Invalid { line, message, .. }) => {
                assert!(problem, "{message}");
                assert_eq!(line, 2);
                assert!(message.contains("[[folders]]"), "{message}");
            }
            Ok(_) => assert!(!problem, "{line}"),
            Err(error) => panic!("{error}"),
        }
    }
    store.add_folder("Acme", None).unwrap();
    assert_eq!(folders(&store), ["Acme"]);
}

#[test]
fn keys_and_comments_of_others_stay() {
    let (store, _) = store("unknown");
    write(
        &store,
        &[
            folder_table(ACME, "Acme", "icon = \"star\" # from a newer querydo\n"),
            "# the shop\n".to_owned(),
            folder_table(SHOP, "Shop", ""),
            connection_table(PG, "pg", "# a note\nsort = 3\n"),
        ],
    );
    let acme: FolderId = ACME.parse().unwrap();
    store.rename_folder(acme, "ACME Corp").unwrap();
    store
        .move_folder(SHOP.parse().unwrap(), Some(acme))
        .unwrap();
    let moved = store
        .move_connections(&[(PG.parse().unwrap(), Some(acme))])
        .unwrap();
    assert_eq!(moved, [(PG.parse().unwrap(), None)]);
    let text = text(&store);
    for kept in [
        "icon = \"star\" # from a newer querydo",
        "# the shop\n[[folders]]",
        "# a note\nsort = 3",
    ] {
        assert!(text.contains(kept), "{kept}: {text}");
    }
    assert_eq!(placed(&store), ["ACME Corp:pg"]);
}

#[test]
fn five_hundred_connections_in_fifty_folders() {
    let (store, _) = store("many");
    let id = |kind: u32, number: u32| format!("{kind:08x}-0000-4000-8000-{number:012x}");
    let mut tables = Vec::new();
    for number in 0..50 {
        let parent = if number < 10 {
            String::new()
        } else {
            format!("parent = \"{}\"\n", id(1, number % 10))
        };
        tables.push(folder_table(&id(1, number), &format!("f{number}"), &parent));
    }
    for number in 0..500 {
        let folder = format!("folder = \"{}\"\n", id(1, number % 50));
        tables.push(connection_table(
            &id(2, number),
            &format!("c{number}"),
            &folder,
        ));
    }
    write(&store, &tables);

    let start = Instant::now();
    let listing = store.list().unwrap();
    let read = start.elapsed();
    assert_eq!(
        (listing.folders.len(), listing.connections.len()),
        (50, 500)
    );
    let everything: Vec<(ConnectionId, Option<FolderId>)> = listing
        .connections
        .iter()
        .map(|saved| (saved.id, None))
        .collect();
    let original = text(&store);
    let start = Instant::now();
    let undo = store.move_connections(&everything).unwrap();
    let moved = start.elapsed();
    assert!(
        store
            .list()
            .unwrap()
            .connections
            .iter()
            .all(|c| c.folder.is_none())
    );
    store.move_connections(&undo).unwrap();
    assert_eq!(text(&store), original);
    // Far above what a debug build takes; a quadratic slip would go over it.
    let cap = Duration::from_secs(5);
    assert!(read < cap && moved < cap, "read {read:?}, move {moved:?}");
}

#[test]
fn programs_at_once_make_one_folder_for_one_path() {
    let (store, dir) = store("at-once");
    drop(store);
    let threads: Vec<_> = (0..8)
        .map(|number| {
            let dir = dir.clone();
            thread::spawn(move || {
                let store = ConnectionStore::new(dir, Arc::new(MemorySecrets::default()));
                add(
                    &store,
                    &format!("c{number}"),
                    FolderChoice::Path("Acme/Shop"),
                );
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    let store = ConnectionStore::new(dir, Arc::new(MemorySecrets::default()));
    assert_eq!(folders(&store), ["Acme", "Acme/Shop"]);
    assert_eq!(placed(&store).len(), 8);
}
