//! `cellctl operator` — query or bootstrap a cellular operator self-care API.
//!
//! Usage:
//!   cellctl operator bootstrap --operator orange [--bind <ip>]
//!   cellctl operator status --operator orange  --msisdn 48xxxxxxxxx --offline-token <t>
//!   cellctl operator status --operator play24  --user-id <uid> --cookies "JSID;XSRF[;ROUTE]"
//!                                              [--msisdn 48xxxxxxxxx]
//!   cellctl operator status --operator script:<name|path> [--msisdn ...] [--arg KEY=VAL]
//!
//! `status` prints one JSON object on stdout matching `operator_apis::AccountStatus`.
//! `bootstrap` (Orange only) opens the SSO login page, captures the OAuth2
//! callback on localhost:7777, and prints the `offline_token` as JSON.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use core::net::Ipv4Addr;

use nolibc_rt::{eprintln, println};
use operator_apis::{AccountStatus, HttpClient};

use crate::script as operator_script;

/// Builds the HTTP client the operator calls go out over.
///
/// Injected by the caller rather than imported, so this crate carries no
/// dependency on `cellctl`'s telemetry/transport layer — the bin passes a
/// closure that hands back its `ReqwlessClient`, and the tests can pass a
/// canned one. `bind` is the `--bind <ip>` source address, when given.
///
/// Blanket-implemented for any `Fn(Option<Ipv4Addr>) -> impl HttpClient`,
/// so callers just pass a closure.
pub trait HttpFactory {
    type Client: HttpClient;

    fn build(&self, bind: Option<Ipv4Addr>) -> Self::Client;
}

