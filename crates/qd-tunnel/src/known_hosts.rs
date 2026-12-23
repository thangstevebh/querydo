//! Host keys of SSH servers: read from `~/.ssh/known_hosts` and querydo's own file, written only to
//! querydo's own file. The format is OpenSSH's, with its host patterns, hashed names and `@revoked`
//! lines; `@cert-authority` lines are skipped, since host certificates are not asked for.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use data_encoding::BASE64;
use hmac::{Hmac, KeyInit, Mac};
use qd_core::{Error, Result, SshHop, SshStage};
use russh::keys::{Algorithm, HashAlg, PublicKey};
use sha1::Sha1;

const LOCK_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownHosts {
    user_files: Vec<PathBuf>,
    own_file: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyStatus {
    Known,
    Unknown,
    /// The host has a key of the same type that differs; `line` counts from 1.
    Changed {
        file: PathBuf,
        line: usize,
    },
    Revoked {
        file: PathBuf,
        line: usize,
    },
}

impl KnownHosts {
    /// `~/.ssh/known_hosts`, read only, then querydo's own file at `own_file`
    /// (`qd_store::ConnectionStore::known_hosts_path`).
    pub fn new(own_file: impl Into<PathBuf>) -> Self {
        Self {
            user_files: std::env::home_dir()
                .map(|home| home.join(".ssh").join("known_hosts"))
                .into_iter()
                .collect(),
            own_file: Some(own_file.into()),
        }
    }

    /// Exactly these files; tests keep away from the user's own.
    pub fn with_files(user_file: Option<PathBuf>, own_file: Option<PathBuf>) -> Self {
        Self {
            user_files: user_file.into_iter().collect(),
            own_file,
        }
    }

    /// The same, with the files a `UserKnownHostsFile` names in place of the user's.
    pub(crate) fn with_user_files(&self, files: &[PathBuf]) -> Self {
        Self {
            user_files: files.to_vec(),
            own_file: self.own_file.clone(),
        }
    }

    pub fn own_file(&self) -> Option<&Path> {
        self.own_file.as_deref()
    }

    fn files(&self) -> impl Iterator<Item = &Path> {
        self.user_files
            .iter()
            .chain(&self.own_file)
            .map(PathBuf::as_path)
    }

    /// As OpenSSH decides: a revoked key is refused wherever it is listed, a key listed for the
    /// host is known, and another key of the same type for the host means it changed. A file
    /// that does not exist lists nothing.
    pub fn check(&self, host: &str, port: u16, key: &PublicKey) -> Result<HostKeyStatus> {
        let name = host_name(host, port);
        let mut known = false;
        let mut changed = None;
        for file in self.files() {
            for entry in read_entries(file)? {
                if !entry.matches(&name) {
                    continue;
                }
                match entry.marker {
                    Marker::Revoked if entry.key.key_data() == key.key_data() => {
                        return Ok(HostKeyStatus::Revoked {
                            file: file.to_owned(),
                            line: entry.line,
                        });
                    }
                    Marker::Plain if entry.key.key_data() == key.key_data() => known = true,
                    Marker::Plain if same_type(entry.key.algorithm(), key.algorithm()) => {
                        changed.get_or_insert((file.to_owned(), entry.line));
                    }
                    _ => {}
                }
            }
        }
        Ok(match (known, changed) {
            (true, _) => HostKeyStatus::Known,
            (false, Some((file, line))) => HostKeyStatus::Changed { file, line },
            (false, None) => HostKeyStatus::Unknown,
        })
    }

    /// Appends `key` (`ssh-ed25519 AAAA…`, as [`qd_core::Error::HostKeyUnknown`] gives it) for the
    /// host to querydo's own file, creating it with mode `0600` in a `0700` folder. Does nothing
    /// when the key is already known; refuses when the host has another key of that type or the key
    /// is revoked, which only the user may sort out.
    pub fn trust(&self, host: &str, port: u16, key: &str) -> Result<()> {
        let Some(own) = &self.own_file else {
            return Err(host_key_error(
                "querydo has no known_hosts file to save the key in",
            ));
        };
        let key = PublicKey::from_openssh(key)
            .map_err(|err| host_key_error(format!("not a public key: {err}")))?;
        let _lock = Lock::take(&own.with_file_name("known_hosts.lock"))?;
        match self.check(host, port, &key)? {
            HostKeyStatus::Known => return Ok(()),
            HostKeyStatus::Unknown => {}
            HostKeyStatus::Changed { file, line } | HostKeyStatus::Revoked { file, line } => {
                return Err(host_key_error(format!(
                    "{} already has another key for {host}:{port} on line {line}; querydo \
                     does not replace it",
                    file.display()
                )));
            }
        }
        let text = key
            .to_openssh()
            .map_err(|err| host_key_error(format!("cannot write the key: {err}")))?;
        let text = text.split(' ').take(2).collect::<Vec<_>>().join(" ");
        append_line(own, &format!("{} {text}", host_name(host, port)))
    }

    /// The key types listed for the host, so the key exchange asks for one of them first, as
    /// OpenSSH does: a host known by its RSA key is then not reported as unknown for offering
    /// an Ed25519 key.
    pub(crate) fn known_types(&self, host: &str, port: u16) -> Vec<Algorithm> {
        let name = host_name(host, port);
        let mut types = Vec::new();
        for file in self.files() {
            for entry in read_entries(file).unwrap_or_default() {
                if entry.marker == Marker::Plain
                    && entry.matches(&name)
                    && !types.contains(&entry.key.algorithm())
                {
                    types.push(entry.key.algorithm());
                }
            }
        }
        types
    }
}

/// `SHA256:` and the unpadded base64 of the key's hash, as `ssh-keygen -l` prints it.
pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

/// As OpenSSH names the type when it asks about a key: `ED25519`, `RSA`, `ECDSA`.
pub fn key_type(key: &PublicKey) -> String {
    match key.algorithm() {
        Algorithm::Ed25519 => "ED25519".to_owned(),
        Algorithm::Rsa { .. } => "RSA".to_owned(),
        Algorithm::Ecdsa { .. } => "ECDSA".to_owned(),
        Algorithm::Dsa => "DSA".to_owned(),
        Algorithm::SkEd25519 => "ED25519-SK".to_owned(),
        Algorithm::SkEcdsaSha2NistP256 => "ECDSA-SK".to_owned(),
        other => other.as_str().to_ascii_uppercase(),
    }
}

/// RSA keys are one type whichever signature hash the exchange picked.
pub(crate) fn same_type(a: Algorithm, b: Algorithm) -> bool {
    match (a, b) {
        (Algorithm::Rsa { .. }, Algorithm::Rsa { .. }) => true,
        (a, b) => a == b,
    }
}

/// How OpenSSH names a host in the file: `host` on port 22, `[host]:port` on another.
fn host_name(host: &str, port: u16) -> String {
    let host = host.to_ascii_lowercase();
    if port == 22 {
        host
    } else {
        format!("[{host}]:{port}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Marker {
    Plain,
    Revoked,
    CertAuthority,
}

struct Entry {
    marker: Marker,
    patterns: String,
    key: PublicKey,
    line: usize,
}

impl Entry {
    /// OpenSSH's rules: comma-separated patterns with `*` and `?`, `|1|salt|hash` for a hashed
    /// name, and a matching `!pattern` rules the line out.
    fn matches(&self, name: &str) -> bool {
        let mut matched = false;
        for pattern in self.patterns.split(',') {
            if let Some(negated) = pattern.strip_prefix('!') {
                if wildcard(&negated.to_ascii_lowercase(), name) {
                    return false;
                }
            } else if let Some(hashed) = pattern.strip_prefix("|1|") {
                matched |= hashed_match(hashed, name);
            } else {
                matched |= wildcard(&pattern.to_ascii_lowercase(), name);
            }
        }
        matched
    }
}

/// The entries of one file. Lines it cannot read (a comment, an unknown marker, a key type this
/// build does not know) are skipped, as OpenSSH skips them.
fn read_entries(file: &Path) -> Result<Vec<Entry>> {
    let bytes = match fs::read(file) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(host_key_error(format!(
                "cannot read {}: {}",
                file.display(),
                io_text(&err)
            )));
        }
    };
    let text = String::from_utf8_lossy(&bytes);
    Ok(text
        .lines()
        .enumerate()
        .filter_map(|(ix, line)| parse_line(line, ix + 1))
        .filter(|entry| entry.marker != Marker::CertAuthority)
        .collect())
}

fn parse_line(text: &str, line: usize) -> Option<Entry> {
    let text = text.trim();
    if text.is_empty() || text.starts_with('#') {
        return None;
    }
    let mut fields = text.split_whitespace();
    let mut patterns = fields.next()?;
    let marker = match patterns.strip_prefix('@') {
        None => Marker::Plain,
        Some("revoked") => Marker::Revoked,
        Some("cert-authority") => Marker::CertAuthority,
        Some(_) => return None,
    };
    if marker != Marker::Plain {
        patterns = fields.next()?;
    }
    let key_type = fields.next()?;
    let blob = fields.next()?;
    let key = PublicKey::from_openssh(&format!("{key_type} {blob}")).ok()?;
    Some(Entry {
        marker,
        patterns: patterns.to_owned(),
        key,
        line,
    })
}

fn wildcard(pattern: &str, name: &str) -> bool {
    fn go(pattern: &[u8], name: &[u8]) -> bool {
        match pattern.split_first() {
            None => name.is_empty(),
            Some((b'*', rest)) => (0..=name.len()).any(|skip| go(rest, &name[skip..])),
            Some((b'?', rest)) => !name.is_empty() && go(rest, &name[1..]),
            Some((c, rest)) => name.first() == Some(c) && go(rest, &name[1..]),
        }
    }
    go(pattern.as_bytes(), name.as_bytes())
}

/// `salt|hash`, both base64: the hash is HMAC-SHA1 of the name keyed by the salt.
fn hashed_match(hashed: &str, name: &str) -> bool {
    let Some((salt, hash)) = hashed.split_once('|') else {
        return false;
    };
    let (Ok(salt), Ok(hash)) = (
        BASE64.decode(salt.as_bytes()),
        BASE64.decode(hash.as_bytes()),
    ) else {
        return false;
    };
    let Ok(mac) = Hmac::<Sha1>::new_from_slice(&salt) else {
        return false;
    };
    mac.chain_update(name.as_bytes())
        .verify_slice(&hash)
        .is_ok()
}

fn append_line(file: &Path, line: &str) -> Result<()> {
    let written = (|| {
        if let Some(dir) = file.parent() {
            DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        }
        let mut out = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .mode(0o600)
            .open(file)?;
        let mut text = String::new();
        if out.seek(SeekFrom::End(-1)).is_ok() {
            let mut last = [0];
            out.read_exact(&mut last)?;
            if last[0] != b'\n' {
                text.push('\n');
            }
        }
        text.push_str(line);
        text.push('\n');
        out.write_all(text.as_bytes())?;
        out.sync_all()
    })();
    written.map_err(|err| {
        host_key_error(format!(
            "cannot write {}: {}",
            file.display(),
            io_text(&err)
        ))
    })
}

/// `known_hosts.lock` beside the file, as `connections.toml.lock`: two windows trusting a key
/// at once each add their line whole.
struct Lock(File);

impl Lock {
    fn take(path: &Path) -> Result<Self> {
        let open = || {
            if let Some(dir) = path.parent() {
                DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
            }
            OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(path)
        };
        let file = open().map_err(|err| {
            host_key_error(format!("cannot open {}: {}", path.display(), io_text(&err)))
        })?;
        let started = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self(file)),
                Err(fs::TryLockError::WouldBlock) if started.elapsed() < LOCK_WAIT => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(fs::TryLockError::WouldBlock) => {
                    return Err(host_key_error(format!(
                        "{} is held by another querydo process",
                        path.display()
                    )));
                }
                Err(fs::TryLockError::Error(err)) => {
                    return Err(host_key_error(format!(
                        "cannot lock {}: {}",
                        path.display(),
                        io_text(&err)
                    )));
                }
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn host_key_error(message: impl Into<String>) -> Error {
    Error::Ssh {
        stage: SshStage::HostKey,
        hop: SshHop::Last,
        message: message.into(),
    }
}

/// The error without Rust's ` (os error N)` tail.
pub(crate) fn io_text(err: &io::Error) -> String {
    let text = err.to_string();
    match text.rfind(" (os error ") {
        Some(at) => {
            let mut text = text[..at].to_owned();
            if let Some(first) = text.get(..1) {
                let lower = first.to_ascii_lowercase();
                text.replace_range(..1, &lower);
            }
            text
        }
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED25519: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIN+Wjn4+4Fcvl2JlKpggT+wCRxpSvtqqpVrQrKN1/A22";

    fn key() -> PublicKey {
        PublicKey::from_openssh(ED25519).unwrap()
    }

    fn entry(line: &str) -> Entry {
        parse_line(line, 1).expect("an entry")
    }

    #[test]
    fn names_carry_the_port_unless_it_is_22() {
        assert_eq!(host_name("Bastion.Example.com", 22), "bastion.example.com");
        assert_eq!(host_name("127.0.0.1", 2222), "[127.0.0.1]:2222");
    }

    #[test]
    fn patterns_follow_openssh() {
        let line = |hosts: &str| entry(&format!("{hosts} {ED25519}"));
        assert!(line("bastion.example.com").matches("bastion.example.com"));
        assert!(line("other,bastion.example.com").matches("bastion.example.com"));
        assert!(line("*.example.com").matches("bastion.example.com"));
        assert!(line("bastion.example.co?").matches("bastion.example.com"));
        assert!(line("BASTION.example.com").matches("bastion.example.com"));
        assert!(!line("*.example.com,!bastion.example.com").matches("bastion.example.com"));
        assert!(!line("bastion.example.com").matches("[bastion.example.com]:2222"));
        assert!(line("[bastion.example.com]:2222").matches("[bastion.example.com]:2222"));
        assert!(!line("bastion").matches("bastion.example.com"));
    }

    #[test]
    fn hashed_names_match_their_host_only() {
        // `ssh-keygen -H` of a line for `[127.0.0.1]:52222`.
        let salt = BASE64.encode(b"0123456789abcdefghij");
        let mac = Hmac::<Sha1>::new_from_slice(b"0123456789abcdefghij")
            .unwrap()
            .chain_update(b"[127.0.0.1]:52222")
            .finalize()
            .into_bytes();
        let hashed = entry(&format!("|1|{salt}|{} {ED25519}", BASE64.encode(&mac)));
        assert!(hashed.matches("[127.0.0.1]:52222"));
        assert!(!hashed.matches("[127.0.0.1]:52223"));
        assert!(!entry(&format!("|1|not-base64|x {ED25519}")).matches("[127.0.0.1]:52222"));
    }

    #[test]
    fn lines_it_cannot_read_are_skipped() {
        assert!(parse_line("", 1).is_none());
        assert!(parse_line("   # comment", 1).is_none());
        assert!(parse_line("host", 1).is_none());
        assert!(parse_line("host ssh-ed25519", 1).is_none());
        assert!(parse_line("host ssh-ed25519 not-a-key", 1).is_none());
        assert!(parse_line(&format!("@unknown host {ED25519}"), 1).is_none());
        assert_eq!(
            entry(&format!("@revoked * {ED25519}")).marker,
            Marker::Revoked
        );
        assert_eq!(
            entry(&format!("@cert-authority * {ED25519}")).marker,
            Marker::CertAuthority
        );
        let tabs = entry(&format!(
            "host\t{}  comment with spaces",
            ED25519.replace(' ', "\t")
        ));
        assert_eq!(tabs.key, key());
    }

    #[test]
    fn fingerprints_and_types_read_as_openssh_prints_them() {
        assert_eq!(key_type(&key()), "ED25519");
        assert!(fingerprint(&key()).starts_with("SHA256:"));
        assert!(!fingerprint(&key()).ends_with('='));
    }

    #[test]
    fn os_error_numbers_are_dropped() {
        let err = io::Error::from_raw_os_error(13);
        assert_eq!(io_text(&err), "permission denied");
    }
}
