//! Choose… of the connection dialog, Import CSV… and Export Tables: the macOS open panel starts in
//! a folder, as `~/.ssh` for the key file, and takes only some file types, as `.csv`, or only
//! folders. gpui's panel opens where it was last, `~/.ssh` is a hidden folder in it, and it takes
//! any file.

use std::path::{Path, PathBuf};

use gpui_kit::*;

/// Set by [`crate::run`]. Tests have no panel to show, and take gpui's.
pub struct NativePanel;

impl Global for NativePanel {}

#[derive(Clone, Copy)]
enum Wanted {
    /// Of these extensions, or any when empty. gpui's own dialog, the one of Linux, takes no
    /// extensions.
    File(#[cfg_attr(not(target_os = "macos"), allow(dead_code))] &'static [&'static str]),
    Folder,
}

/// The file chosen; `None` on Cancel. `extensions`: the files the panel enables, all when
/// empty.
pub fn choose_file(
    start: Option<PathBuf>,
    extensions: &'static [&'static str],
    cx: &mut App,
) -> Task<Option<PathBuf>> {
    choose(start, Wanted::File(extensions), cx)
}

/// The folder chosen, which the panel can make too; `None` on Cancel.
pub fn choose_folder(start: Option<PathBuf>, cx: &mut App) -> Task<Option<PathBuf>> {
    choose(start, Wanted::Folder, cx)
}

fn choose(start: Option<PathBuf>, wanted: Wanted, cx: &mut App) -> Task<Option<PathBuf>> {
    #[cfg(target_os = "macos")]
    if cx.has_global::<NativePanel>() {
        let (done, chosen) = tokio::sync::oneshot::channel();
        cx.foreground_executor()
            .spawn(async move { macos::open(start, wanted, done) })
            .detach();
        return cx
            .background_executor()
            .spawn(async move { chosen.await.ok().flatten() });
    }
    let _ = start;
    let folder = matches!(wanted, Wanted::Folder);
    let chosen = cx.prompt_for_paths(PathPromptOptions {
        files: !folder,
        directories: folder,
        multiple: false,
        prompt: None,
    });
    cx.background_executor().spawn(async move {
        match chosen.await {
            Ok(Ok(Some(paths))) => paths.into_iter().next(),
            _ => None,
        }
    })
}

/// The folder of the file in the field, when it is there; else `fallback`.
pub fn start_folder(typed: &str, fallback: Option<PathBuf>) -> Option<PathBuf> {
    let typed = typed.trim();
    let folder = (!typed.is_empty())
        .then(|| qd_core::expand_home(Path::new(typed)))
        .and_then(|path| path.parent().map(Path::to_owned))
        .filter(|folder| folder.is_dir());
    folder.or(fallback.filter(|folder| folder.is_dir()))
}

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::Cell;
    use std::path::PathBuf;

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::{class, msg_send};
    use objc2_app_kit::{NSModalResponse, NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{NSArray, NSString, NSURL};
    use objc2_uniform_type_identifiers::UTType;
    use tokio::sync::oneshot;

    use super::Wanted;

    /// On the main thread, outside any GPUI update, as gpui opens its own panel.
    pub fn open(start: Option<PathBuf>, wanted: Wanted, done: oneshot::Sender<Option<PathBuf>>) {
        // AppKit can return nil here despite the binding's nonnull, as gpui notes.
        let panel: Option<Retained<NSOpenPanel>> =
            unsafe { msg_send![class!(NSOpenPanel), openPanel] };
        let Some(panel) = panel else {
            let _ = done.send(None);
            return;
        };
        let (folder, extensions) = match wanted {
            Wanted::File(extensions) => (false, extensions),
            Wanted::Folder => (true, &[][..]),
        };
        panel.setCanChooseFiles(!folder);
        panel.setCanChooseDirectories(folder);
        panel.setCanCreateDirectories(folder);
        panel.setAllowsMultipleSelection(false);
        let types: Vec<Retained<UTType>> = extensions
            .iter()
            .filter_map(|extension| {
                UTType::typeWithFilenameExtension(&NSString::from_str(extension))
            })
            .collect();
        if !types.is_empty() {
            panel.setAllowedContentTypes(&NSArray::from_retained_slice(&types));
        }
        if let Some(start) = start {
            let folder = NSURL::fileURLWithPath_isDirectory(
                &NSString::from_str(&start.to_string_lossy()),
                true,
            );
            panel.setDirectoryURL(Some(&folder));
        }
        let done = Cell::new(Some(done));
        let handler = RcBlock::new({
            let panel = panel.clone();
            move |response: NSModalResponse| {
                let Some(done) = done.take() else {
                    return;
                };
                let chosen = (response == NSModalResponseOK)
                    .then(|| panel.URL())
                    .flatten()
                    .and_then(|url| url.path())
                    .map(|path| PathBuf::from(path.to_string()));
                let _ = done.send(chosen);
            }
        });
        panel.beginWithCompletionHandler(&handler);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::start_folder;

    #[test]
    fn the_panel_starts_by_the_file_typed() {
        let dir = std::env::temp_dir().join(format!("qd-file-panel-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let typed = dir.join("id_ed25519").display().to_string();
        assert_eq!(start_folder(&typed, None), Some(dir.clone()));
        assert_eq!(
            start_folder("/no/such/folder/key", Some(dir.clone())),
            Some(dir.clone())
        );
        assert_eq!(start_folder("  ", Some(dir.join("gone"))), None);
        assert_eq!(start_folder("", None), None);
        fs::remove_dir_all(&dir).unwrap();
    }
}