impl<F, C> HttpFactory for F
where
    F: Fn(Option<Ipv4Addr>) -> C,
    C: HttpClient,
{
    type Client = C;

    fn build(&self, bind: Option<Ipv4Addr>) -> C {
        self(bind)
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum OperatorKind {
    Orange,
    Play24,
    /// `script:<name>` or `script:<path>` — the runner resolves it via the
    /// CELLCTL_OPERATOR_PATH search path. Quoted as raw `String` because the
    /// suffix is opaque to the dispatcher.
    Script(String),
}

#[derive(Debug, Default)]
pub struct Args {
    pub operator: Option<OperatorKind>,
    pub msisdn: Option<String>,
    pub offline_token: Option<String>,
    pub device_token: Option<String>,
    pub user_id: Option<String>,
    pub cookies: Option<String>,
    pub script_args: Vec<(String, String)>,
    /// Source IPv4 to pin outgoing TCP/DNS to — `cellctl operator --bind
    /// <ip>`. Useful on a router with multiple WANs where the operator's
    /// self-care endpoint is only reachable (or only authorized) from the
    /// cellular interface's IP.
    pub bind: Option<Ipv4Addr>,
    /// `--manual`: skip the localhost callback server and prompt the user
    /// to paste the authorization code from the browser URL bar instead.
    /// Use when cellctl runs on a remote host and the browser can't reach
    /// localhost:7777 on that machine.
    pub manual: bool,
    /// `--callback-host <ip>`: bind the OAuth2 callback server on
    /// `0.0.0.0:7777` and advertise this IPv4 in the redirect_uri so a
    /// browser on the same LAN can reach it.  Defaults to `127.0.0.1`.
    pub callback_host: Option<Ipv4Addr>,
}

#[derive(Debug)]
pub enum OperatorError {
    Usage(String),
    /// An operator-apis call failed at runtime.
    Runtime(String),
}

/// Which sub-action the user asked for. Every arm reuses [`Args`] — the
/// required-field set differs but we let `run_*` enforce that so a typo in
/// the verb still surfaces as a usage error rather than a parse panic.
enum Verb {
    Status(Args),
    Login(Args),
    Bootstrap(Args),
}

pub fn dispatch<I, S, H>(args: I, http: &H) -> i32
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
    H: HttpFactory,
{
    let mut iter = args.into_iter();
    let verb = iter.next();

    let parsed = match verb.as_ref().map(|s| s.as_ref()) {
        Some("status") => parse_args(iter).map(Verb::Status),
        Some("login") => parse_args(iter).map(Verb::Login),
        Some("bootstrap") => parse_args(iter).map(Verb::Bootstrap),
        Some("--help") | Some("-h") | Some("help") | None => {
            println!("{}", usage());
            return 0;
        }
        Some(other) => {
            eprintln!("unknown verb: {other}");
            eprintln!("{}", usage());
            return 64;
        }
    };

    let result = match parsed {
        Ok(verb) => run_verb(verb, http),
        Err(e) => Err(e),
    };

    match result {
        Ok(()) => 0,
        Err(OperatorError::Usage(m)) => {
            eprintln!("{m}");
            64
        }
        Err(OperatorError::Runtime(m)) => {
            eprintln!("{m}");
            1
        }
    }
}

pub fn usage() -> &'static str {
    "usage:
  cellctl operator bootstrap --operator orange [--bind <ip>]
  cellctl operator status --operator orange --msisdn <m> --offline-token <t> [--device-token <d>] [--bind <ip>]
  cellctl operator status --operator play24 --user-id <uid> --cookies \"JSID;XSRF[;ROUTE]\" [--msisdn <m>] [--bind <ip>]
  cellctl operator status --operator script:<name|path> [--msisdn <m>] [--arg KEY=VAL]
  cellctl operator login  --operator play24 --msisdn <m> [--bind <ip>]
        Drives oauth.play.pl/oauth/authorize-ip from the bound interface;
        prints the minted JSESSIONID / XSRF-TOKEN and the OAuth `code` to
        stdout. Must run on a Play SIM (the IdP only mints cookies for
        requests transiting Play's GGSN).

  bootstrap       First-time setup: opens Orange SSO login in a browser,
                  captures the callback on localhost:7777, and prints the
                  offline_token (+ device_token if present) as JSON.
                  Save those tokens; pass them to `status` on every run.
                  Use --manual when cellctl runs on a remote host and your
                  browser can't reach localhost:7777 there — it will ask
                  you to paste the redirect URL instead.

  --bind <ipv4>   Pin outgoing TCP/DNS to this source IPv4 (interface
                  selection). Resolve with `ip -4 -o addr show <iface>`.
                  The kernel routes via the interface that owns the bound
                  IP — pass the carrier-assigned WAN IP to keep the
                  request on that modem. (Not SO_BINDTODEVICE: binding to
                  an IP that isn't on the routed interface has no effect
                  beyond setting the source IP.)"
}

pub fn parse_args<I, S>(args: I) -> Result<Args, OperatorError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out = Args::default();
    let mut iter = args.into_iter();
    while let Some(raw) = iter.next() {
        let arg = raw.as_ref();
        if let Some(v) = arg.strip_prefix("--operator=") {
            out.operator = Some(parse_operator(v)?);
        } else if arg == "--operator" {
            let v = iter
                .next()
                .ok_or_else(|| OperatorError::Usage("--operator needs a value".into()))?;
            out.operator = Some(parse_operator(v.as_ref())?);
        } else if let Some(v) = arg.strip_prefix("--msisdn=") {
            out.msisdn = Some(v.into());
        } else if arg == "--msisdn" {
            out.msisdn = Some(
                iter.next()
                    .ok_or_else(|| OperatorError::Usage("--msisdn needs a value".into()))?
                    .as_ref()
                    .into(),
            );
        } else if let Some(v) = arg.strip_prefix("--offline-token=") {
            out.offline_token = Some(v.into());
        } else if arg == "--offline-token" {
            out.offline_token = Some(
                iter.next()
                    .ok_or_else(|| OperatorError::Usage("--offline-token needs a value".into()))?
                    .as_ref()
                    .into(),
            );
        } else if let Some(v) = arg.strip_prefix("--device-token=") {
            out.device_token = Some(v.into());
        } else if arg == "--device-token" {
            out.device_token = Some(
                iter.next()
                    .ok_or_else(|| OperatorError::Usage("--device-token needs a value".into()))?
                    .as_ref()
                    .into(),
            );
        } else if let Some(v) = arg.strip_prefix("--user-id=") {
            out.user_id = Some(v.into());
        } else if arg == "--user-id" {
            out.user_id = Some(
                iter.next()
                    .ok_or_else(|| OperatorError::Usage("--user-id needs a value".into()))?
                    .as_ref()
                    .into(),
            );
        } else if let Some(v) = arg.strip_prefix("--cookies=") {
            out.cookies = Some(v.into());
        } else if arg == "--cookies" {
            out.cookies = Some(
                iter.next()
                    .ok_or_else(|| OperatorError::Usage("--cookies needs a value".into()))?
                    .as_ref()
                    .into(),
            );
        } else if let Some(v) = arg.strip_prefix("--bind=") {
            out.bind = Some(parse_bind(v)?);
        } else if arg == "--bind" {
            let v = iter
                .next()
                .ok_or_else(|| OperatorError::Usage("--bind needs an IPv4 address".into()))?;
            out.bind = Some(parse_bind(v.as_ref())?);
        } else if arg == "--arg" {
            let v = iter
                .next()
                .ok_or_else(|| OperatorError::Usage("--arg needs KEY=VALUE".into()))?;
            let (k, val) = v
                .as_ref()
                .split_once('=')
                .ok_or_else(|| OperatorError::Usage("--arg needs KEY=VALUE".into()))?;
            out.script_args.push((k.to_string(), val.to_string()));
        } else if arg == "--manual" {
            out.manual = true;
        } else if let Some(v) = arg.strip_prefix("--callback-host=") {
            out.callback_host = Some(parse_callback_host(v)?);
        } else if arg == "--callback-host" {
            let v = iter.next().ok_or_else(|| {
                OperatorError::Usage("--callback-host needs an IPv4 address".into())
            })?;
            out.callback_host = Some(parse_callback_host(v.as_ref())?);
        } else if arg == "--help" || arg == "-h" {
            return Err(OperatorError::Usage(usage().into()));
        } else {
            return Err(OperatorError::Usage(format!(
                "unrecognised argument: {arg}"
            )));
        }
    }
    if out.operator.is_none() {
        return Err(OperatorError::Usage(
            "--operator <orange|play24|script:NAME> is required".into(),
        ));
    }
    if out.manual && out.callback_host.is_some() {
        return Err(OperatorError::Usage(
            "--manual and --callback-host cannot be used together".into(),
        ));
    }
    Ok(out)
}

fn parse_bind(s: &str) -> Result<Ipv4Addr, OperatorError> {
    s.parse::<Ipv4Addr>().map_err(|_| {
        OperatorError::Usage(format!(
            "--bind expected an IPv4 dotted-quad, got `{s}` (try `ip -4 -o addr show <iface>`)"
        ))
    })
}

/// Validate `--callback-host` as an IPv4 dotted-quad. An unparsed string here
/// would leak into the advertised `redirect_uri` (unusable) while the listener
/// silently bound `0.0.0.0`, so reject it at parse time like `--bind`.
fn parse_callback_host(s: &str) -> Result<Ipv4Addr, OperatorError> {
    s.parse::<Ipv4Addr>().map_err(|_| {
        OperatorError::Usage(format!(
            "--callback-host expected an IPv4 dotted-quad, got `{s}`"
        ))
    })
}

fn parse_operator(s: &str) -> Result<OperatorKind, OperatorError> {
    match s {
        "orange" => Ok(OperatorKind::Orange),
        "play24" => Ok(OperatorKind::Play24),
        s if s.starts_with("script:") => {
            let suffix = &s["script:".len()..];
            if suffix.is_empty() {
                return Err(OperatorError::Usage(
                    "script:NAME requires a non-empty name or path".into(),
                ));
            }
            Ok(OperatorKind::Script(suffix.into()))
        }
        other => Err(OperatorError::Usage(format!(
            "unknown operator `{other}` (expected orange, play24, or script:NAME)"
        ))),
    }
}

fn run_verb<H: HttpFactory>(verb: Verb, http: &H) -> Result<(), OperatorError> {
    match verb {
        Verb::Status(args) => run(args, http),
        Verb::Login(args) => run_login(args, http),
        Verb::Bootstrap(args) => run_bootstrap(args, http),
    }
}

fn run<H: HttpFactory>(args: Args, http: &H) -> Result<(), OperatorError> {
    let status = match args.operator.as_ref().expect("checked in parse_args") {
        OperatorKind::Orange => fetch_orange(&args, http)?,
        OperatorKind::Play24 => fetch_play24(&args, http)?,
        OperatorKind::Script(name) => operator_script::run_script(name, &args)?,
    };
    print_json(&status)?;
    Ok(())
}

fn run_login<H: HttpFactory>(args: Args, http: &H) -> Result<(), OperatorError> {
    let msisdn = args
        .msisdn
        .as_deref()
        .ok_or_else(|| OperatorError::Usage("--msisdn is required for `operator login`".into()))?;

    match args.operator.as_ref().expect("checked in parse_args") {
        OperatorKind::Play24 => {}
        OperatorKind::Orange => {
            return Err(OperatorError::Usage(
                "operator login --operator orange is not implemented; tracked as issue #31".into(),
            ));
        }
        OperatorKind::Script(_) => {
            return Err(OperatorError::Usage(
                "operator login does not support --operator script:NAME (use `status` instead)"
                    .into(),
            ));
        }
    }

    let mut http = http.build(args.bind);
    let (cookies, code) = operator_apis::play24::sim_auto_login(&mut http, msisdn)
        .map_err(|e| OperatorError::Runtime(format!("play24 login: {e}")))?;

    // Hand-roll the JSON: `Cookies` deliberately scrubs its values in
    // `Debug`, so `serde::Serialize` would have to either expose the
    // secrets or duplicate the redaction logic. Easier to assemble the
    // body explicitly here, where the intent ("dump for the operator
    // who just minted these cookies") is unambiguous.
    let route_field = match cookies.route_id.as_deref() {
        Some(r) => format!(",\"route_id\":{}", json_string(r)),
        None => String::new(),
    };
    println!(
        "{{\"oauth_code\":{code},\"cookies\":{{\"jsessionid\":{j},\"xsrf_token\":{x}{r}}}}}",
        code = json_string(&code),
        j = json_string(&cookies.jsessionid),
        x = json_string(&cookies.xsrf_token),
        r = route_field,
    );
    Ok(())
}

/// Minimal RFC 8259 string encoder. Only the characters that are illegal
/// inside a JSON string need escaping; everything else passes through.
/// Avoids dragging `serde_json::to_string` over a `String` just to wrap it
/// in quotes (cheaper, and keeps the output stable for shell consumers).
fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn fetch_orange<H: HttpFactory>(args: &Args, http: &H) -> Result<AccountStatus, OperatorError> {
    use operator_apis::orange;

    let msisdn = args
        .msisdn
        .as_deref()
        .ok_or_else(|| OperatorError::Usage("--msisdn is required for --operator orange".into()))?;
    let token = args.offline_token.as_deref().ok_or_else(|| {
        OperatorError::Usage("--offline-token is required for --operator orange".into())
    })?;

    let mut creds = orange::Credentials::new(msisdn, token);
    if let Some(dt) = args.device_token.as_deref() {
        creds = creds.with_device_token(dt);
    }

    let mut http = http.build(args.bind);
    let outcome = orange::status(&mut http, &creds).map_err(|e| {
        // Rotation happens on the login leg, before the account call. If that
        // call then fails, the saved offline_token may already be dead — print
        // the replacement anyway or the user is locked out with no headless
        // path back.
        report_rotation(e.rotated.as_ref());
        OperatorError::Runtime(format!("orange: {}", e.error))
    })?;
    report_rotation(outcome.rotated.as_ref());
    Ok(outcome.account)
}

/// Print the "Orange rotated your offline token" hint when the login leg
/// minted replacement credentials. No-op for `None`.
fn report_rotation(rotated: Option<&operator_apis::orange::BootstrappedCredentials>) {
    let Some(rotated) = rotated else {
        return;
    };
    // The gateway rotated the long-lived credentials on this re-login; the
    // caller's saved offline_token is now stale. Surface the replacement so
    // the user can update it, mirroring the bootstrap hint.
    eprintln!();
    eprintln!("NOTE: Orange rotated your offline token. Update your saved credentials:");
    eprintln!("  --offline-token {}", rotated.offline_token);
    if let Some(dt) = rotated.device_token.as_deref() {
        eprintln!("  --device-token  {dt}");
    }
    eprintln!();
}

fn fetch_play24<H: HttpFactory>(args: &Args, http: &H) -> Result<AccountStatus, OperatorError> {
    use operator_apis::play24;

    let user_id = args.user_id.as_deref().ok_or_else(|| {
        OperatorError::Usage("--user-id is required for --operator play24".into())
    })?;
    let cookies_raw = args.cookies.as_deref().ok_or_else(|| {
        OperatorError::Usage(
            "--cookies \"JSID;XSRF[;ROUTE]\" is required for --operator play24".into(),
        )
    })?;

    let cookies = parse_play24_cookies(cookies_raw)?;
    let mut creds = play24::Credentials::new(user_id, cookies);
    if let Some(m) = args.msisdn.as_deref() {
        creds = creds.with_msisdn(m);
    }

    let mut http = http.build(args.bind);
    play24::status(&mut http, &creds).map_err(|e| OperatorError::Runtime(format!("play24: {e}")))
}

/// Parse the CLI cookie string. Three forms accepted:
///   - `JSID;XSRF`
///   - `JSID;XSRF;ROUTEID`
///   - `JSESSIONID=...; XSRF-TOKEN=...; ROUTEID=...` (raw cookie header)
///
/// Strategy: try the keyed (header) form first and only accept it if both
/// `JSESSIONID` and `XSRF-TOKEN` are actually present — otherwise fall back
/// to the positional short form. This avoids misclassifying a short-form
/// value whose opaque cookie body happens to contain `=` (e.g. base64
/// padding) as malformed header form.
fn parse_play24_cookies(raw: &str) -> Result<operator_apis::play24::Cookies, OperatorError> {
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
        return Err(OperatorError::Usage(
            "--cookies expects \"JSID;XSRF[;ROUTE]\" or full cookie header".into(),
        ));
    }
    let mut c = Cookies::new(parts[0], parts[1]);
    if let Some(r) = parts.get(2).filter(|s| !s.is_empty()) {
        c = c.with_route_id(*r);
    }
    Ok(c)
}

