//! About querydo: the version, the commit and the day of the build, and the notices of the
//! libraries inside the packaged app.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use gpui_kit::*;
use rust_i18n::t;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const COMMIT: &str = env!("QD_COMMIT");
pub const BUILT: &str = env!("QD_BUILD_DATE");

/// Made from `assets/icon/querydo.svg` by `scripts/make-icon.sh`: 128 px, drawn at 64 pt.
const ICON_PNG: &[u8] = include_bytes!("../assets/icon/about.png");

/// Written by `scripts/notices.sh` into `querydo.app` and into the `.deb`.
pub const LICENSES: &str = "THIRD_PARTY_LICENSES.html";

pub fn version_line() -> String {
    if cfg!(debug_assertions) {
        t!("about.version_debug", version = VERSION, commit = COMMIT).into()
    } else {
        t!("about.version", version = VERSION, commit = COMMIT).into()
    }
}

pub fn built_line() -> String {
    let machine = match (cfg!(target_os = "linux"), cfg!(target_arch = "aarch64")) {
        (true, true) => t!("about.linux_arm64"),
        (true, false) => t!("about.linux_x86_64"),
        (false, true) => t!("about.apple_silicon"),
        (false, false) => t!("about.intel"),
    };
    t!("about.built", date = BUILT, machine = machine).into()
}

/// The app icon above the name.
pub fn icon() -> Arc<Image> {
    static ICON: LazyLock<Arc<Image>> =
        LazyLock::new(|| Arc::new(Image::from_bytes(ImageFormat::Png, ICON_PNG.to_vec())));
    ICON.clone()
}

/// The notices of the running app; none when it runs from `target/` (debug build).
pub fn licenses_file() -> Option<PathBuf> {
    licenses_beside(&std::env::current_exe().ok()?)
}

/// `querydo.app/Contents/MacOS/querydo` finds `Contents/Resources/THIRD_PARTY_LICENSES.html`, and
/// `/usr/bin/querydo` of the `.deb` finds `/usr/share/querydo/THIRD_PARTY_LICENSES.html`. Not under
/// `/usr/share/doc`: minimal systems leave that folder out when installing.
fn licenses_beside(exe: &Path) -> Option<PathBuf> {
    let file = exe.parent()?.parent()?.join(NOTICES_FOLDER).join(LICENSES);
    file.is_file().then_some(file)
}

#[cfg(not(target_os = "linux"))]
const NOTICES_FOLDER: &str = "Resources";
#[cfg(target_os = "linux")]
const NOTICES_FOLDER: &str = "share/querydo";

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        BUILT, COMMIT, ICON_PNG, LICENSES, NOTICES_FOLDER, VERSION, built_line, licenses_beside,
        version_line,
    };

    /// Inside querydo.app on macOS; under /usr/share/querydo beside /usr/bin on Linux.
    #[test]
    fn the_notices_are_found_inside_the_app_only() {
        let root = std::env::temp_dir().join(format!("qd-about-{}", std::process::id()));
        let (contents, bin) = if cfg!(target_os = "linux") {
            (root.join("usr"), "bin")
        } else {
            (root.join("querydo.app").join("Contents"), "MacOS")
        };
        let folder = contents.join(NOTICES_FOLDER);
        std::fs::create_dir_all(contents.join(bin)).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        let exe = contents.join(bin).join("querydo");
        assert_eq!(licenses_beside(&exe), None, "no file yet");
        std::fs::write(folder.join(LICENSES), "<html></html>").unwrap();
        assert_eq!(licenses_beside(&exe), Some(folder.join(LICENSES)));
        assert_eq!(licenses_beside(Path::new("querydo")), None, "no parent");
        assert_eq!(
            licenses_beside(&root.join("target").join("debug").join("querydo")),
            None
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_icon_is_a_png_of_128_px() {
        assert_eq!(&ICON_PNG[..8], b"\x89PNG\r\n\x1a\n");
        let side = |at: usize| u32::from_be_bytes(ICON_PNG[at..at + 4].try_into().unwrap());
        assert_eq!((side(16), side(20)), (128, 128));
    }

    #[test]
    fn the_lines_say_the_version_and_the_build() {
        assert!(COMMIT.len() >= 7 || COMMIT == "unknown", "{COMMIT}");
        assert_eq!(BUILT.len(), 10, "{BUILT}");
        let version = version_line();
        assert!(version.starts_with(&format!("Version {VERSION} ({COMMIT}")));
        assert_eq!(
            version.ends_with(", debug build)"),
            cfg!(debug_assertions),
            "{version}"
        );
        let machine = match (cfg!(target_os = "linux"), cfg!(target_arch = "aarch64")) {
            (true, true) => "Linux on arm64",
            (true, false) => "Linux on x86_64",
            (false, true) => "Apple silicon Macs",
            (false, false) => "Intel Macs",
        };
        assert_eq!(built_line(), format!("Built {BUILT} for {machine}"));
    }
}
