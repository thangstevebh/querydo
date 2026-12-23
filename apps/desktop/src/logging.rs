//! `tracing` into `<data dir>/logs/querydo.<date>.log`, a file a day. Logs never hold SQL, cell
//! values or passwords.

use std::fs::DirBuilder;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;

use tracing_appender::rolling::{Builder, Rotation};

/// Two weeks of files; older ones are deleted when a new day starts.
const KEEP_FILES: usize = 14;

/// Without a data directory the app runs without a log.
pub fn init() -> Option<PathBuf> {
    let dir = qd_store::data_dir().ok()?.join("logs");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .ok()?;
    let appender = Builder::new()
        .rotation(Rotation::DAILY)
        .filename_prefix("querydo")
        .filename_suffix("log")
        .max_log_files(KEEP_FILES)
        .build(&dir)
        .ok()?;
    tracing_subscriber::fmt()
        .with_writer(appender)
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .try_init()
        .ok()?;
    if log::set_logger(&FromLog).is_ok() {
        log::set_max_level(log::LevelFilter::Warn);
    }
    Some(dir)
}

/// GPUI and wgpu report through `log`: a window that shows nothing on Linux says why only there.
/// Other crates are left out, so a driver's notice with SQL in it never reaches the file.
struct FromLog;

impl log::Log for FromLog {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Warn
            && ["gpui", "wgpu", "naga"]
                .iter()
                .any(|name| metadata.target().starts_with(name))
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let target = record.target();
        let message = record.args();
        if record.level() == log::Level::Error {
            tracing::error!(target: "log", "{target}: {message}");
        } else {
            tracing::warn!(target: "log", "{target}: {message}");
        }
    }

    fn flush(&self) {}
}