/// Bootstrap port for the local OAuth2 callback listener.
const BOOTSTRAP_PORT: u16 = 7777;

fn run_bootstrap<H: HttpFactory>(args: Args, http: &H) -> Result<(), OperatorError> {
    match args.operator.as_ref().expect("checked in parse_args") {
        OperatorKind::Orange => bootstrap_orange(&args, http),
        OperatorKind::Play24 => Err(OperatorError::Usage(
            "bootstrap is only supported for --operator orange".into(),
        )),
        OperatorKind::Script(_) => Err(OperatorError::Usage(
            "bootstrap is only supported for --operator orange".into(),
        )),
    }
}

fn bootstrap_orange<H: HttpFactory>(args: &Args, http: &H) -> Result<(), OperatorError> {
    use operator_apis::orange;

    // Random per-run state so the listener flow can reject a callback whose
    // `state` doesn't match — otherwise, with `--callback-host` binding
    // 0.0.0.0, any host that reaches the port could race the browser and
    // inject its own `code` (OAuth session fixation).
    let state = random_state()?;
    let nonce = "cellctl-nonce";

    let code = if args.manual {
        let redirect_uri = format!("http://127.0.0.1:{BOOTSTRAP_PORT}/callback");
        let url = orange::ssolo_auth_url(&redirect_uri, &state, nonce);

        eprintln!("Open this URL in your browser to log in with your Orange account:");
        eprintln!();
        eprintln!("  {url}");
        eprintln!();
        eprintln!(
            "After logging in, the browser will try to redirect to localhost:{BOOTSTRAP_PORT}."
        );
        eprintln!("That redirect will fail (connection refused) — that's expected.");
        eprintln!("Copy the full URL from the browser address bar and paste it here:");
        eprintln!(
            "  (it looks like: http://127.0.0.1:{BOOTSTRAP_PORT}/callback?code=xxx&state=...)"
        );
        eprintln!();

        // Trim once up front — a pasted URL often carries a leading space
        // from a terminal copy, which would fail the `http` check below and
        // send the whole URL as the code.
        let pasted = read_line_stdin()?.trim().to_string();
        manual_callback_code(&pasted, &state)?
    } else {
        let callback_host = args.callback_host.unwrap_or(Ipv4Addr::LOCALHOST);
        let redirect_uri = format!("http://{callback_host}:{BOOTSTRAP_PORT}/callback");
        let url = orange::ssolo_auth_url(&redirect_uri, &state, nonce);

        eprintln!("Open this URL in your browser to log in with your Orange account:");
        eprintln!();
        eprintln!("  {url}");
        eprintln!();
        eprintln!("Waiting for callback on {redirect_uri} ...");

        // Try xdg-open (best-effort, silently ignored if not available).
        #[cfg(not(target_env = ""))]
        {
            if let Ok(argv) = nolibc_rt::process::CArgs::from_strs(&["/usr/bin/xdg-open", &url]) {
                let _ = nolibc_rt::process::spawn(&argv, nolibc_rt::process::Env::Inherit);
            }
        }

        let bind_ip = callback_host.octets();
        listen_for_oauth_callback(BOOTSTRAP_PORT, bind_ip, &state)?
    };

    let mut http = http.build(args.bind);
    let creds = orange::exchange_code(&mut http, &code, &state)
        .map_err(|e| OperatorError::Runtime(format!("orange bootstrap: {e}")))?;

    let json = serde_json::to_string(&serde_json::json!({
        "offline_token": creds.offline_token,
        "device_token": creds.device_token,
    }))
    .map_err(|e| OperatorError::Runtime(format!("encode credentials: {e}")))?;

    println!("{json}");
    eprintln!();
    eprintln!("Bootstrap complete. Pass these to `cellctl operator status`:");
    eprintln!("  --offline-token <value of offline_token>");
    if creds.device_token.is_some() {
        eprintln!("  --device-token  <value of device_token>");
    }

    Ok(())
}

