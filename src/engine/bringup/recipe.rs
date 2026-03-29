//! Bringup recipe: ordered list of typed steps the orchestrator runs.
//!
//! Each variant carries its own `AtCommand`-shaped intent plus the
//! transition the orchestrator should make on success. The recipe is built
//! from the `[modem.session]` config; the FM350 default ([`fm350_default`])
//! mirrors the FM350 attach shell script 1:1 so a router admin can read
//! either one and follow along with the other.
//!
//! The override DSL hooks (`pre_pdp`, `post_register`) referenced in the
//! plan are scaffolded as empty `Vec<OverrideStep>` slots so the recipe
//! type stays stable when override-step parsing lands later — they don't
//! emit any AT I/O until the parser populates them.

use alloc::string::String;
use alloc::vec::Vec;

use crate::at::commands::cgdcont::PdpType;
use crate::collector::config::SessionConfig;

/// One typed bringup step.
///
/// `Step` is hand-rolled rather than `Box<dyn AtCommand>` because the
/// per-variant fields (CID, APN, expected `+CFUN` mode) aren't reachable
/// through the trait, and the orchestrator switches behaviour per-variant
/// (e.g. `WaitRegistration` polls instead of doing a single dispatch).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Step {
    /// `+CPIN?` — branch on the result inside the orchestrator.
    CheckSim,
    /// `+GTDUALSIM=0` then re-cycle the radio. Issued only on the
    /// EMPTY_EUICC recovery path.
    ForceSub1,
    /// `+CGACT?` — fast-path the rest of the recipe if `<cid>,1` already.
    CheckExistingPdp { cid: u8 },
    /// `+CGDCONT=<cid>,"<pdp>","<apn>"`.
    ConfigurePdp {
        cid: u8,
        pdp_type: PdpType,
        apn: String,
    },
    /// `+EIAAPN="<apn>",<pdp_num>`. FM350-specific initial-attach hint.
    SetEiaApn { pdp_type: PdpType, apn: String },
    /// `+CFUN=4` followed by `+CFUN=1`. The two writes are bundled into a
    /// single step so the orchestrator can apply the right reprobe and
    /// settle delays without a second state in the public state machine.
    CycleRadio,
    /// Poll `+CEREG?` until `stat ∈ {1, 5}` or the budget elapses.
    WaitRegistration { timeout_secs: u32 },
    /// `+CGACT=1,<cid>` — bring the bearer up.
    ActivatePdp { cid: u8 },
    /// `+GTRNDIS=1,<cid>` — bind the kernel `rndis_host` netdev against
    /// the active PDP context. The FM350 only does RNDIS over USB; some
    /// firmware revisions return bare `ERROR` while still arming the
    /// netdev, so the orchestrator degrades gracefully on `Error`/`CME`.
    EnableRndis { cid: u8 },
    /// `+CGPADDR=<cid>` then `+GTDNS=<cid>`. Both run as one step because
    /// neither has a useful "in progress" public state — they're fast
    /// reads after the bearer is up.
    ExtractNet { cid: u8 },
    /// Override-DSL passthrough — runs `Raw(body)` and matches the
    /// `expect` substring. Currently always empty (the TOML parser
    /// doesn't ingest these yet); reserved so the type doesn't need to
    /// change when override parsing lands.
    Raw(OverrideStep),
}

/// One override step from `[[modem.session.pre_pdp]]` / `post_register`.
/// Stored as plain strings so config validation stays at the parser layer
/// and the recipe doesn't need to revalidate per-bringup.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OverrideStep {
    pub body: String,
    /// Substring the response body must contain on the OK path. `OK` for
    /// "any successful response is fine".
    pub expect: String,
    pub timeout_ms: u32,
    pub on_error: OnError,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum OnError {
    /// Stop the recipe and surface as `Failed`.
    Abort,
    /// Log and continue.
    Ignore,
    /// Retry up to `n` times before falling through to `Abort`.
    Retry(u8),
}

/// Built recipe — what `BringupOrchestrator` executes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Recipe {
    pub steps: Vec<Step>,
    pub cid: u8,
    pub registration_timeout_secs: u32,
    pub force_sub1_on_empty_euicc: bool,
}

