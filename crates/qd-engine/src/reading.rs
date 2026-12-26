//! What the actors of [`PointsHandle`](crate::PointsHandle) and
//! [`DocumentsHandle`](crate::DocumentsHandle) share: filling a run as the grid asks, and an export
//! that reads the next batch while the last one is written.

use std::io;

use qd_core::{Error, Result};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use crate::Settings;
use crate::actor::Batch;
use crate::buffer::ResultBuffer;
use crate::export::{ExportBatch, ExportError};
use crate::run::{Demand, MemoryCap, RunShared, RunState};

/// An open result of the server.
pub(crate) trait Batches: Send {
    type Batch: Send + 'static;

    /// At most `size` rows; an empty batch is the end.
    fn next(&mut self, size: usize) -> impl Future<Output = Result<Self::Batch>> + Send;

    /// The server already said that no batch follows.
    fn is_over(&self) -> bool {
        false
    }

    fn len(batch: &Self::Batch) -> usize;

    /// What the batch holds in memory.
    fn bytes(batch: &Self::Batch) -> usize;

    fn keep(batch: Self::Batch, buffer: &ResultBuffer) -> Option<MemoryCap>;
}

#[derive(Clone, Copy)]
pub(crate) struct Want {
    pub target: usize,
    pub size: usize,
}

impl Want {
    pub fn first(settings: &Settings) -> Self {
        Self {
            target: settings.first_batch,
            size: settings.first_batch,
        }
    }
}

impl Demand {
    pub(crate) fn with(self, settings: &Settings, want: Want) -> Want {
        if self.all {
            Want {
                target: usize::MAX,
                size: settings.bulk_batch,
            }
        } else {
            Want {
                target: want.target.max(self.to),
                size: want.size.max(settings.fetch_batch),
            }
        }
    }
}

/// The next demand past what is loaded; `None` to close.
pub(crate) async fn wanted(
    demand: &mut watch::Receiver<Demand>,
    run: &RunShared,
) -> Option<Demand> {
    loop {
        if demand.changed().await.is_err() {
            return None;
        }
        let wanted = *demand.borrow_and_update();
        if wanted.close || run.cancel_requested() {
            return None;
        }
        if wanted.all || wanted.to > run.buffer.len() {
            return Some(wanted);
        }
    }
}

/// Reads batches until `want.target` rows are loaded; `Some` with the final state when the
/// read ended.
pub(crate) async fn fill<B: Batches>(
    batches: &mut B,
    settings: &Settings,
    run: &RunShared,
    want: &mut Want,
    started: Instant,
) -> Option<RunState> {
    loop {
        if run.cancel_requested() {
            return Some(RunState::Cancelled);
        }
        run.set_busy(true);
        let fetched = batches.next(want.size).await;
        run.set_busy(false);
        let batch = match fetched {
            Ok(batch) => batch,
            Err(error) => return Some(failure(run, error)),
        };
        if run.cancel_requested() {
            return Some(RunState::Cancelled);
        }
        if B::len(&batch) == 0 {
            return Some(RunState::Done);
        }
        if let Some(cap) = B::keep(batch, &run.buffer) {
            // What another result of the tab holds may fill the cap: this one is whole all the same.
            return Some(match batches.is_over() {
                true => RunState::Done,
                false => RunState::CapReached(cap),
            });
        }
        run.set(RunState::Reading, Some(started));
        *want = run.demand.borrow().with(settings, *want);
        if run.buffer.len() >= want.target {
            return None;
        }
    }
}

pub(crate) fn failure(run: &RunShared, error: Error) -> RunState {
    if run.cancel_requested() || error == Error::Cancelled {
        RunState::Cancelled
    } else {
        RunState::Failed(error)
    }
}

/// Reads to the end and gives every batch to `write`, on a blocking thread; the number of rows, and
/// what `write` returned. The caller closes the result.
pub(crate) async fn export<B: Batches, T: Send + 'static>(
    batches: &mut B,
    run: &RunShared,
    mut size: ExportBatch,
    write: impl FnOnce(mpsc::Receiver<Batch<B::Batch>>) -> io::Result<T> + Send + 'static,
) -> Result<(u64, T), ExportError> {
    // Capacity 1: the next batch is read while the writer writes this one.
    let (sender, receiver) = mpsc::channel(1);
    let writer = tokio::task::spawn_blocking(move || write(receiver));
    let mut rows = 0u64;
    let stopped = loop {
        if run.cancel_requested() {
            break Some(Error::Cancelled);
        }
        match batches.next(size.size()).await {
            Err(error) => break Some(error),
            Ok(batch) if B::len(&batch) == 0 => break None,
            Ok(batch) => {
                rows += B::len(&batch) as u64;
                size.took(B::len(&batch), B::bytes(&batch));
                if sender.send(Batch::Rows(batch)).await.is_err() {
                    break None;
                }
            }
        }
    };
    if stopped.is_none() {
        let _ = sender.send(Batch::End).await;
    }
    drop(sender);
    let written = match writer.await {
        Ok(written) => written,
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        Err(error) => Err(io::Error::other(error)),
    };
    match stopped {
        Some(error) => Err(error.into()),
        None => Ok((rows, written?)),
    }
}