/// Validate the manually pasted OAuth callback and return its code.
///
/// Raw code pastes are accepted for remote-host workflows. Full callback URL
/// pastes must also carry the expected `state`, matching the listener path's
/// CSRF check. Error strings intentionally avoid echoing the pasted URL:
/// failed pastes can contain credentials under unexpected parameter names.
fn manual_callback_code(pasted: &str, expected_state: &str) -> Result<String, OperatorError> {
    if !pasted.starts_with("http") {
        return Ok(pasted.into());
    }
    let code = parse_query_value(pasted, "code")
        .ok_or_else(|| OperatorError::Runtime("no 'code' param in pasted callback URL".into()))?;
    let state = parse_query_value(pasted, "state")
        .ok_or_else(|| OperatorError::Runtime("no 'state' param in pasted callback URL".into()))?;
    if state != expected_state {
        return Err(OperatorError::Runtime(
            "pasted callback URL state did not match pending login".into(),
        ));
    }
    Ok(code)
}

/// Bind a TCP listener on `bind_ip:port` and accept connections until one
/// carries an OAuth2 callback with a `code` and a `state` matching
/// `expected_state`, then respond with a success page and return the code.
///
/// Looping (rather than one-shot accept) is deliberate: browsers routinely
/// open speculative preconnect sockets and fetch `/favicon.ico`, any of which
/// would otherwise be mistaken for a failed callback. A callback whose `state`
/// doesn't match is answered `400` and ignored — on a `0.0.0.0` bind that's
/// what stops a racing LAN client from injecting its own `code`.
fn listen_for_oauth_callback(
    port: u16,
    bind_ip: [u8; 4],
    expected_state: &str,
) -> Result<alloc::string::String, OperatorError> {
    use rustix::net::{AddressFamily, Ipv4Addr as RIpv4, SocketAddrV4 as RSockAddrV4, SocketType};

    let listener = rustix::net::socket(AddressFamily::INET, SocketType::STREAM, None)
        .map_err(|e| OperatorError::Runtime(format!("socket: {e}")))?;

    let _ = rustix::net::sockopt::set_socket_reuseaddr(&listener, true);

    let addr = RSockAddrV4::new(
        RIpv4::new(bind_ip[0], bind_ip[1], bind_ip[2], bind_ip[3]),
        port,
    );
    rustix::net::bind(&listener, &addr)
        .map_err(|e| OperatorError::Runtime(format!("bind {:?}:{port}: {e}", bind_ip)))?;

    rustix::net::listen(&listener, 16)
        .map_err(|e| OperatorError::Runtime(format!("listen: {e}")))?;

    loop {
        let conn = match rustix::net::accept(&listener) {
            Ok(c) => c,
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => return Err(OperatorError::Runtime(format!("accept: {e}"))),
        };

        // A client that connects but never sends (browser preconnect probe,
        // port scanner) would otherwise block `read_request_line` — and thus
        // the whole bootstrap — forever. A receive timeout bounds each read so
        // the accept loop moves on to the real callback.
        let _ = rustix::net::sockopt::set_socket_timeout(
            &conn,
            rustix::net::sockopt::Timeout::Recv,
            Some(core::time::Duration::from_secs(5)),
        );

        let request = read_request_line(&conn);
        // "GET /callback?code=xxx&state=yyy HTTP/1.1"
        let code = parse_query_value(&request, "code");
        let state = parse_query_value(&request, "state");

        match code {
            Some(code) if state.as_deref() == Some(expected_state) => {
                let _ = rustix::io::write(&conn, CALLBACK_OK_RESPONSE);
                return Ok(code);
            }
            Some(_) => {
                // A callback with the wrong `state` — reject and keep waiting
                // rather than mint credentials for whoever raced the browser.
                let _ = rustix::io::write(&conn, CALLBACK_STATE_MISMATCH_RESPONSE);
            }
            None => {
                // Preconnect probe, favicon fetch, or a stray request. Answer
                // so the peer's tab doesn't hang, then keep listening.
                let _ = rustix::io::write(&conn, CALLBACK_NOT_FOUND_RESPONSE);
            }
        }
    }
}

