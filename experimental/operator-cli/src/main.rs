//! `cellctl-operator` — std-side driver for `operator_apis`.
//!
//! See the crate-level Cargo.toml comment for the rationale (TLS 1.2 vs.
//! TLS 1.3-only embedded-tls). Functionally this binary mirrors the
//! `cellctl operator` subcommand:
//!
//!   cellctl-operator status --operator orange --msisdn <m> --offline-token <t> [--device-token <d>]
//!   cellctl-operator status --operator play24 --user-id <uid> --cookies "JSID;XSRF[;ROUTE]" [--msisdn <m>]
//!   cellctl-operator login  --operator play24 --msisdn <m>
//!
//! Exit codes mirror the no_std side: 0 success, 1 runtime error, 64
//! usage error.

use std::process::ExitCode;

mod ureq_client;

use ureq_client::UreqClient;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let verb = args.next();
    let rest: Vec<String> = args.collect();

    match verb.as_deref() {
        Some("status") => match parse_args(&rest) {
            Ok(parsed) => match run_status(parsed) {
                Ok(()) => ExitCode::from(0),
                Err(CliError::Usage(m)) => {
                    eprintln!("{m}");
                    ExitCode::from(64)
                }
                Err(CliError::Runtime(m)) => {
                    eprintln!("{m}");
                    ExitCode::from(1)
                }
            },
            Err(e) => exit_with_error(e),
        },
        Some("login") => match parse_args(&rest) {
            Ok(parsed) => match run_login(parsed) {
                Ok(()) => ExitCode::from(0),
                Err(CliError::Usage(m)) => {
                    eprintln!("{m}");
                    ExitCode::from(64)
                }
                Err(CliError::Runtime(m)) => {
                    eprintln!("{m}");
                    ExitCode::from(1)
                }
            },
            Err(e) => exit_with_error(e),
        },
        Some("--help") | Some("-h") | Some("help") | None => {
            println!("{USAGE}");
            ExitCode::from(0)
        }
        Some(other) => {
            eprintln!("unknown verb: {other}");
            eprintln!("{USAGE}");
            ExitCode::from(64)
        }
    }
}

fn exit_with_error(e: CliError) -> ExitCode {
    match e {
        CliError::Usage(m) => {
            eprintln!("{m}");
            ExitCode::from(64)
        }
        CliError::Runtime(m) => {
            eprintln!("{m}");
            ExitCode::from(1)
        }
    }
}

const USAGE: &str = "usage:
  cellctl-operator status --operator orange --msisdn <m> --offline-token <t> [--device-token <d>]
  cellctl-operator status --operator play24 --user-id <uid> --cookies \"JSID;XSRF[;ROUTE]\" [--msisdn <m>]
  cellctl-operator login  --operator play24 --msisdn <m>
        Drives oauth.play.pl/oauth/authorize-ip and prints the minted
        JSESSIONID / XSRF-TOKEN / ROUTEID and the OAuth `code` to stdout.
        Must run from a Play SIM (the IdP only mints cookies for requests
        transiting Play's GGSN); off-network you'll see a typed error.";

#[derive(Debug)]
enum CliError {
    Usage(String),
    Runtime(String),
}

#[derive(Debug, Default)]
struct Args {
    operator: Option<Operator>,
    msisdn: Option<String>,
    offline_token: Option<String>,
    device_token: Option<String>,
    user_id: Option<String>,
    cookies: Option<String>,
}

#[derive(Debug, Eq, PartialEq)]
enum Operator {
    Orange,
    Play24,
}

fn parse_args(args: &[String]) -> Result<Args, CliError> {
    let mut out = Args::default();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let a = arg.as_str();
        if let Some(v) = a.strip_prefix("--operator=") {
            out.operator = Some(parse_operator(v)?);
        } else if a == "--operator" {
            let v = iter
                .next()
                .ok_or_else(|| CliError::Usage("--operator needs a value".into()))?;
            out.operator = Some(parse_operator(v)?);
        } else if let Some(v) = a.strip_prefix("--msisdn=") {
            out.msisdn = Some(v.into());
        } else if a == "--msisdn" {
            out.msisdn = Some(
                iter.next()
                    .ok_or_else(|| CliError::Usage("--msisdn needs a value".into()))?
                    .clone(),
            );
        } else if let Some(v) = a.strip_prefix("--offline-token=") {
            out.offline_token = Some(v.into());
        } else if a == "--offline-token" {
            out.offline_token = Some(
                iter.next()
                    .ok_or_else(|| CliError::Usage("--offline-token needs a value".into()))?
                    .clone(),
            );
        } else if let Some(v) = a.strip_prefix("--device-token=") {
            out.device_token = Some(v.into());
        } else if a == "--device-token" {
            out.device_token = Some(
                iter.next()
                    .ok_or_else(|| CliError::Usage("--device-token needs a value".into()))?
                    .clone(),
            );
        } else if let Some(v) = a.strip_prefix("--user-id=") {
            out.user_id = Some(v.into());
        } else if a == "--user-id" {
            out.user_id = Some(
                iter.next()
                    .ok_or_else(|| CliError::Usage("--user-id needs a value".into()))?
                    .clone(),
            );
        } else if let Some(v) = a.strip_prefix("--cookies=") {
            out.cookies = Some(v.into());
        } else if a == "--cookies" {
            out.cookies = Some(
                iter.next()
                    .ok_or_else(|| CliError::Usage("--cookies needs a value".into()))?
                    .clone(),
            );
        } else if a == "--help" || a == "-h" {
            return Err(CliError::Usage(USAGE.into()));
        } else {
            return Err(CliError::Usage(format!("unrecognised argument: {a}")));
        }
    }
    if out.operator.is_none() {
        return Err(CliError::Usage(
            "--operator <orange|play24> is required".into(),
        ));
    }
    Ok(out)
}

