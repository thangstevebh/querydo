use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use qd_core::{Column, Row};
use qd_engine::{RowSink, Written};

use crate::gzip::Gzip;

/// How the rows of an export lie on the disk, whatever their format.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FileOptions {
    /// Compresses each file; the names end in `.gz`.
    pub gzip: bool,
    /// Starts another file after this many rows: `orders-001.csv`, `orders-002.csv`… Each one
    /// reads on its own, with its header line or its closed array, and the first has its number
    /// even when it is the only one.
    pub split_rows: Option<NonZeroU64>,
}

impl FileOptions {
    /// `path`, with `.gz` after it when these compress and it has none.
    pub fn path(&self, path: &Path) -> PathBuf {
        if !self.gzip || is_gzip_name(path) {
            return path.to_owned();
        }
        let mut name = path.as_os_str().to_owned();
        name.push(".gz");
        PathBuf::from(name)
    }

    /// The file of this number, from 1, that an export to `path` writes. Without
    /// [`split_rows`](Self::split_rows) there is one, whatever the number.
    pub fn file(&self, path: &Path, number: u64) -> PathBuf {
        let path = self.path(path);
        match self.split_rows {
            Some(_) => numbered(&path, number),
            None => path,
        }
    }
}

/// `orders.csv.gz`: what a name says of its file when nothing else does.
pub fn is_gzip_name(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("gz"))
}

/// `orders` and `.csv.gz`: the number of a file goes between them.
fn around_number(path: &Path) -> (OsString, OsString) {
    let cut = |path: &Path| {
        let stem = path.file_stem().unwrap_or_default().to_owned();
        let mut extension = OsString::new();
        if let Some(own) = path.extension() {
            extension.push(".");
            extension.push(own);
        }
        (stem, extension)
    };
    let (stem, extension) = cut(path);
    if !is_gzip_name(path) {
        return (stem, extension);
    }
    let (stem, mut inner) = cut(Path::new(&stem));
    inner.push(extension);
    (stem, inner)
}

fn numbered(path: &Path, number: u64) -> PathBuf {
    let (mut name, extension) = around_number(path);
    name.push(format!("-{number:03}"));
    name.push(extension);
    path.with_file_name(name)
}

/// The files there now that an export to each of `paths` would replace, or, when it splits, that
/// an earlier one left under the same numbered names.
pub fn existing_files(paths: &[PathBuf], options: FileOptions) -> io::Result<Vec<PathBuf>> {
    let mut folders: HashMap<PathBuf, Vec<String>> = HashMap::new();
    let mut found = Vec::new();
    for path in paths {
        let path = options.path(path);
        if options.split_rows.is_none() {
            if is_there(&path)? {
                found.push(path);
            }
            continue;
        }
        let folder = match path.parent() {
            Some(folder) if !folder.as_os_str().is_empty() => folder.to_owned(),
            _ => PathBuf::from("."),
        };
        if !folders.contains_key(&folder) {
            folders.insert(folder.clone(), names_in(&folder)?);
        }
        let (stem, extension) = around_number(&path);
        let fold = |text: &OsStr| text.to_string_lossy().to_lowercase();
        let (stem, extension) = (fold(&stem) + "-", fold(&extension));
        let mut numbers: Vec<u64> = folders[&folder]
            .iter()
            .filter_map(|name| name.strip_prefix(&stem)?.strip_suffix(&extension))
            .filter(|digits| digits.len() >= 3 && digits.bytes().all(|b| b.is_ascii_digit()))
            .filter_map(|digits| digits.parse().ok())
            .collect();
        numbers.sort_unstable();
        numbers.dedup();
        for number in numbers {
            // The disk has the last word on names that differ only in case.
            let path = numbered(&path, number);
            if is_there(&path)? {
                found.push(path);
            }
        }
    }
    Ok(found)
}