const CALLBACK_OK_RESPONSE: &[u8] =
    b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n\
    <!doctype html><html><body>\
    <h2>Login successful</h2>\
    <p>You can close this tab and return to the terminal.</p>\
    </body></html>";

const CALLBACK_STATE_MISMATCH_RESPONSE: &[u8] =
    b"HTTP/1.1 400 Bad Request\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n\
    <!doctype html><html><body><h2>State mismatch</h2>\
    <p>This callback did not match the pending login. Ignored.</p>\
    </body></html>";

const CALLBACK_NOT_FOUND_RESPONSE: &[u8] = b"HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n";

/// Read from `conn` until the first CRLF (end of the HTTP request line) or
/// EOF, returning that line. Slow clients may split the request across
/// segments, so a single `read` isn't enough to assume the whole line arrived.
fn read_request_line(conn: &impl rustix::fd::AsFd) -> alloc::string::String {
    const MAX_READS: usize = 8;

    let mut acc: Vec<u8> = Vec::with_capacity(256);
    let mut buf = [0u8; 1024];
    let mut reads = 0;
    loop {
        match rustix::io::read(conn, &mut buf) {
            Ok(0) => break,
            Ok(n) => {
                reads += 1;
                acc.extend_from_slice(&buf[..n]);
                if let Some(pos) = acc.windows(2).position(|w| w == b"\r\n") {
                    acc.truncate(pos);
                    break;
                }
                // Bound the accumulation so a peer that never sends a CRLF
                // can't grow this unboundedly.
                if acc.len() > 8192 {
                    break;
                }
                // The socket recv timeout bounds one read; this read counter
                // bounds the whole connection so a peer trickling one byte per
                // timeout window can't wedge bootstrap indefinitely.
                if reads >= MAX_READS {
                    break;
                }
            }
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => break,
        }
    }
    alloc::string::String::from_utf8_lossy(&acc).into_owned()
}