fn parse_operator(s: &str) -> Result<Operator, CliError> {
    match s {
        "orange" => Ok(Operator::Orange),
        "play24" => Ok(Operator::Play24),
        other => Err(CliError::Usage(format!(
            "unknown operator `{other}` (expected orange or play24)"
        ))),
    }
}

fn run_status(args: Args) -> Result<(), CliError> {
    let mut http = UreqClient::new();
    let status = match args.operator.as_ref().expect("checked in parse_args") {
        Operator::Orange => {
            use operator_apis::orange;
            let msisdn = args.msisdn.as_deref().ok_or_else(|| {
                CliError::Usage("--msisdn is required for --operator orange".into())
            })?;
            let token = args.offline_token.as_deref().ok_or_else(|| {
                CliError::Usage("--offline-token is required for --operator orange".into())
            })?;
            let mut creds = orange::Credentials::new(msisdn, token);
            if let Some(dt) = args.device_token.as_deref() {
                creds = creds.with_device_token(dt);
            }
            let outcome = orange::status(&mut http, &creds).map_err(|e| {
                // Rotation happens on the login leg, before the account call.
                // If that call then fails, the saved offline_token may already
                // be dead — print the replacement anyway or the user is locked
                // out with no headless path back.
                report_rotation(e.rotated.as_ref());
                CliError::Runtime(format!("orange: {}", e.error))
            })?;
            report_rotation(outcome.rotated.as_ref());
            outcome.account
        }
        Operator::Play24 => {
            use operator_apis::play24;
            let user_id = args.user_id.as_deref().ok_or_else(|| {
                CliError::Usage("--user-id is required for --operator play24".into())
            })?;
            let cookies_raw = args.cookies.as_deref().ok_or_else(|| {
                CliError::Usage(
                    "--cookies \"JSID;XSRF[;ROUTE]\" is required for --operator play24".into(),
                )
            })?;
            let cookies = parse_play24_cookies(cookies_raw)?;
            let mut creds = play24::Credentials::new(user_id, cookies);
            if let Some(m) = args.msisdn.as_deref() {
                creds = creds.with_msisdn(m);
            }
            play24::status(&mut http, &creds)
                .map_err(|e| CliError::Runtime(format!("play24: {e}")))?
        }
    };
    let s = serde_json::to_string(&status)
        .map_err(|e| CliError::Runtime(format!("encode AccountStatus: {e}")))?;
    println!("{s}");
    Ok(())
}

/// Print the "Orange rotated your offline token" hint when the login leg
/// minted replacement credentials. No-op for `None`. Mirrors the
/// `cellctl operator status` hint.
fn report_rotation(rotated: Option<&operator_apis::orange::BootstrappedCredentials>) {
    let Some(rotated) = rotated else {
        return;
    };
    eprintln!();
    eprintln!("NOTE: Orange rotated your offline token. Update your saved credentials:");
    eprintln!("  --offline-token {}", rotated.offline_token);
    if let Some(dt) = rotated.device_token.as_deref() {
        eprintln!("  --device-token  {dt}");
    }
    eprintln!();
}

