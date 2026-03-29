use core::time::Duration;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WaitStrategy {
    /// Tail-watch the storage layer (used when the cellctl daemon is
    /// running and persisting received SMSes to JSONL).
    TailWatch,
    /// Drive `ModemBus::list(4)` on a periodic poll loop. Used when no
    /// daemon is up — the CLI owns the modem for the duration of `wait`.
    Poll { interval: Duration },
}