/// 128 bits of `getrandom(2)` entropy, hex-encoded, for the OAuth `state`.
fn random_state() -> Result<alloc::string::String, OperatorError> {
    let mut buf = [0u8; 16];
    let mut filled = 0;
    while filled < buf.len() {
        match rustix::rand::getrandom(&mut buf[filled..], rustix::rand::GetRandomFlags::empty()) {
            Ok(n) if n > 0 => filled += n,
            Ok(_) => return Err(OperatorError::Runtime("getrandom returned 0 bytes".into())),
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => return Err(OperatorError::Runtime(format!("getrandom: {e}"))),
        }
    }
    let mut out = alloc::string::String::with_capacity(buf.len() * 2);
    for b in buf {
        out.push(hex_nib(b >> 4));
        out.push(hex_nib(b & 0x0f));
    }
    Ok(out)
}

/// Lowercase hex digit for a nibble (`0..=15`).
fn hex_nib(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        _ => (b'a' + (n - 10)) as char,
    }
}

/// Extract a query parameter value from either an HTTP request line or a
/// plain URL. The listener path feeds a request line
/// (`"GET /callback?code=abc&state=xyz HTTP/1.1"`); the `--manual` path feeds
/// a URL pasted from the browser (`"http://127.0.0.1:7777/callback?code=abc"`,
/// no spaces). Both yield `Some("abc")` for `"code"`.
fn parse_query_value(request_line: &str, param: &str) -> Option<alloc::string::String> {
    // A request line has a method/version around the path (spaces present); a
    // pasted URL has none, so use it whole.
    let path = if request_line.contains(' ') {
        request_line.split(' ').nth(1)?
    } else {
        request_line
    };
    let query = path.split_once('?')?.1;
    // Strip trailing " HTTP/..." from the last segment if it leaked through.
    let query = query.split(' ').next().unwrap_or(query);
    // Browser URL-bar pastes can include a fragment; it is not part of the
    // query value and should not leak into the OAuth code/state.
    let query = query.split('#').next().unwrap_or(query);
    let needle = format!("{param}=");
    for part in query.split('&') {
        if let Some(value) = part.strip_prefix(needle.as_str()) {
            return Some(url_decode(value));
        }
    }
    None
}