fn is_there(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn names_in(folder: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    entries
        .map(|entry| Ok(entry?.file_name().to_string_lossy().to_lowercase()))
        .collect()
}

/// The output of one export: a file, or numbered files, each written through a temporary one
/// beside it, so they appear together once the writing is done, and files of the same names stay
/// as they were when it is given up. Dropped without [`finish`](Self::finish), it removes the
/// temporary files.
pub struct FileOutput {
    path: PathBuf,
    split_rows: Option<NonZeroU64>,
    files: Arc<Mutex<Files>>,
}

struct Files {
    path: PathBuf,
    options: FileOptions,
    parts: Vec<Part>,
    /// Writes the last of `parts`.
    open: Option<Encoder<Counted<File>>>,
    /// The last of `parts` has the rows of a result.
    begun: bool,
    temp: TempFiles,
    written: Arc<Written>,
}

struct Part {
    temp: PathBuf,
    path: PathBuf,
}

/// The temporary files not yet renamed, of one export or of several. A clone can remove them
/// from elsewhere, e.g. a signal handler on a forced exit; no new one is made after that.
#[derive(Clone)]
pub struct TempFiles(Arc<Mutex<Option<HashSet<PathBuf>>>>);

impl Default for TempFiles {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Some(HashSet::new()))))
    }
}

impl TempFiles {
    pub fn remove(&self) {
        for path in lock(&self.0).take().into_iter().flatten() {
            let _ = fs::remove_file(path);
        }
    }

    fn create(&self, path: &Path) -> io::Result<File> {
        let mut paths = lock(&self.0);
        let Some(paths) = paths.as_mut() else {
            return Err(gone());
        };
        // Same permissions as a shell's `>`: 0666 less the umask.
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        paths.insert(path.to_owned());
        Ok(file)
    }

    /// Nothing to do when it is gone already. Here and in `rename` the lock is held until the
    /// file has gone: a forced exit ends the process after `remove`, and would leave a file that
    /// is off the list and still there.
    fn remove_one(&self, path: &Path) -> io::Result<()> {
        let mut paths = lock(&self.0);
        match paths.as_mut().is_some_and(|paths| paths.remove(path)) {
            true => fs::remove_file(path),
            false => Ok(()),
        }
    }

    fn rename(&self, path: &Path, to: &Path) -> io::Result<()> {
        let mut paths = lock(&self.0);
        if !paths.as_mut().is_some_and(|paths| paths.remove(path)) {
            return Err(gone());
        }
        fs::rename(path, to).inspect_err(|_| {
            let _ = fs::remove_file(path);
        })
    }
}

impl FileOutput {
    pub fn create(path: &Path) -> io::Result<Self> {
        Self::open(
            path,
            FileOptions::default(),
            TempFiles::default(),
            Arc::default(),
        )
    }

    /// The first file is made here, so a folder that cannot be written to is known before the
    /// export starts.
    pub fn open(
        path: &Path,
        options: FileOptions,
        temp: TempFiles,
        written: Arc<Written>,
    ) -> io::Result<Self> {
        let path = options.path(path);
        let mut files = Files {
            path: path.clone(),
            options,
            parts: Vec::new(),
            open: None,
            begun: false,
            temp,
            written,
        };
        files.next()?;
        Ok(Self {
            path,
            split_rows: options.split_rows,
            files: Arc::new(Mutex::new(files)),
        })
    }

    /// The file it becomes, or the name the numbers of several go into.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A new handle on the file being written; writes through every handle land in order.
    pub fn writer(&self) -> FileWriter {
        FileWriter(Arc::clone(&self.files))
    }

    /// The sink of one result. `open` makes the sink of each file it goes to: one, or one for
    /// every [`FileOptions::split_rows`] rows, where a result also starts a file of its own.
    pub fn sink(&self, mut open: OpenSink) -> io::Result<Box<dyn RowSink>> {
        let Some(most) = self.split_rows else {
            return open(self.writer());
        };
        Ok(Box::new(SplitSink {
            files: Arc::clone(&self.files),
            open,
            most: most.get(),
            sink: None,
            columns: Vec::new(),
            rows: 0,
        }))
    }

    pub fn temp_files(&self) -> TempFiles {
        lock(&self.files).temp.clone()
    }

    /// `keep`: rename the temporary files to what they become, and return those paths in order;
    /// otherwise remove them.
    pub fn finish(self, keep: bool) -> io::Result<Vec<PathBuf>> {
        let mut files = lock(&self.files);
        if keep {
            files.close()?;
            files.keep()
        } else {
            files.discard().map(|()| Vec::new())
        }
    }
}

