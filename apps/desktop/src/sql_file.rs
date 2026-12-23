//! The user's `.sql` files: UTF-8 only, the byte order mark kept as found. Calls block on the disk;
//! make them on the background executor.

use std::fs;
use std::io;
use std::path::Path;

use qd_store::FileStamp;

const BOM: &str = "\u{feff}";

#[derive(Debug, Clone, PartialEq)]
pub struct SqlFile {
    pub text: String,
    /// The file starts with a UTF-8 byte order mark; saving writes it back.
    pub bom: bool,
    pub stamp: FileStamp,
}

#[derive(Debug)]
pub enum ReadError {
    NotUtf8,
    Io(io::Error),
}

pub fn read(path: &Path) -> Result<SqlFile, ReadError> {
    let bytes = fs::read(path).map_err(ReadError::Io)?;
    let stamp =
        FileStamp::of(&fs::metadata(path).map_err(ReadError::Io)?).map_err(ReadError::Io)?;
    let text = String::from_utf8(bytes).map_err(|_| ReadError::NotUtf8)?;
    Ok(match text.strip_prefix(BOM) {
        Some(rest) => SqlFile {
            text: rest.to_owned(),
            bom: true,
            stamp,
        },
        None => SqlFile {
            text,
            bom: false,
            stamp,
        },
    })
}

pub fn write(path: &Path, text: &str, bom: bool) -> io::Result<FileStamp> {
    if bom {
        fs::write(path, [BOM, text].concat())?;
    } else {
        fs::write(path, text)?;
    }
    FileStamp::of(&fs::metadata(path)?)
}

/// `None` when the file is gone.
pub fn stamp(path: &Path) -> io::Result<Option<FileStamp>> {
    match fs::metadata(path) {
        Ok(metadata) => FileStamp::of(&metadata).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qd-desktop-sql-file-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[test]
    fn the_byte_order_mark_goes_back_on_save() {
        let path = temp("bom.sql");
        fs::write(&path, "\u{feff}select 1;\r\n").unwrap();
        let file = read(&path).unwrap();
        assert_eq!((file.text.as_str(), file.bom), ("select 1;\r\n", true));
        let written = write(&path, "select 2;\r\n", file.bom).unwrap();
        assert_eq!(fs::read(&path).unwrap(), "\u{feff}select 2;\r\n".as_bytes());
        assert_eq!(stamp(&path).unwrap(), Some(written));
    }

    #[test]
    fn other_encodings_are_refused() {
        let path = temp("shift-jis.sql");
        fs::write(&path, b"select '\x82\xa0';").unwrap();
        assert!(matches!(read(&path), Err(ReadError::NotUtf8)));
        assert_eq!(stamp(&temp("missing.sql")).unwrap(), None);
    }
}