fn run_login(args: Args) -> Result<(), CliError> {
    let msisdn = args
        .msisdn
        .as_deref()
        .ok_or_else(|| CliError::Usage("--msisdn is required for `login`".into()))?;
    match args.operator.as_ref().expect("checked in parse_args") {
        Operator::Play24 => {}
        Operator::Orange => {
            return Err(CliError::Usage(
                "login --operator orange not implemented (no SMS-OTP wire spec yet)".into(),
            ));
        }
    }

    let mut http = UreqClient::new();
    let (cookies, code) = operator_apis::play24::sim_auto_login(&mut http, msisdn)
        .map_err(|e| CliError::Runtime(format!("play24 login: {e}")))?;

    // Hand-roll the JSON: `Cookies` deliberately scrubs its values in
    // `Debug`; `serde::Serialize` would either expose the secrets or
    // duplicate the redaction logic. Inlining the format here keeps the
    // intent ("dump the secrets the operator just minted") explicit.
    let v = serde_json::json!({
        "oauth_code": code,
        "cookies": {
            "jsessionid": cookies.jsessionid,
            "xsrf_token": cookies.xsrf_token,
            "route_id": cookies.route_id,
        }
    });
    println!(
        "{}",
        serde_json::to_string(&v)
            .map_err(|e| CliError::Runtime(format!("encode login result: {e}")))?
    );
    Ok(())
}

/// Mirror of `src/cli/subcommands/operator.rs::parse_play24_cookies` —
/// kept as a small standalone copy rather than re-exported because the
/// no_std crate's CLI parsing isn't a public API and pulling it across
/// the std boundary would force a feature-gating contortion that buys
/// nothing.
fn parse_play24_cookies(raw: &str) -> Result<operator_apis::play24::Cookies, CliError> {
    use operator_apis::play24::Cookies;

    let mut jsid: Option<String> = None;
    let mut xsrf: Option<String> = None;
    let mut route: Option<String> = None;
    for part in raw.split(';') {
        let p = part.trim();
        if let Some((k, v)) = p.split_once('=') {
            match k.trim() {
                "JSESSIONID" => jsid = Some(v.into()),
                "XSRF-TOKEN" => xsrf = Some(v.into()),
                "ROUTEID" => route = Some(v.into()),
                _ => {}
            }
        }
    }
    if let (Some(j), Some(x)) = (jsid, xsrf) {
        let mut c = Cookies::new(j, x);
        if let Some(r) = route {
            c = c.with_route_id(r);
        }
        return Ok(c);
    }

    let parts: Vec<&str> = raw.split(';').map(|s| s.trim()).collect();
    if parts.len() < 2 {
        return Err(CliError::Usage(
            "--cookies expects \"JSID;XSRF[;ROUTE]\" or full cookie header".into(),
        ));
    }
    let mut c = operator_apis::play24::Cookies::new(parts[0], parts[1]);
    if let Some(r) = parts.get(2).filter(|s| !s.is_empty()) {
        c = c.with_route_id(*r);
    }
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_args_rejects_missing_operator() {
        let err =
            parse_args(&["--msisdn".into(), "48000000000".into()]).expect_err("--operator missing");
        match err {
            CliError::Usage(m) => assert!(m.contains("--operator")),
            other => panic!("expected Usage, got {other:?}"),
        }
    }

    #[test]
    fn parse_args_accepts_login_form() {
        let a = parse_args(&[
            "--operator".into(),
            "play24".into(),
            "--msisdn".into(),
            "48000000000".into(),
        ])
        .unwrap();
        assert_eq!(a.operator, Some(Operator::Play24));
        assert_eq!(a.msisdn.as_deref(), Some("48000000000"));
    }

    #[test]
    fn parse_play24_cookies_short_form() {
        let c = parse_play24_cookies("J;X;.2").unwrap();
        assert_eq!(c.jsessionid, "J");
        assert_eq!(c.xsrf_token, "X");
        assert_eq!(c.route_id.as_deref(), Some(".2"));
    }

    #[test]
    fn parse_play24_cookies_header_form() {
        let c = parse_play24_cookies("JSESSIONID=abc; XSRF-TOKEN=def; ROUTEID=.2").unwrap();
        assert_eq!(c.jsessionid, "abc");
        assert_eq!(c.xsrf_token, "def");
        assert_eq!(c.route_id.as_deref(), Some(".2"));
    }
}
