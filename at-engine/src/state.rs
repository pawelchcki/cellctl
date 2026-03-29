//! Modem-state bitfield, populated by URC handler and consumed by the
//! scheduler's precondition gate.

use core::sync::atomic::{AtomicU8, Ordering};

use at_codec::command::PreconditionMask;

/// Atomic so a future move of URC dispatch off the engine thread doesn't
/// require a type change. Today the engine is synchronous and handlers run
/// on the dispatch thread (see `crate::urc`); the bits are still independent
/// (set/clear via fetch_or/fetch_and) so the relaxed-vs-acq/rel choice would
/// hold either way.
pub struct ModemState(AtomicU8);

impl ModemState {
    pub const fn new() -> Self {
        Self(AtomicU8::new(0))
    }

    pub fn snapshot(&self) -> PreconditionMask {
        PreconditionMask::from_bits(self.0.load(Ordering::Acquire))
    }

    pub fn set(&self, bits: PreconditionMask) {
        self.0.fetch_or(bits.bits(), Ordering::AcqRel);
    }

    pub fn clear(&self, bits: PreconditionMask) {
        self.0.fetch_and(!bits.bits(), Ordering::AcqRel);
    }
}

impl Default for ModemState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_and_clear() {
        let s = ModemState::new();
        assert!(s.snapshot().is_empty());

        s.set(PreconditionMask::SIM_READY);
        assert!(s.snapshot().contains(PreconditionMask::SIM_READY));
        assert!(!s.snapshot().contains(PreconditionMask::REGISTERED));

        s.set(PreconditionMask::REGISTERED);
        assert!(s
            .snapshot()
            .contains(PreconditionMask::SIM_READY.union(PreconditionMask::REGISTERED)));

        s.clear(PreconditionMask::SIM_READY);
        assert!(!s.snapshot().contains(PreconditionMask::SIM_READY));
        assert!(s.snapshot().contains(PreconditionMask::REGISTERED));
    }
}