impl Drop for FileOutput {
    fn drop(&mut self) {
        let _ = lock(&self.files).discard();
    }
}

impl Files {
    fn next(&mut self) -> io::Result<()> {
        self.close()?;
        let path = self.options.file(&self.path, self.parts.len() as u64 + 1);
        let temp = temp_path(&path)?;
        not_a_folder(&path)?;
        let file = Counted {
            inner: self.temp.create(&temp)?,
            written: Arc::clone(&self.written),
        };
        self.parts.push(Part { temp, path });
        self.written.add_file();
        self.open = Some(Encoder::new(file, self.options.gzip));
        self.begun = false;
        Ok(())
    }

    fn close(&mut self) -> io::Result<()> {
        match self.open.take() {
            Some(open) => open.finish().map(drop),
            None => Ok(()),
        }
    }

    fn keep(&mut self) -> io::Result<Vec<PathBuf>> {
        // Found before the first rename, so nothing is replaced by files that then do not stay.
        for part in &self.parts {
            not_a_folder(&part.path)?;
        }
        let mut kept = Vec::with_capacity(self.parts.len());
        let mut parts = std::mem::take(&mut self.parts).into_iter();
        while let Some(part) = parts.next() {
            if let Err(error) = self.temp.rename(&part.temp, &part.path) {
                // Some of the files would pass for all of them.
                for path in kept {
                    let _ = fs::remove_file(path);
                }
                self.parts = parts.collect();
                return Err(error);
            }
            kept.push(part.path);
        }
        Ok(kept)
    }

    fn discard(&mut self) -> io::Result<()> {
        drop(self.open.take());
        let mut result = Ok(());
        for part in self.parts.drain(..) {
            result = result.and(self.temp.remove_one(&part.temp));
        }
        result
    }
}

/// Makes the sink that writes one file.
pub type OpenSink = Box<dyn FnMut(FileWriter) -> io::Result<Box<dyn RowSink>> + Send>;

pub struct FileWriter(Arc<Mutex<Files>>);

impl Write for FileWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match &mut lock(&self.0).open {
            Some(open) => open.write(buf),
            None => Err(io::Error::other("the output is finished")),
        }
    }

    /// The sinks flush after every batch for a reader at the other end of a pipe. A file has
    /// none before it is finished, and a compressed block ended at each batch is a larger file.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct SplitSink {
    files: Arc<Mutex<Files>>,
    open: OpenSink,
    most: u64,
    sink: Option<Box<dyn RowSink>>,
    columns: Vec<Column>,
    /// In the file being written.
    rows: u64,
}

impl SplitSink {
    fn next_file(&mut self) -> io::Result<()> {
        if let Some(mut sink) = self.sink.take() {
            sink.finish()?;
        }
        {
            let mut files = lock(&self.files);
            if files.begun {
                files.next()?;
            }
            files.begun = true;
        }
        self.rows = 0;
        let sink = self
            .sink
            .insert((self.open)(FileWriter(Arc::clone(&self.files)))?);
        sink.begin(&self.columns)
    }
}

impl RowSink for SplitSink {
    fn begin(&mut self, columns: &[Column]) -> io::Result<()> {
        self.columns = columns.to_vec();
        self.next_file()
    }

    fn rows(&mut self, mut rows: &[Row]) -> io::Result<()> {
        while !rows.is_empty() {
            // Only once a row needs it: rows that fill the last file leave no empty one after it.
            if self.rows == self.most {
                self.next_file()?;
            }
            let Some(sink) = &mut self.sink else {
                return Err(io::Error::other("rows before their columns"));
            };
            let room = usize::try_from(self.most - self.rows).unwrap_or(usize::MAX);
            let (now, later) = rows.split_at(room.min(rows.len()));
            sink.rows(now)?;
            self.rows += now.len() as u64;
            rows = later;
        }
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        match &mut self.sink {
            Some(sink) => sink.finish(),
            None => Ok(()),
        }
    }
}

enum Encoder<W: Write> {
    Plain(W),
    Gzip(Gzip<W>),
}

