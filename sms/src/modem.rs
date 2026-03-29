use alloc::vec::Vec;
use core::time::Duration;

pub use at_codec::commands::cmgl::CmglEntry;

use crate::error::SmsErr;
use crate::model::UssdResponse;

pub trait ModemBus {
    /// Bring the modem to a known state ready for SMS / USSD work.
    /// Implementations must verify the SIM is ready (returning
    /// `SmsErr::SimNotReady` if not) and set the message format,
    /// preferred storage, and URC routing the rest of the trait expects.
    /// Idempotent: safe to call once at CLI startup or once per daemon
    /// loop iteration.
    fn reconcile(&mut self) -> Result<(), SmsErr>;
    fn list(&mut self, status: u8) -> Result<Vec<CmglEntry>, SmsErr>;
    fn read_idx(&mut self, idx: u16) -> Result<(u8, Vec<u8>), SmsErr>;
    fn submit(&mut self, pdu: &[u8], tpdu_len: usize) -> Result<u8, SmsErr>;
    fn delete(&mut self, idx: u16, flag: Option<u8>) -> Result<(), SmsErr>;
    fn ussd(&mut self, code: &str, timeout: Duration) -> Result<UssdResponse, SmsErr>;
}
