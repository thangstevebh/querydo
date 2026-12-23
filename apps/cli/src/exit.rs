/// The exit codes of `qd`, which scripts can rely on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Done = 0,
    /// A statement failed, or the output is incomplete.
    Failed = 1,
    Usage = 2,
    /// Cannot connect, or the connection was lost.
    Connect = 3,
    Interrupted = 130,
    /// The reader closed the pipe: what a program killed by SIGPIPE reports.
    BrokenPipe = 141,
    Terminated = 143,
}

impl Exit {
    pub fn code(self) -> i32 {
        self as i32
    }
}

/// Stops the run with `exit` after printing `message` to stderr.
#[derive(Debug)]
pub struct Failure {
    pub exit: Exit,
    pub message: String,
}

/// Prints `failure` and gives its code. A question left with Ctrl+C is no error.
pub fn fail(failure: Failure) -> Exit {
    if failure.exit == Exit::Interrupted {
        eprintln!("{}", failure.message);
    } else {
        eprintln!("error: {}", failure.message);
    }
    failure.exit
}

impl Failure {
    pub fn new(exit: Exit, message: impl Into<String>) -> Self {
        Self {
            exit,
            message: message.into(),
        }
    }
}