/// Build the FM350 default recipe from a [`SessionConfig`].
///
/// Step order mirrors the FM350 attach shell script:
///   1. CheckSim (with optional ForceSub1 on EMPTY_EUICC, dispatched
///      from the orchestrator — not a separate step here)
///   2. CheckExistingPdp (fast-path)
///   3. ConfigurePdp (`+CGDCONT`)
///   4. (override hook: pre_pdp — currently empty)
///   5. SetEiaApn (`+EIAAPN`)
///   6. CycleRadio (`+CFUN=4` → `+CFUN=1`)
///   7. WaitRegistration (`+CEREG?` poll)
///   8. (override hook: post_register — currently empty)
///   9. ActivatePdp (`+CGACT=1,<cid>`)
///  10. EnableRndis (`+GTRNDIS=1,<cid>`)
///  11. ExtractNet (`+CGPADDR`, `+GTDNS`)
pub fn fm350_default(cfg: &SessionConfig) -> Recipe {
    let pdp_type = cfg.pdp_type;
    let mut steps =
        Vec::with_capacity(10 + cfg.overrides.pre_pdp.len() + cfg.overrides.post_register.len());

    steps.push(Step::CheckSim);
    steps.push(Step::CheckExistingPdp { cid: cfg.cid });
    steps.push(Step::ConfigurePdp {
        cid: cfg.cid,
        pdp_type,
        apn: cfg.apn.clone(),
    });
    // pre_pdp override hook — operator-supplied AT lines run after
    // the PDP context is configured but before EIAAPN / radio cycle.
    for o in &cfg.overrides.pre_pdp {
        steps.push(Step::Raw(o.clone()));
    }
    steps.push(Step::SetEiaApn {
        pdp_type,
        apn: cfg.apn.clone(),
    });
    steps.push(Step::CycleRadio);
    steps.push(Step::WaitRegistration {
        timeout_secs: cfg.registration_timeout_secs,
    });
    // post_register override hook — operator-supplied AT lines after
    // the network reports registered but before bearer activation.
    for o in &cfg.overrides.post_register {
        steps.push(Step::Raw(o.clone()));
    }
    steps.push(Step::ActivatePdp { cid: cfg.cid });
    steps.push(Step::EnableRndis { cid: cfg.cid });
    steps.push(Step::ExtractNet { cid: cfg.cid });

    Recipe {
        steps,
        cid: cfg.cid,
        registration_timeout_secs: cfg.registration_timeout_secs,
        force_sub1_on_empty_euicc: cfg.force_sub1_on_empty_euicc,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fm350_default_step_order() {
        let cfg = SessionConfig::default();
        let r = fm350_default(&cfg);
        assert!(matches!(r.steps[0], Step::CheckSim));
        assert!(matches!(r.steps[1], Step::CheckExistingPdp { cid: 1 }));
        assert!(matches!(
            r.steps[2],
            Step::ConfigurePdp {
                cid: 1,
                pdp_type: PdpType::Ipv4V6,
                ..
            }
        ));
        assert!(matches!(r.steps[3], Step::SetEiaApn { .. }));
        assert!(matches!(r.steps[4], Step::CycleRadio));
        assert!(matches!(
            r.steps[5],
            Step::WaitRegistration { timeout_secs: 45 }
        ));
        assert!(matches!(r.steps[6], Step::ActivatePdp { cid: 1 }));
        assert!(matches!(r.steps[7], Step::EnableRndis { cid: 1 }));
        assert!(matches!(r.steps[8], Step::ExtractNet { cid: 1 }));
    }

    #[test]
    fn fm350_default_propagates_pdp_type() {
        let cfg = SessionConfig {
            pdp_type: PdpType::Ipv6,
            ..SessionConfig::default()
        };
        let r = fm350_default(&cfg);
        match &r.steps[2] {
            Step::ConfigurePdp { pdp_type, .. } => assert_eq!(*pdp_type, PdpType::Ipv6),
            other => panic!("expected ConfigurePdp, got {other:?}"),
        }
    }

    #[test]
    fn fm350_default_empty_overrides_preserves_step_count() {
        // Default `SessionConfig` has empty pre_pdp / post_register,
        // so the spliced recipe must match the pre-overrides shape.
        let cfg = SessionConfig::default();
        let r = fm350_default(&cfg);
        assert_eq!(r.steps.len(), 9);
    }

    #[test]
    fn fm350_default_pre_pdp_override_inserted_after_configure_pdp() {
        let cfg = SessionConfig {
            overrides: crate::collector::config::SessionOverrides {
                pre_pdp: alloc::vec![OverrideStep {
                    body: "AT+CMEE=2".into(),
                    expect: "OK".into(),
                    timeout_ms: 30_000,
                    on_error: OnError::Abort,
                }],
                post_register: alloc::vec::Vec::new(),
            },
            ..SessionConfig::default()
        };
        let r = fm350_default(&cfg);
        assert_eq!(r.steps.len(), 10);
        assert!(matches!(r.steps[2], Step::ConfigurePdp { .. }));
        match &r.steps[3] {
            Step::Raw(o) => assert_eq!(o.body, "AT+CMEE=2"),
            other => panic!("expected Step::Raw at idx 3, got {other:?}"),
        }
        assert!(matches!(r.steps[4], Step::SetEiaApn { .. }));
    }

    #[test]
    fn fm350_default_propagates_cid() {
        let cfg = SessionConfig {
            cid: 3,
            ..SessionConfig::default()
        };
        let r = fm350_default(&cfg);
        assert_eq!(r.cid, 3);
        assert!(matches!(r.steps[1], Step::CheckExistingPdp { cid: 3 }));
        assert!(matches!(r.steps[6], Step::ActivatePdp { cid: 3 }));
        assert!(matches!(r.steps[7], Step::EnableRndis { cid: 3 }));
    }
}
