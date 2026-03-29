//! Per-modem cache of the last-known serving cell.
//!
//! In 3GPP terms the *serving cell* is the cell the UE is currently camped
//! on; we track the operator (PLMN + alpha name), the radio access
//! technology (AcT), and the cell identity (TAC + cell ID). Stale state
//! survives transient query failures so subsequent metrics keep their
//! `operator:`/`tac:`/`cell_id:` tags. TAC and cell ID are gated on
//! registration: when `cereg.registered = false`, the values reported are
//! scan artefacts and would otherwise leak stale tower info into tags.
//!
//! Persistence-across-restart is a separate concern that would live in the
//! daemon top-level; this module only owns the in-process cache.

use alloc::string::String;

use at_codec::plmn::Plmn;

/// Last-known serving-cell attributes for one modem.
///
/// Fields are private so external callers can't bypass the
/// "registered gates TAC/CI" and "sticky on absence" rules — every write
/// must go through one of the `update_*` methods. Read access is exposed
/// via accessors.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ServingCell {
    operator: Option<String>,
    plmn: Option<Plmn>,
    act: Option<u8>,
    tac: Option<u32>,
    cell_id: Option<u32>,
}

impl ServingCell {
    pub fn operator(&self) -> Option<&str> {
        self.operator.as_deref()
    }
    pub fn plmn(&self) -> Option<&Plmn> {
        self.plmn.as_ref()
    }
    pub fn act(&self) -> Option<u8> {
        self.act
    }
    pub fn tac(&self) -> Option<u32> {
        self.tac
    }
    pub fn cell_id(&self) -> Option<u32> {
        self.cell_id
    }

    /// Seed a `ServingCell` with explicit values. Intended for tests and a
    /// future persistence-restore path; normal in-process updates flow
    /// through `update_*`. Bypassing the gating is the point — callers
    /// reconstructing state from disk already know it was registered when
    /// captured.
    pub fn restore(
        operator: Option<String>,
        plmn: Option<Plmn>,
        act: Option<u8>,
        tac: Option<u32>,
        cell_id: Option<u32>,
    ) -> Self {
        Self {
            operator,
            plmn,
            act,
            tac,
            cell_id,
        }
    }

    /// Update with what the modem reported in this tick. `registered` gates
    /// the TAC/CI overwrite — when not registered, stale values are kept so
    /// metrics retain the last-known cell tag set.
    pub fn update_from_cereg(
        &mut self,
        registered: bool,
        tac: Option<u32>,
        cell_id: Option<u32>,
        act: Option<u8>,
    ) {
        if let Some(a) = act {
            self.act = Some(a);
        }
        if registered {
            self.tac = tac;
            self.cell_id = cell_id;
        }
    }

    pub fn update_from_cops(&mut self, operator: Option<String>, plmn: Option<Plmn>) {
        if operator.is_some() {
            self.operator = operator;
        }
        if plmn.is_some() {
            self.plmn = plmn;
        }
    }

    /// Update the cached AcT (radio access technology) when the source
    /// reported one. Either CEREG or COPS may carry it; sticky on absence.
    pub fn update_act(&mut self, act: Option<u8>) {
        if let Some(a) = act {
            self.act = Some(a);
        }
    }
}

/// Sanitise an operator string for tag use: replace any character outside
/// `[A-Za-z0-9._-]` with `_` (whitespace falls under "outside the allowlist"
/// and is replaced rather than dropped, so position is preserved). Mirrors
/// what the shell `tr` pipeline did, keeping the dashboard's existing tag
/// values stable.
pub fn sanitise_operator(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn registered_overwrites_tac_ci() {
        let mut s = ServingCell::default();
        s.update_from_cereg(true, Some(0x01A4), Some(0xB7C901), Some(7));
        assert_eq!(s.tac(), Some(0x01A4));
        assert_eq!(s.cell_id(), Some(0xB7C901));
        assert_eq!(s.act(), Some(7));
    }

    #[test]
    fn unregistered_preserves_tac_ci_but_updates_act() {
        let mut s = ServingCell::restore(None, None, Some(7), Some(0x01A4), Some(0xB7C901));
        s.update_from_cereg(false, Some(0xDEAD), Some(0xBEEF), Some(9));
        // tac/ci preserved
        assert_eq!(s.tac(), Some(0x01A4));
        assert_eq!(s.cell_id(), Some(0xB7C901));
        // act may still be reported reliably during scan
        assert_eq!(s.act(), Some(9));
    }

    #[test]
    fn sanitise_replaces_non_alnum() {
        assert_eq!(sanitise_operator("T-Mobile"), "T-Mobile");
        assert_eq!(sanitise_operator("Foo Bar"), "Foo_Bar");
        assert_eq!(sanitise_operator("AT&T"), "AT_T");
        assert_eq!(sanitise_operator(""), "");
    }

    #[test]
    fn cops_only_overwrites_when_present() {
        let original = Plmn::from_numeric(b"26002").unwrap();
        let mut s = ServingCell::restore(Some("X".to_string()), Some(original), None, None, None);
        s.update_from_cops(None, None);
        assert_eq!(s.operator(), Some("X"));
        assert_eq!(s.plmn().copied(), Some(original));
    }
}
