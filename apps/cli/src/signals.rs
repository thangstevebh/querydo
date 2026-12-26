use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use qd_engine::{DocumentsHandle, PointsHandle, SessionHandle, TablesCopy, TablesExport};
use qd_export::TempFiles;
use tokio::signal::unix::{SignalKind, signal};

use crate::exit::Exit;

/// Ctrl+C and SIGTERM once the session is open. The first one cancels on the server and lets the
/// run wind down; a second one, for when the cancel hangs, leaves at once. Before the session is
/// open the default action applies: the process dies by the signal.
#[derive(Clone)]
pub struct Signals {
    received: Arc<AtomicI32>,
    running: Arc<Running>,
}

pub enum Running {
    Session(SessionHandle),
    Points(PointsHandle),
    Documents(DocumentsHandle),
    Tables(TablesExport),
    Copy(TablesCopy),
}

impl From<SessionHandle> for Running {
    fn from(session: SessionHandle) -> Self {
        Self::Session(session)
    }
}

impl From<PointsHandle> for Running {
    fn from(points: PointsHandle) -> Self {
        Self::Points(points)
    }
}

impl From<DocumentsHandle> for Running {
    fn from(documents: DocumentsHandle) -> Self {
        Self::Documents(documents)
    }
}

impl From<TablesExport> for Running {
    fn from(export: TablesExport) -> Self {
        Self::Tables(export)
    }
}

impl From<TablesCopy> for Running {
    fn from(copy: TablesCopy) -> Self {
        Self::Copy(copy)
    }
}

impl Running {
    async fn cancel(&self) {
        match self {
            Self::Session(session) => {
                let _ = session.cancel().await;
            }
            Self::Points(points) => {
                let _ = points.cancel().await;
            }
            Self::Documents(documents) => {
                let _ = documents.cancel().await;
            }
            Self::Tables(export) => export.cancel(),
            Self::Copy(copy) => copy.cancel(),
        }
    }
}

impl Signals {
    /// `running`: what the first signal stops.
    pub fn listen(running: impl Into<Running>, temp: TempFiles) -> io::Result<Self> {
        let running = Arc::new(running.into());
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        let received = Arc::new(AtomicI32::new(0));
        let shared = Arc::clone(&received);
        let stops = Arc::clone(&running);
        tokio::spawn(async move {
            loop {
                let exit = tokio::select! {
                    _ = interrupt.recv() => Exit::Interrupted,
                    _ = terminate.recv() => Exit::Terminated,
                };
                if shared.swap(exit.code(), Ordering::SeqCst) != 0 {
                    temp.remove();
                    let _ = io::stdout().flush();
                    eprintln!("cancelled");
                    std::process::exit(exit.code());
                }
                // A statement sent just after this cancel looked misses it; `until_done` sends
                // the cancel again while a statement is still going.
                stops.cancel().await;
            }
        });
        Ok(Self { received, running })
    }

    /// Waits for `work`, sending the cancel again every 200 ms once a signal came.
    pub async fn until_done<T>(&self, work: impl Future<Output = T>) -> T {
        tokio::pin!(work);
        loop {
            tokio::select! {
                done = &mut work => return done,
                () = tokio::time::sleep(Duration::from_millis(200)) => {
                    if self.received().is_some() {
                        self.running.cancel().await;
                    }
                }
            }
        }
    }

    pub fn received(&self) -> Option<Exit> {
        match self.received.load(Ordering::SeqCst) {
            0 => None,
            code if code == Exit::Terminated.code() => Some(Exit::Terminated),
            _ => Some(Exit::Interrupted),
        }
    }
}
