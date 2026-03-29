//! Re-export shim: `cellctl::at::*` paths resolve to `at-codec`. CLI
//! dispatch glue (`cli_dispatch_json`, `CLI_COMMANDS`) stays here
//! because it depends on `crate::engine::session::Session`, which
//! `at-codec` deliberately does not pull in.

pub use at_codec::{command, parser};

pub mod commands {
    //! Re-exports per-command codecs from `at-codec`, plus CLI dispatch glue
    //! that depends on `engine::Session` and so cannot live in the codec
    //! crate.

    pub use at_codec::commands::*;

    /// Register AT commands for CLI dispatch in one place. Each entry
    /// pairs a wire-format display name with a unit-struct command type
    /// that implements `AtCommand`. The response types must
    /// `derive(Serialize)`. The macro produces:
    ///
    /// - `CLI_COMMANDS: &[&str]` — canonical order for `--list` / `--all`
    /// - `cli_dispatch_json(name, session)` — runs one command and returns
    ///   the typed response serialised to compact JSON, or a stringified
    ///   `DispatchErr` on failure. Unknown names produce
    ///   `Err("unknown ...")`.
    ///
    /// The CLI surface is read-only as far as caller-supplied arguments
    /// go: only commands that take no caller parameters are listed.
    /// Some entries do carry literal subcommand selectors baked into the
    /// wire string (`+EDMFAPP=6,N`, `+EPBSE=?`, `+ELTEBWINFO=1`) — those
    /// pick a fixed read-side variant, not a caller value, so they
    /// remain valid here. Genuine setters that take caller values
    /// (e.g. `AT+CEREG=<n>`, `AT+CFUN=<fun>`) are deliberately omitted.
    macro_rules! at_command_table {
        ( $( $name:literal => $cmd_path:path ),+ $(,)? ) => {
            /// Wire-format names of read-only AT commands the CLI can
            /// dispatch. Order is the canonical sweep order used by `--all`.
            pub const CLI_COMMANDS: &[&str] = &[ $( $name ),+ ];

            /// Dispatch one command by wire-format name. On success returns
            /// the typed response serialised to compact JSON. On failure
            /// returns a `Debug` rendering of `DispatchErr`.
            pub fn cli_dispatch_json<T: $crate::engine::transport::Transport>(
                name: &str,
                session: &mut $crate::engine::session::Session<T>,
            ) -> ::core::result::Result<::alloc::string::String, ::alloc::string::String> {
                match name {
                    $(
                        $name => match session.dispatch(&$cmd_path) {
                            Ok(r) => ::serde_json::to_string(&r)
                                .map_err(|e| ::alloc::format!("serialize: {e}")),
                            Err(e) => Err(::alloc::format!("{:?}", e)),
                        },
                    )+
                    _ => Err(::alloc::format!("unknown AT command: {}", name)),
                }
            }
        };
    }

    at_command_table! {
        "+CSQ"             => csq::Csq,
        "+CESQ"            => cesq::Cesq,
        "+CEREG?"          => cereg::CeregQuery,
        "+COPS?"           => cops::CopsQuery,
        "+CSCON?"          => cscon::CsconQuery,
        "+CGACT?"          => cgact::CgactQuery,
        "+CPMS?"           => cpms::CpmsQuery,
        "+ETHERMAL?"       => ethermal::EthermalQuery,
        "+CEER"            => ceer::CeerQuery,
        "+ECAINFO?"        => ecainfo::EcainfoQuery,
        "+EDMFAPP=6,1"     => edmfapp_6_1::Edmfapp61,
        "+EDMFAPP=6,2"     => edmfapp_6_2::Edmfapp62,
        "+EDMFAPP=6,3"     => edmfapp_6_3::Edmfapp63,
        "+EDMFAPP=6,4"     => edmfapp_6_4::Edmfapp64,
        "+EDMFAPP=6,5"     => edmfapp_6_5::Edmfapp65,
        "+EDMFAPP=6,6"     => edmfapp_6_6::Edmfapp66,
        "+EDMFAPP=6,8"     => edmfapp_6_8::Edmfapp68,
        "+ELATENCY?"       => elatency::ElatencyQuery,
        "+EREJINFO?"       => erejinfo::ErejinfoQuery,
        "+CFUN?"           => cfun::CfunQuery,
        "+CMGF?"           => cmgf::CmgfQuery,
        "+CNMI?"           => cnmi::CnmiQuery,
        "+CPIN?"           => cpin::CpinQuery,
        "+EREG?"           => ereg::EregQuery,
        "+EGREG?"          => egreg::EgregQuery,
        "+EOPS?"           => eops::EopsQuery,
        "+EGTYPE?"         => egtype::EgtypeQuery,
        "+EFUN?"           => efun::EfunQuery,
        "+EDRAT?"          => edrat::EdratQuery,
        "+EHSM?"           => ehsm::EhsmQuery,
        "+EREGINFO?"       => ereginfo::EreginfoQuery,
        "+EREGCHK?"        => eregchk::EregchkQuery,
        "+C5GREG?"         => c5greg::C5gregQuery,
        "+ECMPCID?"        => ecmpcid::EcmpcidQuery,
        "+EPBSEH?"         => epbseh::EpbsehQuery,
        "+EPBSE=?"         => epbse::EpbseTestQuery,
        "+ELTEBWINFO?"     => eltebwinfo::EltebwinfoQuery,
        "+ELTEBWINFO=1"    => eltebwinfo_1::Eltebwinfo1,
        "+ERFIDX?"         => erfidx::ErfidxQuery,
        "+ESLOTSINFO?"     => eslotsinfo::EslotsinfoQuery,
        "+EFPLMN?"         => efplmn::EfplmnQuery,
        "+ESPN?"           => espn::EspnQuery,
        "+EFMCC?"          => efmcc::EfmccQuery,
        "+EUEDRX?"         => euedrx::EuedrxQuery,
        "+EPLWTH?"         => eplwth::EplwthQuery,
        "+ENWBDINFO?"      => enwbdinfo::EnwbdinfoQuery,
        "+ECSRA?"          => ecsra::EcsraQuery,
        "+ELCE?"           => elce::ElceQuery,
        "+EMEMS?"          => emems::EmemsQuery,
        "+ECELL?"          => ecell::EcellQuery,
        "+GTDUALSIM?"      => gtdualsim::GtdualsimQuery,
        "+GTHOSTRFSTATUS?" => fibocom::host_rf_status::GtHostRfStatus,
        "+GTTHERMAL?"      => fibocom::thermal::GtThermal,
        "+GTCXPSTATE?"     => fibocom::cxp_state::GtCxpState,
        "+GTMCFWVER?"      => fibocom::mcfw_ver::GtMcfwVer,
        "+GTPCBVERSET?"    => fibocom::pcb_ver_set::GtPcbVerSet,
    }
}
