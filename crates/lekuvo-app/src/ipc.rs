//! Worker channel conventions for the sidecar threads (`collectors`,
//! `extras`, and the lekuvo-media worker).
//!
//! C3 contract: bounded `std::sync::mpsc::sync_channel`s only —
//! worker events cap 32 (latest-wins via `try_send` + dropped
//! counter), worker commands cap 16 (`try_send`, never block the UI
//! loop). Shutdown is an explicit command plus a bounded join; child
//! processes are killed on timeout and on drop.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};

/// Capacity for worker -> UI event channels.
pub(crate) const WORKER_EVENT_CAP: usize = 32;
/// Capacity for UI -> worker command channels.
pub(crate) const WORKER_CMD_CAP: usize = 16;

/// A bounded latest-wins sender: when the channel is full the new
/// value replaces nothing in the queue (std channels cannot evict),
/// so it is dropped and counted — the consumer always drains to the
/// newest queued value, which bounds staleness by the queue length.
pub(crate) struct LatestWins<T> {
    tx: SyncSender<T>,
    dropped: Arc<AtomicU64>,
}

impl<T> LatestWins<T> {
    pub(crate) fn new(tx: SyncSender<T>) -> Self {
        Self { tx, dropped: Arc::new(AtomicU64::new(0)) }
    }

    /// Non-blocking send; returns false when dropped (full) or the
    /// receiver is gone.
    pub(crate) fn try_send(&self, value: T) -> bool {
        match self.tx.try_send(value) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
            Err(TrySendError::Disconnected(_)) => false,
        }
    }

    pub(crate) fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Shared dropped counter for the owning handle.
    pub(crate) fn dropped_counter(&self) -> Arc<AtomicU64> {
        self.dropped.clone()
    }
}

/// Creates a bounded worker-event channel pair.
pub(crate) fn event_channel<T>() -> (LatestWins<T>, Receiver<T>) {
    let (tx, rx) = sync_channel(WORKER_EVENT_CAP);
    (LatestWins::new(tx), rx)
}

/// Creates a bounded worker-command channel pair.
pub(crate) fn cmd_channel<T>() -> (SyncSender<T>, Receiver<T>) {
    sync_channel(WORKER_CMD_CAP)
}

#[cfg(test)]
mod workers_tests {
    use super::*;

    #[test]
    fn hundred_events_cap32_no_deadlock() {
        let (tx, rx) = event_channel::<u32>();
        for i in 0..100 {
            tx.try_send(i);
        }
        assert_eq!(tx.dropped(), 68);
        let drained: Vec<u32> = rx.try_iter().collect();
        assert_eq!(drained.len(), WORKER_EVENT_CAP);
        assert_eq!(*drained.last().unwrap(), 31);
    }
}