impl<W: Write> Encoder<W> {
    fn new(inner: W, gzip: bool) -> Self {
        if gzip {
            Self::Gzip(Gzip::new(inner))
        } else {
            Self::Plain(inner)
        }
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(inner) => inner.write(buf),
            Self::Gzip(gzip) => gzip.write(buf),
        }
    }

    fn finish(self) -> io::Result<W> {
        match self {
            Self::Plain(mut inner) => inner.flush().map(|()| inner),
            Self::Gzip(gzip) => gzip.finish(),
        }
    }
}

struct Counted<W> {
    inner: W,
    written: Arc<Written>,
}

impl<W: Write> Write for Counted<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.written.add_bytes(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// A file cannot take the place of a folder: known before the rows are read, not after.
fn not_a_folder(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::IsADirectory,
            format!("{} is a folder", path.display()),
        ));
    }
    Ok(())
}

fn gone() -> io::Error {
    io::Error::other("the temporary files were removed")
}

/// `.<name>.<pid>-<n>.qd-tmp` in the same folder, so the rename stays on one file system; `n`
/// keeps two outputs of one process to the same file apart.
fn temp_path(path: &Path) -> io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a file name", path.display()),
        )
    })?;
    let mut temp = OsString::from(".");
    temp.push(name);
    temp.push(format!(
        ".{}-{}.qd-tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    Ok(path.with_file_name(temp))
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use flate2::read::MultiGzDecoder;
    use qd_core::{AutoKind, ColumnInfo, DbKind, Value};

    use super::*;
    use crate::{CsvOptions, InsertOptions, JsonLayout, RowFormat, TsvOptions};

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qd-export-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn options(gzip: bool, split: u64) -> FileOptions {
        FileOptions {
            gzip,
            split_rows: NonZeroU64::new(split),
        }
    }

    fn open(path: &Path, options: FileOptions) -> FileOutput {
        FileOutput::open(path, options, TempFiles::default(), Arc::default()).unwrap()
    }

    fn csv() -> OpenSink {
        Box::new(|writer| RowFormat::Csv(CsvOptions::default()).sink(writer))
    }

    /// A result of one column `n`, in batches of `batch` rows.
    fn write(output: &FileOutput, rows: std::ops::Range<i64>, batch: usize) {
        write_to(output.sink(csv()).unwrap(), rows, batch);
    }

    fn write_to(mut sink: Box<dyn RowSink>, rows: std::ops::Range<i64>, batch: usize) {
        sink.begin(&[Column {
            name: "n".to_owned(),
            type_name: "int8".to_owned(),
            nullable: None,
            origin: None,
        }])
        .unwrap();
        let rows: Vec<Row> = rows.map(|n| vec![Value::Int(n)]).collect();
        for batch in rows.chunks(batch) {
            sink.rows(batch).unwrap();
        }
        sink.finish().unwrap();
    }

    fn gunzip(path: &Path) -> String {
        let mut text = String::new();
        MultiGzDecoder::new(File::open(path).unwrap())
            .read_to_string(&mut text)
            .unwrap();
        text
    }

    /// A forced exit ends the process right after `remove`, so no file may be left at that moment,
    /// whatever the export is doing with it.
    #[test]
    fn a_forced_exit_while_an_export_ends_leaves_no_temporary_file() {
        let dir = dir("forced-exit");
        for round in 0..2000_u32 {
            let output = FileOutput::create(&dir.join("out.csv")).unwrap();
            let temp = output.temp_files();
            let start = Arc::new(std::sync::Barrier::new(2));
            let ending = std::thread::spawn({
                let start = Arc::clone(&start);
                move || {
                    start.wait();
                    output.finish(round % 2 == 0)
                }
            });
            start.wait();
            for _ in 0..round % 64 * 20 {
                std::hint::spin_loop();
            }
            temp.remove();
            let mut left = entries(&dir);
            let _ = ending.join().unwrap();
            left.retain(|name| name.ends_with(".qd-tmp"));
            assert!(left.is_empty(), "round {round}: {left:?}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_files_an_export_writes_are_named_before_it_starts() {
        let path = Path::new("/tmp/orders.csv");
        for (options, first, third) in [
            (options(false, 0), "orders.csv", "orders.csv"),
            (options(true, 0), "orders.csv.gz", "orders.csv.gz"),
            (options(false, 5), "orders-001.csv", "orders-003.csv"),
            (options(true, 5), "orders-001.csv.gz", "orders-003.csv.gz"),
        ] {
            assert_eq!(options.file(path, 1), Path::new("/tmp").join(first));
            assert_eq!(options.file(path, 3), Path::new("/tmp").join(third));
        }
    }

    #[test]
    fn the_file_appears_only_when_kept() {
        let dir = dir("keep");
        let path = dir.join("out.csv");
        let output = FileOutput::create(&path).unwrap();
        output.writer().write_all(b"a\n").unwrap();
        output.writer().write_all(b"b\n").unwrap();
        assert!(!path.exists());
        assert_eq!(entries(&dir).len(), 1);
        assert_eq!(output.path(), path);
        assert_eq!(output.finish(true).unwrap(), [path.as_path()]);
        assert_eq!(fs::read_to_string(&path).unwrap(), "a\nb\n");
        assert_eq!(entries(&dir), ["out.csv"]);
    }

    #[test]
    fn a_kept_file_replaces_the_old_one() {
        let dir = dir("replace");
        let path = dir.join("out.csv");
        fs::write(&path, "old").unwrap();
        let output = FileOutput::create(&path).unwrap();
        output.writer().write_all(b"new").unwrap();
        output.finish(true).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(entries(&dir), ["out.csv"]);
    }

    #[test]
    fn a_file_given_up_leaves_the_old_one_alone() {
        let dir = dir("give-up");
        let path = dir.join("out.csv");
        fs::write(&path, "old").unwrap();
        let output = FileOutput::create(&path).unwrap();
        output.writer().write_all(b"new").unwrap();
        assert!(output.finish(false).unwrap().is_empty());
        assert_eq!(fs::read_to_string(&path).unwrap(), "old");
        assert_eq!(entries(&dir), ["out.csv"]);
    }

    #[test]
    fn a_dropped_output_removes_its_temporary_files() {
        let dir = dir("drop");
        let path = dir.join("out.csv");
        fs::write(&path, "old").unwrap();
        for options in [options(false, 0), options(true, 0), options(true, 2)] {
            let output = open(&path, options);
            write(&output, 0..5, 5);
            drop(output);
            assert_eq!(fs::read_to_string(&path).unwrap(), "old");
            assert_eq!(entries(&dir), ["out.csv"]);
        }
    }

    #[test]
    fn a_writer_outliving_its_output_writes_nowhere() {
        let dir = dir("late");
        let output = FileOutput::create(&dir.join("out.csv")).unwrap();
        let mut writer = output.writer();
        drop(output);
        assert!(writer.write_all(b"late").is_err());
        assert!(entries(&dir).is_empty());
    }

    #[test]
    fn the_temporary_files_can_be_removed_from_elsewhere() {
        let dir = dir("signal");
        let temp = TempFiles::default();
        let one = |name: &str| {
            let path = dir.join(name);
            FileOutput::open(&path, options(false, 2), temp.clone(), Arc::default()).unwrap()
        };
        let (first, second) = (one("a.csv"), one("b.csv"));
        write(&first, 0..5, 5);
        assert_eq!(entries(&dir).len(), 4);
        temp.remove();
        assert!(entries(&dir).is_empty());
        assert!(first.finish(true).is_err());
        second.finish(false).unwrap();
        let late = FileOutput::open(
            &dir.join("c.csv"),
            FileOptions::default(),
            temp,
            Arc::default(),
        );
        assert!(late.is_err());
        assert!(entries(&dir).is_empty());
    }

    #[test]
    fn two_outputs_to_one_file_do_not_meet() {
        let dir = dir("two");
        let path = dir.join("out.csv");
        let first = FileOutput::create(&path).unwrap();
        let second = FileOutput::create(&path).unwrap();
        first.writer().write_all(b"first").unwrap();
        second.writer().write_all(b"second").unwrap();
        assert_eq!(entries(&dir).len(), 2);
        first.finish(true).unwrap();
        second.finish(true).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "second");
        assert_eq!(entries(&dir), ["out.csv"]);
    }

    #[test]
    fn a_folder_in_the_way_leaves_nothing_behind() {
        let dir = dir("rename");
        let path = dir.join("out.csv");
        let output = FileOutput::create(&path).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(path.join("inside"), "x").unwrap();
        assert!(output.finish(true).is_err());
        assert_eq!(entries(&dir), ["out.csv"]);
        assert!(path.is_dir());
    }

    #[test]
    fn a_folder_in_the_way_of_the_last_file_replaces_none() {
        let dir = dir("rename-last");
        let output = open(&dir.join("out.csv"), options(false, 2));
        write(&output, 0..5, 5);
        fs::write(dir.join("out-001.csv"), "old").unwrap();
        fs::create_dir(dir.join("out-003.csv")).unwrap();
        let error = output.finish(true).unwrap_err().to_string();
        assert!(error.ends_with("out-003.csv is a folder"), "{error}");
        assert_eq!(entries(&dir), ["out-001.csv", "out-003.csv"]);
        assert_eq!(fs::read_to_string(dir.join("out-001.csv")).unwrap(), "old");
    }

    #[test]
    fn a_folder_already_there_is_found_first() {
        let dir = dir("folder-first");
        fs::create_dir(dir.join("out.csv")).unwrap();
        fs::create_dir(dir.join("out-002.csv")).unwrap();
        let path = dir.join("out.csv");
        let error = FileOutput::create(&path).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::IsADirectory);
        let split = open(&path, options(false, 2));
        let mut sink = split.sink(csv()).unwrap();
        sink.begin(&[]).unwrap();
        let rows = [vec![], vec![], vec![]];
        let error = sink.rows(&rows).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::IsADirectory);
        drop((sink, split));
        assert_eq!(entries(&dir), ["out-002.csv", "out.csv"]);
    }

    #[test]
    fn a_path_without_a_file_name_is_refused() {
        let error = FileOutput::create(Path::new("/")).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn a_missing_folder_is_an_error() {
        let dir = dir("missing");
        assert!(FileOutput::create(&dir.join("no/out.csv")).is_err());
        assert!(entries(&dir).is_empty());
    }

    #[test]
    fn gzip_adds_its_ending_once() {
        for (path, with) in [
            ("x/orders.csv", "x/orders.csv.gz"),
            ("orders.csv.gz", "orders.csv.gz"),
            ("orders.csv.GZ", "orders.csv.GZ"),
            ("orders", "orders.gz"),
            (".gz", ".gz.gz"),
        ] {
            assert_eq!(options(true, 0).path(Path::new(path)), Path::new(with));
            assert_eq!(options(false, 0).path(Path::new(path)), Path::new(path));
        }
    }

    #[test]
    fn the_number_goes_before_the_extension() {
        for (path, number, name) in [
            ("x/orders.csv", 1, "x/orders-001.csv"),
            ("orders.csv.gz", 42, "orders-042.csv.gz"),
            ("orders.csv.GZ", 2, "orders-002.csv.GZ"),
            ("sales.orders.csv", 999, "sales.orders-999.csv"),
            ("orders.csv", 1000, "orders-1000.csv"),
            ("orders", 1, "orders-001"),
            (".orders", 1, ".orders-001"),
        ] {
            assert_eq!(numbered(Path::new(path), number), Path::new(name), "{path}");
        }
    }

    #[test]
    fn a_compressed_file_holds_the_same_bytes() {
        let dir = dir("gzip");
        let path = dir.join("out.csv");
        let written = Arc::<Written>::default();
        let gzip = FileOutput::open(
            &path,
            options(true, 0),
            TempFiles::default(),
            written.clone(),
        )
        .unwrap();
        write(&gzip, 0..50_000, 1_000);
        assert_eq!(gzip.finish(true).unwrap(), [dir.join("out.csv.gz")]);
        let plain = open(&path, options(false, 0));
        write(&plain, 0..50_000, 1_000);
        plain.finish(true).unwrap();
        let size = fs::metadata(dir.join("out.csv.gz")).unwrap().len();
        assert_eq!(
            gunzip(&dir.join("out.csv.gz")),
            fs::read_to_string(&path).unwrap()
        );
        assert!(size * 2 < fs::metadata(&path).unwrap().len());
        assert_eq!((written.bytes(), written.files()), (size, 1));
    }

    fn formats() -> Vec<(&'static str, RowFormat)> {
        let mut identity = InsertOptions::new(DbKind::SqlServer, None, "t".to_owned());
        identity.table_columns = Some(vec![ColumnInfo {
            name: "n".to_owned(),
            type_name: "bigint".to_owned(),
            nullable: false,
            default: None,
            comment: None,
            primary_key: true,
            length: None,
            precision: None,
            scale: None,
            auto: Some(AutoKind::Identity { always: true }),
            generated: None,
            collation: None,
        }]);
        let plain = InsertOptions::new(DbKind::Postgres, None, "t".to_owned());
        vec![
            ("csv", RowFormat::Csv(CsvOptions::default())),
            ("tsv", RowFormat::Tsv(TsvOptions::default())),
            ("json", RowFormat::Json(JsonLayout::Array)),
            ("jsonl", RowFormat::Json(JsonLayout::Lines)),
            ("sql", RowFormat::Insert(Box::new(plain))),
            ("sql server", RowFormat::Insert(Box::new(identity))),
        ]
    }

    /// What `options` makes of the rows 0 to 4, in batches of 2, for each format.
    fn texts(dir: &Path, options: FileOptions) -> Vec<(&'static str, Vec<String>)> {
        formats()
            .into_iter()
            .map(|(name, format)| {
                let path = dir.join(format!("{name}.{}", format.extension()));
                let output = open(&path, options);
                let sink = output.sink(Box::new(move |writer| format.sink(writer)));
                write_to(sink.unwrap(), 0..5, 2);
                let read = |path: &PathBuf| match options.gzip {
                    true => gunzip(path),
                    false => fs::read_to_string(path).unwrap(),
                };
                let paths = output.finish(true).unwrap();
                (name, paths.iter().map(read).collect())
            })
            .collect()
    }

    #[test]
    fn every_format_is_the_same_under_the_compression() {
        let dir = dir("formats-gzip");
        for split in [0, 2] {
            assert_eq!(
                texts(&dir, options(true, split)),
                texts(&dir, options(false, split))
            );
        }
    }

    #[test]
    fn every_file_of_every_format_reads_on_its_own() {
        let dir = dir("formats-split");
        for (format, texts) in texts(&dir, options(false, 2)) {
            assert_eq!(texts.len(), 3, "{format}");
            for (file, text) in texts.iter().enumerate() {
                let numbers = file * 2..(file * 2 + 2).min(5);
                let count = numbers.len();
                let shown = |pattern: &str| -> Vec<String> {
                    let numbers = numbers.clone();
                    numbers
                        .map(|n| pattern.replace('#', &n.to_string()))
                        .collect()
                };
                let expected = match format {
                    "csv" | "tsv" => format!("n\n{}", shown("#\n").concat()),
                    "json" => format!("[\n{}\n]\n", shown("{\"n\":#}").join(",\n")),
                    "jsonl" => shown("{\"n\":#}\n").concat(),
                    "sql" => format!(
                        "INSERT INTO \"t\" (\"n\") VALUES\n  {};\n-- {count} row{}\n",
                        shown("(#)").join(",\n  "),
                        if count == 1 { "" } else { "s" }
                    ),
                    _ => format!(
                        "SET IDENTITY_INSERT [t] ON;\nGO\nINSERT INTO [t] ([n]) VALUES\n  {};\nGO\n\
                         SET IDENTITY_INSERT [t] OFF;\nGO\n-- {count} row{}\n",
                        shown("(#)").join(",\n  "),
                        if count == 1 { "" } else { "s" }
                    ),
                };
                assert_eq!(*text, expected, "{format}, file {file}");
            }
        }
    }

    #[test]
    fn several_results_share_one_compressed_file() {
        let dir = dir("gzip-results");
        let output = open(&dir.join("out.csv.gz"), options(true, 0));
        write(&output, 0..2, 5);
        write(&output, 2..3, 5);
        output.finish(true).unwrap();
        assert_eq!(gunzip(&dir.join("out.csv.gz")), "n\n0\n1\nn\n2\n");
    }

    #[test]
    fn an_empty_compressed_file_reads_as_empty() {
        let dir = dir("gzip-empty");
        let output = open(&dir.join("out.csv"), options(true, 0));
        output.finish(true).unwrap();
        assert_eq!(gunzip(&dir.join("out.csv.gz")), "");
    }

    /// Rows, the rows of one file, the rows of a batch, and the rows of each file that come out.
    #[test]
    fn rows_split_wherever_the_batches_end() {
        for (rows, most, batch, files) in [
            (0, 3, 5, &[0][..]),
            (1, 3, 5, &[1]),
            (3, 3, 3, &[3]),
            (3, 3, 2, &[3]),
            (4, 3, 4, &[3, 1]),
            (6, 3, 3, &[3, 3]),
            (6, 3, 6, &[3, 3]),
            (7, 3, 2, &[3, 3, 1]),
            (10, 3, 100, &[3, 3, 3, 1]),
            (3, 1, 2, &[1, 1, 1]),
            (5, u64::MAX, 2, &[5]),
        ] {
            let dir = dir("split");
            let output = open(&dir.join("out.csv"), options(false, most));
            write(&output, 0..rows, batch);
            let paths = output.finish(true).unwrap();
            let mut next = 0;
            let expected: Vec<String> = files
                .iter()
                .map(|&count| {
                    let lines = (next..next + count).map(|n| format!("{n}\n"));
                    next += count;
                    format!("n\n{}", lines.collect::<String>())
                })
                .collect();
            let found: Vec<String> = paths
                .iter()
                .map(|path| fs::read_to_string(path).unwrap())
                .collect();
            assert_eq!(
                found, expected,
                "{rows} rows, {most} a file, {batch} a batch"
            );
            assert_eq!(entries(&dir).len(), files.len());
            assert!(paths[0].ends_with("out-001.csv"));
        }
    }

    #[test]
    fn each_result_starts_a_file_and_the_numbers_go_on() {
        let dir = dir("split-results");
        let output = open(&dir.join("out.csv"), options(true, 2));
        write(&output, 0..3, 5);
        write(&output, 10..12, 5);
        write(&output, 0..0, 5);
        let paths = output.finish(true).unwrap();
        let found: Vec<String> = paths.iter().map(|path| gunzip(path)).collect();
        assert_eq!(found, ["n\n0\n1\n", "n\n2\n", "n\n10\n11\n", "n\n"]);
        assert_eq!(
            entries(&dir),
            [
                "out-001.csv.gz",
                "out-002.csv.gz",
                "out-003.csv.gz",
                "out-004.csv.gz"
            ]
        );
    }

    #[test]
    fn no_result_still_leaves_the_first_file() {
        let dir = dir("split-none");
        let output = open(&dir.join("out.csv"), options(false, 2));
        assert_eq!(output.finish(true).unwrap(), [dir.join("out-001.csv")]);
        assert_eq!(fs::read_to_string(dir.join("out-001.csv")).unwrap(), "");
    }

    #[test]
    fn the_files_an_export_would_replace() {
        let dir = dir("existing");
        for name in [
            "orders.csv",
            "orders-001.csv",
            "orders-002.csv",
            "orders-1000.csv",
            "orders-01.csv",
            "orders-0x1.csv",
            "orders-003.csv.gz",
            "orders-004.tsv",
            "items-001.csv",
            "my-orders-001.csv",
        ] {
            fs::write(dir.join(name), "").unwrap();
        }
        let existing = |names: &[&str], options| {
            let paths: Vec<_> = names.iter().map(|name| dir.join(name)).collect();
            existing_files(&paths, options)
                .unwrap()
                .iter()
                .map(|path| path.strip_prefix(&dir).unwrap().display().to_string())
                .collect::<Vec<_>>()
        };
        let names = ["orders.csv", "items.csv", "new.csv"];
        assert_eq!(existing(&names, options(false, 0)), ["orders.csv"]);
        assert!(existing(&names, options(true, 0)).is_empty());
        assert_eq!(
            existing(&names, options(false, 9)),
            [
                "orders-001.csv",
                "orders-002.csv",
                "orders-1000.csv",
                "items-001.csv"
            ]
        );
        assert_eq!(existing(&names, options(true, 9)), ["orders-003.csv.gz"]);
        let nowhere = [dir.join("no/orders.csv")];
        for split in [0, 9] {
            assert!(
                existing_files(&nowhere, options(false, split))
                    .unwrap()
                    .is_empty()
            );
        }
    }
}
