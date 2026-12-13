use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// A point-in-time snapshot of the batch copy actor's metrics.
///
/// Obtained on demand via `Copier::metrics()`. Every value is a plain
/// copy, safe to share across threads and cheap to derive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchCopyMetrics {
    /// Wall-clock time since the actor was spawned.
    pub uptime: Duration,
    /// Total number of messages (rows) received by the actor.
    pub total_messages: u64,
    /// Total number of rows successfully committed to the database.
    pub rows_flushed: u64,
    /// Total number of rows discarded due to failed COPY operations.
    pub rows_discarded: u64,
    /// Total number of flush operations executed.
    pub flush_count: u64,
    /// Number of rows currently buffered, awaiting a flush.
    pub buffered_rows: u64,
    /// Duration of the most recent flush operation.
    pub last_flush_duration: Duration,
    /// Longest flush duration observed since the actor was spawned.
    pub max_flush_duration: Duration,
}

impl BatchCopyMetrics {
    /// Average throughput in messages (rows) per second since spawn.
    ///
    /// Returns `0.0` if uptime is below nanosecond resolution, avoiding
    /// division by zero.
    pub fn messages_per_second(&self) -> f64 {
        let secs = self.uptime.as_secs_f64();
        if secs > 0.0 {
            self.total_messages as f64 / secs
        } else {
            0.0
        }
    }
}

/// Lock-free metrics state shared between the actor task and any number
/// of `Copier` clones. All counters use `Relaxed` ordering: we only need
/// atomicity, not synchronization with other memory operations.
#[derive(Debug)]
pub(crate) struct ActorMetrics {
    started: Instant,
    total_messages: AtomicU64,
    rows_flushed: AtomicU64,
    rows_discarded: AtomicU64,
    flush_count: AtomicU64,
    buffered_rows: AtomicU64,
    last_flush_duration_ns: AtomicU64,
    max_flush_duration_ns: AtomicU64,
}

impl ActorMetrics {
    pub(crate) fn new() -> Self {
        Self {
            started: Instant::now(),
            total_messages: AtomicU64::new(0),
            rows_flushed: AtomicU64::new(0),
            rows_discarded: AtomicU64::new(0),
            flush_count: AtomicU64::new(0),
            buffered_rows: AtomicU64::new(0),
            last_flush_duration_ns: AtomicU64::new(0),
            max_flush_duration_ns: AtomicU64::new(0),
        }
    }

    /// Called once per received message (row insert).
    pub(crate) fn record_message(&self) {
        self.total_messages.fetch_add(1, Ordering::Relaxed);
    }

    /// Called after a flush completes.
    ///
    /// `flushed` is the number of rows committed (0 on failure); `discarded`
    /// is the number of rows lost to a failed COPY.
    pub(crate) fn record_flush(&self, flushed: u64, discarded: u64, duration: Duration) {
        self.flush_count.fetch_add(1, Ordering::Relaxed);
        let ns = duration.as_nanos() as u64;
        self.last_flush_duration_ns.store(ns, Ordering::Relaxed);
        self.max_flush_duration_ns.fetch_max(ns, Ordering::Relaxed);
        self.rows_flushed.fetch_add(flushed, Ordering::Relaxed);
        self.rows_discarded.fetch_add(discarded, Ordering::Relaxed);
    }

    /// Called by the actor with the current buffer length after mutations.
    pub(crate) fn set_buffered_rows(&self, len: usize) {
        self.buffered_rows.store(len as u64, Ordering::Relaxed);
    }

    /// Build a snapshot of all metrics.
    pub(crate) fn snapshot(&self) -> BatchCopyMetrics {
        BatchCopyMetrics {
            uptime: self.started.elapsed(),
            total_messages: self.total_messages.load(Ordering::Relaxed),
            rows_flushed: self.rows_flushed.load(Ordering::Relaxed),
            rows_discarded: self.rows_discarded.load(Ordering::Relaxed),
            flush_count: self.flush_count.load(Ordering::Relaxed),
            buffered_rows: self.buffered_rows.load(Ordering::Relaxed),
            last_flush_duration: Duration::from_nanos(
                self.last_flush_duration_ns.load(Ordering::Relaxed),
            ),
            max_flush_duration: Duration::from_nanos(
                self.max_flush_duration_ns.load(Ordering::Relaxed),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_starts_at_zero() {
        let m = ActorMetrics::new();
        let s = m.snapshot();
        assert_eq!(s.total_messages, 0);
        assert_eq!(s.rows_flushed, 0);
        assert_eq!(s.rows_discarded, 0);
        assert_eq!(s.flush_count, 0);
        assert_eq!(s.buffered_rows, 0);
        assert_eq!(s.last_flush_duration, Duration::from_nanos(0));
        assert_eq!(s.max_flush_duration, Duration::from_nanos(0));
        assert_eq!(s.messages_per_second(), 0.0);
    }

    #[test]
    fn messages_and_flushes_accumulate() {
        let m = ActorMetrics::new();
        m.record_message();
        m.record_message();
        m.record_message();
        m.set_buffered_rows(3);
        m.record_flush(3, 0, Duration::from_millis(2));
        m.record_flush(0, 2, Duration::from_millis(5));
        m.set_buffered_rows(0);

        let s = m.snapshot();
        assert_eq!(s.total_messages, 3);
        assert_eq!(s.rows_flushed, 3);
        assert_eq!(s.rows_discarded, 2);
        assert_eq!(s.flush_count, 2);
        assert_eq!(s.buffered_rows, 0);
        assert_eq!(s.last_flush_duration, Duration::from_millis(5));
        assert_eq!(s.max_flush_duration, Duration::from_millis(5));
    }

    #[test]
    fn failed_flush_records_discards() {
        let m = ActorMetrics::new();
        m.record_flush(0, 7, Duration::from_millis(1));
        let s = m.snapshot();
        assert_eq!(s.rows_flushed, 0);
        assert_eq!(s.rows_discarded, 7);
        assert_eq!(s.flush_count, 1);
    }
}