/// Minimal percent-decoder for OAuth2 callback values. Decodes into a byte
/// buffer first so multi-byte UTF-8 percent-escapes (`%C3%A9` → `é`) round-trip
/// correctly rather than being mangled by a per-byte `as char` (Latin-1) cast.
///
/// `+` is left as a literal plus: these are RFC 3986 query values carrying
/// opaque tokens (`code`, `state`), not an `application/x-www-form-urlencoded`
/// form body, so a raw `+` (e.g. from standard-base64 in a code) must survive.
/// A real space would arrive percent-encoded as `%20`.
fn url_decode(s: &str) -> alloc::string::String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push(hi << 4 | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    alloc::string::String::from_utf8_lossy(&out).into_owned()
}

/// Read one line from stdin using raw rustix syscalls (no std::io).
fn read_line_stdin() -> Result<alloc::string::String, OperatorError> {
    // SAFETY: fd 0 is always stdin for a normal process.
    let stdin = unsafe { rustix::stdio::stdin() };
    // Accumulate raw bytes and decode as UTF-8 at the end: a per-byte
    // `as char` cast is Latin-1 and would mangle any multi-byte sequence a
    // pasted URL might carry.
    let mut out: Vec<u8> = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let n = rustix::io::read(stdin, &mut byte)
            .map_err(|e| OperatorError::Runtime(format!("read stdin: {e}")))?;
        if n == 0 || byte[0] == b'\n' {
            break;
        }
        if byte[0] != b'\r' {
            out.push(byte[0]);
        }
    }
    alloc::string::String::from_utf8(out)
        .map_err(|e| OperatorError::Runtime(format!("invalid UTF-8 on stdin: {e}")))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn print_json(status: &AccountStatus) -> Result<(), OperatorError> {
    let s = serde_json::to_string(status)
        .map_err(|e| OperatorError::Runtime(format!("encode AccountStatus: {e}")))?;
    println!("{s}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_operator() {
        let err = parse_args(["--msisdn", "48000000000"]).expect_err("missing --operator");
        assert!(matches!(err, OperatorError::Usage(_)));
    }

    #[test]
    fn parses_orange() {
        let a = parse_args([
            "--operator",
            "orange",
            "--msisdn",
            "48000000000",
            "--offline-token",
            "tok",
        ])
        .unwrap();
        assert_eq!(a.operator, Some(OperatorKind::Orange));
        assert_eq!(a.msisdn.as_deref(), Some("48000000000"));
        assert_eq!(a.offline_token.as_deref(), Some("tok"));
    }

    #[test]
    fn parses_script_name() {
        let a = parse_args(["--operator", "script:e3"]).unwrap();
        assert_eq!(a.operator, Some(OperatorKind::Script("e3".into())));
    }

    #[test]
    fn rejects_empty_script_suffix() {
        let err = parse_args(["--operator", "script:"]).expect_err("empty script name");
        assert!(matches!(err, OperatorError::Usage(_)));
    }

    #[test]
    fn parses_play24_cookies_short_form() {
        let c = parse_play24_cookies("J;X;.2").unwrap();
        assert_eq!(c.jsessionid, "J");
        assert_eq!(c.xsrf_token, "X");
        assert_eq!(c.route_id.as_deref(), Some(".2"));
    }

    #[test]
    fn parses_bind_ipv4() {
        let a = parse_args(["--operator", "orange", "--bind", "10.189.236.219"]).unwrap();
        assert_eq!(
            a.bind,
            Some(Ipv4Addr::new(10, 189, 236, 219)),
            "--bind <ipv4> must propagate as Ipv4Addr"
        );
    }

    #[test]
    fn rejects_non_ipv4_bind() {
        let err = parse_args(["--operator", "orange", "--bind", "eth3"])
            .expect_err("interface name not yet supported");
        assert!(matches!(err, OperatorError::Usage(_)));
    }

    #[test]
    fn short_form_with_equals_in_value_is_not_misclassified() {
        // Regression: an earlier `raw.contains('=')` heuristic treated any
        // payload containing `=` as header form. Real cookie values can
        // legally end in `=` (base64 padding), so a short-form input like
        // `JSID==;XSRF==;ROUTE` would route to the keyed parser, miss
        // `JSESSIONID=`, and fail with "missing JSESSIONID=...".
        let c = parse_play24_cookies("abc==;def==;.2").unwrap();
        assert_eq!(c.jsessionid, "abc==");
        assert_eq!(c.xsrf_token, "def==");
        assert_eq!(c.route_id.as_deref(), Some(".2"));
    }

    #[test]
    fn parse_query_value_handles_request_line() {
        let line = "GET /callback?code=abc&state=xyz HTTP/1.1";
        assert_eq!(parse_query_value(line, "code").as_deref(), Some("abc"));
        assert_eq!(parse_query_value(line, "state").as_deref(), Some("xyz"));
    }

    #[test]
    fn parse_query_value_handles_pasted_url() {
        // The --manual flow pastes a full URL (no spaces); it must still parse.
        let url = "http://127.0.0.1:7777/callback?code=abc&state=xyz";
        assert_eq!(parse_query_value(url, "code").as_deref(), Some("abc"));
        assert_eq!(parse_query_value(url, "state").as_deref(), Some("xyz"));
    }

    #[test]
    fn parse_query_value_strips_fragment() {
        let url = "http://127.0.0.1:7777/callback?code=abc#frag";
        assert_eq!(parse_query_value(url, "code").as_deref(), Some("abc"));

        let line = "GET /callback?state=xyz&code=abc#frag HTTP/1.1";
        assert_eq!(parse_query_value(line, "code").as_deref(), Some("abc"));
    }

    #[test]
    fn manual_callback_url_requires_matching_state() {
        let url = "http://127.0.0.1:7777/callback?code=abc&state=expected";
        assert_eq!(
            manual_callback_code(url, "expected").unwrap().as_str(),
            "abc"
        );

        let err = manual_callback_code(
            "http://127.0.0.1:7777/callback?code=abc&state=attacker",
            "expected",
        )
        .expect_err("mismatched state must fail");
        assert!(matches!(err, OperatorError::Runtime(_)));
    }

    #[test]
    fn manual_callback_url_requires_state_but_raw_code_is_allowed() {
        let err = manual_callback_code("http://127.0.0.1:7777/callback?code=abc", "expected")
            .expect_err("callback URL without state must fail");
        assert!(matches!(err, OperatorError::Runtime(_)));

        let err = manual_callback_code(
            "http://127.0.0.1:7777/callback?access_token=SECRET",
            "expected",
        )
        .expect_err("callback URL without code must fail");
        match err {
            OperatorError::Runtime(msg) => {
                assert!(!msg.contains("SECRET"), "pasted URL leaked: {msg}");
                assert!(!msg.contains("access_token"), "pasted query leaked: {msg}");
            }
            other => panic!("expected Runtime, got {other:?}"),
        }

        assert_eq!(
            manual_callback_code("raw-code-value", "expected")
                .unwrap()
                .as_str(),
            "raw-code-value"
        );
    }

    #[test]
    fn url_decode_keeps_plus_and_decodes_percent() {
        // `+` is a literal plus in an RFC 3986 query (opaque token), not a
        // space — a standard-base64 `code` must round-trip unchanged.
        assert_eq!(url_decode("a+b/c=="), "a+b/c==");
        // Percent-escapes still decode, including multi-byte UTF-8.
        assert_eq!(url_decode("a%20b"), "a b");
        assert_eq!(url_decode("%C3%A9"), "é");
    }

    #[test]
    fn parses_callback_host_ipv4() {
        let a = parse_args(["--operator", "orange", "--callback-host", "192.168.1.10"]).unwrap();
        assert_eq!(a.callback_host, Some(Ipv4Addr::new(192, 168, 1, 10)));
    }

    #[test]
    fn rejects_non_ipv4_callback_host() {
        let err = parse_args(["--operator", "orange", "--callback-host", "myhost"])
            .expect_err("hostname not accepted");
        assert!(matches!(err, OperatorError::Usage(_)));
    }

    #[test]
    fn rejects_manual_callback_host_combination() {
        let err = parse_args([
            "--operator",
            "orange",
            "--manual",
            "--callback-host",
            "192.168.1.10",
        ])
        .expect_err("--manual and --callback-host contradict");
        assert!(matches!(err, OperatorError::Usage(_)));
    }

    #[test]
    fn parses_play24_cookies_header_form() {
        let c = parse_play24_cookies("JSESSIONID=abc; XSRF-TOKEN=def; ROUTEID=.2").unwrap();
        assert_eq!(c.jsessionid, "abc");
        assert_eq!(c.xsrf_token, "def");
        assert_eq!(c.route_id.as_deref(), Some(".2"));
    }
}
