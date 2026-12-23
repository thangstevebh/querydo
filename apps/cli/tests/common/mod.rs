//! Runs of the real `qd` with a time limit, with or without a terminal.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::ptr;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// A run still going after this long is killed and fails its test.
pub const LIMIT: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub struct Ran {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

pub fn run(command: &mut Command) -> Ran {
    let child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run qd");
    finish(child)
}

/// Waits for `child` and reads what it wrote, killing it after [`LIMIT`].
pub fn finish(mut child: Child) -> Ran {
    let read = |mut pipe: Box<dyn Read + Send>| {
        thread::spawn(move || {
            let mut text = String::new();
            pipe.read_to_string(&mut text).map(|_| text)
        })
    };
    let stdout = read(Box::new(child.stdout.take().unwrap()));
    let stderr = read(Box::new(child.stderr.take().unwrap()));
    let deadline = Instant::now() + LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "qd still ran after {LIMIT:?}; stderr: {:?}",
                stderr.join().unwrap()
            );
        }
        thread::sleep(Duration::from_millis(20));
    };
    Ran {
        code: status.code(),
        stdout: stdout.join().unwrap().expect("UTF-8 stdout"),
        stderr: stderr.join().unwrap().expect("UTF-8 stderr"),
    }
}

/// A pseudo-terminal: the end the test types on, and the end `qd` makes its terminal.
fn pty() -> (File, OwnedFd) {
    let mut ours = -1;
    let mut theirs = -1;
    // SAFETY: on success openpty gives two new descriptors, owned from here on.
    let opened = unsafe {
        libc::openpty(
            &mut ours,
            &mut theirs,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(opened, 0, "openpty: {}", io::Error::last_os_error());
    // SAFETY: both descriptors are open and owned by nothing else.
    let (ours, theirs) = unsafe { (File::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs)) };
    for fd in [ours.as_raw_fd(), theirs.as_raw_fd()] {
        // Other tests start runs at the same time; those must not keep this terminal open.
        // SAFETY: sets a flag on a descriptor this function owns.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    (ours, theirs)
}

pub struct Asked {
    pub ran: Ran,
    /// What `qd` wrote on the terminal, and the echo of the keys, with `\r\n` as `\n`.
    pub terminal: String,
}

/// Runs `command` on a terminal of its own, waits for the question, which ends in
/// `question_end`, then types `keys`.
pub fn answer(mut command: Command, question_end: &str, keys: &[u8]) -> Asked {
    let (mut terminal, end) = pty();
    let end_fd = end.as_raw_fd();
    // SAFETY: only async-signal-safe calls between fork and exec. The terminal becomes the
    // terminal of a new session; its descriptor stays open after exec, so the terminal lives
    // as long as `qd`.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() == -1
                || libc::ioctl(end_fd, libc::TIOCSCTTY as _, 0) == -1
                || libc::fcntl(end_fd, libc::F_SETFD, 0) == -1
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run qd");
    drop(end);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let reader = {
        let seen = Arc::clone(&seen);
        let mut terminal = terminal.try_clone().unwrap();
        thread::spawn(move || {
            let mut buffer = [0; 1024];
            // Ends with 0 or EIO once `qd` exits and the terminal has no other end open.
            while let Ok(read @ 1..) = terminal.read(&mut buffer) {
                seen.lock().unwrap().extend_from_slice(&buffer[..read]);
            }
        })
    };
    let text = |seen: &Mutex<Vec<u8>>| {
        String::from_utf8_lossy(&seen.lock().unwrap()).replace("\r\n", "\n")
    };
    let deadline = Instant::now() + LIMIT;
    while !text(&seen).contains(question_end) {
        if Instant::now() > deadline || child.try_wait().unwrap().is_some() {
            let _ = child.kill();
            let ran = finish(child);
            panic!(
                "qd did not ask; terminal: {:?}; stderr: {:?}",
                text(&seen),
                ran.stderr
            );
        }
        thread::sleep(Duration::from_millis(20));
    }
    terminal.write_all(keys).unwrap();
    let ran = finish(child);
    reader.join().unwrap();
    Asked {
        ran,
        terminal: text(&seen),
    }
}
