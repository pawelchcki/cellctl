//! Script-plugin operator runner.
//!
//! Invoked when the user passes `--operator script:<name|path>`. Resolves
//! the script via search-path, spawns it with `CELLCTL_*` env vars set,
//! captures stdout/stderr, parses stdout as `AccountStatus` JSON.
//!
//! All syscalls go through `rustix` — no `libc` dep, in line with the rest
//! of cellctl's no_std + no-libc-direct posture. The fork/exec dance uses
//! `rustix::runtime::{fork, execve, exit_group}` (gated behind the `runtime`
//! feature, enabled by `cli-operator`); env-var inspection reads
//! `/proc/self/environ` directly so we don't need a libc `**environ`.

use alloc::ffi::CString;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use core::ffi::CStr;

use operator_apis::AccountStatus;
use rustix::event::{poll, PollFd, PollFlags};
use rustix::fd::OwnedFd;
use rustix::fs::{Mode, OFlags};
use rustix::io::Errno;
use rustix::pipe::{pipe_with, PipeFlags};
use rustix::process::{waitpid, WaitOptions};
use rustix::runtime::Fork;
use rustix::stdio::{dup2_stderr, dup2_stdin, dup2_stdout};

use crate::cli::{Args as OperatorArgs, OperatorError};

const ENV_PATH: &str = "CELLCTL_OPERATOR_PATH";
const HOME_REL_DIR: &str = ".config/cellctl/operators";
const SYSTEM_DIR: &str = "/etc/cellctl/operators";

pub fn run_script(name: &str, args: &OperatorArgs) -> Result<AccountStatus, OperatorError> {
    let script = resolve_script(name)?.ok_or_else(|| {
        OperatorError::Runtime(format!("script `{name}` not found in search path"))
    })?;

    let env = build_env(args);
    let (stdout, stderr, exit_code) = spawn_capture(&script, &env)?;

    if exit_code != 0 {
        let stderr_s = String::from_utf8_lossy(&stderr);
        return Err(OperatorError::Runtime(format!(
            "script `{name}` exited {exit_code}: {}",
            stderr_s.trim()
        )));
    }

    serde_json::from_slice::<AccountStatus>(&stdout).map_err(|e| {
        OperatorError::Runtime(format!(
            "script `{name}` produced invalid AccountStatus JSON: {e}"
        ))
    })
}

/// Resolve `name` to a script path. If `name` looks like a path (contains
/// `/`), it's returned as-is after a check that the file exists; otherwise
/// each search-path directory is probed in order and the matching candidate
/// (`<dir>/<name>`) is returned without canonicalization. Result is whatever
/// shape was first found — `execve` accepts both absolute and relative paths.
///
/// Returns `Ok(None)` when the lookup completed without finding a match;
/// `Err` only when the underlying env-var read failed (so a seccomp-blocked
/// `/proc/self/environ` doesn't silently shrink the search path).
fn resolve_script(name: &str) -> Result<Option<String>, OperatorError> {
    if name.contains('/') {
        if path_is_executable_file(name) {
            return Ok(Some(name.into()));
        }
        return Ok(None);
    }
    for dir in search_dirs()? {
        let candidate = if dir.ends_with('/') {
            format!("{dir}{name}")
        } else {
            format!("{dir}/{name}")
        };
        if path_is_executable_file(&candidate) {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

fn search_dirs() -> Result<Vec<String>, OperatorError> {
    let mut out: Vec<String> = Vec::new();
    if let Some(env_path) = getenv(ENV_PATH)? {
        for d in env_path.split(':') {
            if !d.is_empty() {
                out.push(d.into());
            }
        }
    }
    if let Some(home) = getenv("HOME")? {
        out.push(format!("{home}/{HOME_REL_DIR}"));
    }
    out.push(SYSTEM_DIR.into());
    Ok(out)
}

fn path_is_executable_file(path: &str) -> bool {
    let Ok(c) = CString::new(path) else {
        return false;
    };
    // `access(EXEC_OK)` matches a directory too — guard with `stat()` and
    // require `S_IFREG`.
    if rustix::fs::access(c.as_c_str(), rustix::fs::Access::EXEC_OK).is_err() {
        return false;
    }
    match rustix::fs::stat(c.as_c_str()) {
        Ok(s) => {
            // `Stat::st_mode` is `u32` on Linux; `S_IFMT`/`S_IFREG` come
            // from `linux_raw_sys` via rustix.
            const S_IFMT: u32 = 0o170000;
            const S_IFREG: u32 = 0o100000;
            (s.st_mode & S_IFMT) == S_IFREG
        }
        Err(_) => false,
    }
}

/// Env vars this runner owns: their value comes from the current invocation's
/// flags, never from the ambient shell. Stripped from the inherited
/// environment in [`merge_env`] before the flag-derived values are overlaid.
const OWNED_ENV: &[&str] = &[
    "CELLCTL_MSISDN",
    "CELLCTL_OFFLINE_TOKEN",
    "CELLCTL_DEVICE_TOKEN",
    "CELLCTL_COOKIES",
    "CELLCTL_USER_ID",
];

/// Prefix for the `--arg KEY=VALUE` pass-through vars — owned by the runner
/// on the same terms as [`OWNED_ENV`].
const OWNED_ENV_PREFIX: &str = "CELLCTL_ARG_";

fn build_env(args: &OperatorArgs) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = Vec::new();
    if let Some(m) = args.msisdn.as_deref() {
        env.push(("CELLCTL_MSISDN".into(), m.into()));
    }
    if let Some(t) = args.offline_token.as_deref() {
        env.push(("CELLCTL_OFFLINE_TOKEN".into(), t.into()));
    }
    // Orange accounts whose CAAP login needs the `DEVICE_TOKEN` login hint
    // can't be reproduced by a plugin without this — the built-in flow takes
    // it from `--device-token`, so scripts get the same input.
    if let Some(t) = args.device_token.as_deref() {
        env.push(("CELLCTL_DEVICE_TOKEN".into(), t.into()));
    }
    if let Some(c) = args.cookies.as_deref() {
        env.push(("CELLCTL_COOKIES".into(), c.into()));
    }
    if let Some(u) = args.user_id.as_deref() {
        env.push(("CELLCTL_USER_ID".into(), u.into()));
    }
    for (k, v) in &args.script_args {
        env.push((format!("{OWNED_ENV_PREFIX}{k}"), v.clone()));
    }
    env
}

/// Look up an env var from `/proc/self/environ` — kernel-maintained
/// snapshot of the process's initial environment. No `libc::getenv` because
/// cellctl's no-libc posture is hard-and-fast (per project conventions).
///
/// Reads on every call; this isn't a hot path. Modifications via
/// `setenv` (which we don't do anyway) would not be reflected — that's
/// fine for our use because the script runner only reads pre-startup vars.
///
/// `Ok(None)` means the variable is not set; `Err` is reserved for actual
/// I/O failures on `/proc/self/environ` (e.g. seccomp/landlock blocking
/// the read), so a misconfigured sandbox doesn't masquerade as "not set"
/// and silently strip `$CELLCTL_OPERATOR_PATH` / `$HOME` from the search.
fn getenv(name: &str) -> Result<Option<String>, OperatorError> {
    let environ = read_proc_environ()?;
    let prefix = format!("{name}=");
    for entry in environ.split(|&b| b == 0) {
        if entry.starts_with(prefix.as_bytes()) {
            let value = &entry[prefix.len()..];
            return Ok(core::str::from_utf8(value).ok().map(|s| s.into()));
        }
    }
    Ok(None)
}

fn read_proc_environ() -> Result<Vec<u8>, OperatorError> {
    let fd = rustix::fs::open(
        "/proc/self/environ",
        OFlags::RDONLY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| OperatorError::Runtime(format!("open /proc/self/environ: {e}")))?;
    let mut out: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match rustix::io::read(&fd, &mut buf) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(Errno::INTR) => continue,
            Err(e) => {
                return Err(OperatorError::Runtime(format!(
                    "read /proc/self/environ: {e}"
                )));
            }
        }
    }
    Ok(out)
}

/// Fork+exec the script, return (stdout_bytes, stderr_bytes, exit_code).
/// Pipes are CLOEXEC so any inherited cellctl fds + the pipe-write ends
/// disappear at `execve` automatically — that's why we don't need an
/// explicit `close_range` sweep.
fn spawn_capture(
    script: &str,
    extra_env: &[(String, String)],
) -> Result<(Vec<u8>, Vec<u8>, i32), OperatorError> {
    let prog =
        CString::new(script).map_err(|_| OperatorError::Runtime("script path has NUL".into()))?;

    let merged_env = merge_env(extra_env)?;
    let env_cstrs: Vec<CString> = merged_env
        .iter()
        .map(|s| CString::new(s.as_str()))
        .collect::<Result<_, _>>()
        .map_err(|_| OperatorError::Runtime("env entry has NUL".into()))?;
    let mut envp: Vec<*const u8> = env_cstrs.iter().map(|c| c.as_ptr() as *const u8).collect();
    envp.push(core::ptr::null());
    let argv: [*const u8; 2] = [prog.as_ptr() as *const u8, core::ptr::null()];

    // `pipe_with(CLOEXEC)` makes both ends auto-close on execve so the
    // child can't accidentally inherit either side, and parent fds opened
    // earlier (also CLOEXEC by convention) won't leak into the script.
    let (out_r, out_w) =
        pipe_with(PipeFlags::CLOEXEC).map_err(|e| OperatorError::Runtime(format!("pipe: {e}")))?;
    let (err_r, err_w) =
        pipe_with(PipeFlags::CLOEXEC).map_err(|e| OperatorError::Runtime(format!("pipe: {e}")))?;

    // SAFETY: `rustix::runtime::fork` is unsafe per its docs because the
    // child must be async-signal-safe until execve. We touch only fds
    // (dup2 + open /dev/null) and the kernel — no allocator, no global
    // state — between fork and execve.
    let fork = unsafe { rustix::runtime::kernel_fork() }
        .map_err(|e| OperatorError::Runtime(format!("fork: {e}")))?;

    let child_pid = match fork {
        Fork::Child(_) => {
            child_setup_and_exec(&prog, &argv, &envp, &out_w, &err_w);
            unreachable!("child_setup_and_exec must not return")
        }
        Fork::ParentOf(pid) => pid,
    };

    drop(out_w);
    drop(err_w);

    // Always reap the child even if the drain failed — otherwise a drain
    // error returns early and leaves a zombie (and leaks the pipe-read
    // OwnedFds since their drops are below).
    let drain_result = drain_two_pipes(&out_r, &err_r);
    drop(out_r);
    drop(err_r);

    let wait_result = waitpid(Some(child_pid), WaitOptions::empty());

    let (stdout, stderr) = drain_result?;
    let (_, status) = wait_result
        .map_err(|e| OperatorError::Runtime(format!("waitpid: {e}")))?
        .ok_or_else(|| OperatorError::Runtime("waitpid: child not collected".into()))?;
    let code = if let Some(code) = status.exit_status() {
        code
    } else if let Some(sig) = status.terminating_signal() {
        128 + sig
    } else {
        -1
    };

    Ok((stdout, stderr, code))
}

/// Child-side setup + execve. Marked `#[inline(never)]` so the
/// async-signal-unsafe scope (anything between fork and execve) is easy to
/// audit by inspection.
#[inline(never)]
fn child_setup_and_exec(
    prog: &CStr,
    argv: &[*const u8; 2],
    envp: &[*const u8],
    out_w: &OwnedFd,
    err_w: &OwnedFd,
) {
    // /dev/null on stdin so the script can't accidentally hang reading
    // from a tty. Failures here are non-fatal — the script just inherits
    // the parent's stdin.
    if let Ok(null) = rustix::fs::open("/dev/null", OFlags::RDONLY, Mode::empty()) {
        let _ = dup2_stdin(&null);
    }
    if dup2_stdout(out_w).is_err() || dup2_stderr(err_w).is_err() {
        rustix::runtime::exit_group(126);
    }
    // CLOEXEC on the original pipe fds means execve closes them. dup2_*
    // above clears CLOEXEC on the duplicates (fd 1/2), which is what we
    // want — they survive into the child as stdout/stderr.

    // SAFETY: argv & envp are NUL-terminated arrays of NUL-terminated
    // C strings whose backing storage outlives this call (parent owns
    // them; until execve succeeds, the child shares the same address
    // space due to CoW so the pointers are valid).
    let _err = unsafe { rustix::runtime::execve(prog, argv.as_ptr(), envp.as_ptr()) };
    // Only reached on execve failure.
    rustix::runtime::exit_group(127);
}

/// Drain two pipe fds to EOF concurrently using `poll(2)`. Returns
/// `(out_buf, err_buf)`. Reading them sequentially deadlocks: pipes have
/// a finite buffer (~64 KiB on Linux), and a script that fills the stderr
/// pipe before exiting blocks on stderr write while the parent is blocked
/// draining stdout (or vice versa).
fn drain_two_pipes(
    fd_out: &OwnedFd,
    fd_err: &OwnedFd,
) -> Result<(Vec<u8>, Vec<u8>), OperatorError> {
    let mut out_buf: Vec<u8> = Vec::new();
    let mut err_buf: Vec<u8> = Vec::new();
    let mut out_done = false;
    let mut err_done = false;
    let mut buf = [0u8; 4096];

    while !(out_done && err_done) {
        // Build the poll set fresh each iteration: rustix's PollFd borrows
        // the fd, so we can't easily mutate the slice in place to "skip"
        // a finished side. At most two entries, so keep it on the stack.
        let mut storage = [
            PollFd::new(fd_out, PollFlags::IN),
            PollFd::new(fd_err, PollFlags::IN),
        ];
        let mut count = 0;
        if !out_done {
            storage[count] = PollFd::new(fd_out, PollFlags::IN);
            count += 1;
        }
        if !err_done {
            storage[count] = PollFd::new(fd_err, PollFlags::IN);
            count += 1;
        }
        let fds = &mut storage[..count];

        match poll(fds, None) {
            Ok(_) => {}
            Err(Errno::INTR) => continue,
            Err(e) => {
                return Err(OperatorError::Runtime(format!("poll: {e}")));
            }
        }

        // Walk the poll set in the order we pushed it. We track the
        // mapping back to (fd, target_buf, done_flag) by index because
        // rustix's PollFd doesn't expose the underlying fd.
        let mut idx = 0;
        let out_idx = if out_done { None } else { Some(idx) };
        if !out_done {
            idx += 1;
        }
        let err_idx = if err_done { None } else { Some(idx) };

        if let Some(i) = out_idx {
            if let Some(done) = drain_one(fd_out, fds[i].revents(), &mut out_buf, &mut buf)? {
                out_done = done;
            }
        }
        if let Some(i) = err_idx {
            if let Some(done) = drain_one(fd_err, fds[i].revents(), &mut err_buf, &mut buf)? {
                err_done = done;
            }
        }
    }
    Ok((out_buf, err_buf))
}

/// Read one chunk from `fd` if its revents indicate data or EOF, otherwise
/// treat the fd as done. Returns `Ok(Some(true))` when the side has reached
/// EOF / errored (caller flips `*_done`), `Ok(Some(false))` after a partial
/// read that appended bytes, `Ok(None)` when nothing was read this iteration.
fn drain_one(
    fd: &OwnedFd,
    revents: PollFlags,
    target: &mut Vec<u8>,
    buf: &mut [u8],
) -> Result<Option<bool>, OperatorError> {
    // POLLERR/POLLNVAL without POLLIN/POLLHUP means the kernel surfaced an
    // error on the fd (e.g. broken pipe, invalid fd). Treat the side as
    // done — calling read here would either re-error or block.
    if revents.intersects(PollFlags::ERR | PollFlags::NVAL)
        && !revents.intersects(PollFlags::IN | PollFlags::HUP)
    {
        return Ok(Some(true));
    }
    if !revents.intersects(PollFlags::IN | PollFlags::HUP) {
        return Ok(None);
    }
    match read_chunk(fd, buf) {
        Ok(0) => Ok(Some(true)),
        Ok(n) => {
            target.extend_from_slice(&buf[..n]);
            Ok(Some(false))
        }
        Err(e) => Err(e),
    }
}

fn read_chunk(fd: &OwnedFd, buf: &mut [u8]) -> Result<usize, OperatorError> {
    loop {
        match rustix::io::read(fd, &mut *buf) {
            Ok(n) => return Ok(n),
            Err(Errno::INTR) | Err(Errno::AGAIN) => continue,
            Err(e) => return Err(OperatorError::Runtime(format!("read: {e}"))),
        }
    }
}

/// Take the parent's `/proc/self/environ` snapshot and overlay `extra`
/// (latter wins). The result is the envp slice handed to execve. A failure
/// to read the parent env propagates as `Runtime` rather than silently
/// stripping `PATH`/`HOME`/`LANG` from the spawned script.
fn merge_env(extra: &[(String, String)]) -> Result<Vec<String>, OperatorError> {
    Ok(overlay_env(parent_environ()?, extra))
}

/// Drop the runner-owned `CELLCTL_*` vars from `parent`, then overlay `extra`.
///
/// The scrub is what stops a stale `CELLCTL_OFFLINE_TOKEN` (or `CELLCTL_COOKIES`,
/// or a leftover `CELLCTL_ARG_*`) left in the operator's shell from reaching a
/// script for an invocation that deliberately omitted the corresponding flag —
/// the plugin would otherwise query the wrong account with a credential this
/// command never passed. Non-owned vars, `CELLCTL_OPERATOR_PATH` included, pass
/// through untouched: the search path is a genuine environment input.
fn overlay_env(parent: Vec<String>, extra: &[(String, String)]) -> Vec<String> {
    let mut merged: Vec<String> = parent
        .into_iter()
        .filter(|line| {
            let key = line.split_once('=').map_or(line.as_str(), |(k, _)| k);
            !OWNED_ENV.contains(&key) && !key.starts_with(OWNED_ENV_PREFIX)
        })
        .collect();
    for (k, v) in extra {
        let prefix = format!("{k}=");
        merged.retain(|line| !line.starts_with(&prefix));
        merged.push(format!("{k}={v}"));
    }
    merged
}

fn parent_environ() -> Result<Vec<String>, OperatorError> {
    let raw = read_proc_environ()?;
    Ok(raw
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .filter_map(|s| core::str::from_utf8(s).ok().map(|s| s.to_string()))
        .collect())
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    static SEQ: AtomicU32 = AtomicU32::new(0);

    /// Make a fresh tempdir under `/tmp/cellctl-script-test-<pid>-<seq>`.
    /// Avoids depending on a tempfile crate.
    fn tempdir() -> PathBuf {
        let pid = std::process::id();
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let p = std::env::temp_dir().join(format!("cellctl-script-test-{pid}-{n}"));
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn write_executable(dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, body).unwrap();
        let mut perms = fs::metadata(&p).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&p, perms).unwrap();
        p
    }

    fn args_with_msisdn(msisdn: &str) -> OperatorArgs {
        OperatorArgs {
            msisdn: Some(msisdn.into()),
            ..OperatorArgs::default()
        }
    }

    #[test]
    fn missing_script_is_runtime_error() {
        let err = run_script(
            "definitely-not-a-real-script-xyz1234567890",
            &OperatorArgs::default(),
        )
        .expect_err("must fail");
        match err {
            OperatorError::Runtime(m) => assert!(m.contains("not found"), "got: {m}"),
            other => panic!("expected Runtime, got {other:?}"),
        }
    }

    #[test]
    fn happy_path_decodes_account_status() {
        let dir = tempdir();
        let script = write_executable(
            &dir,
            "ok.sh",
            "#!/bin/sh\nprintf '%s' '{\"msisdn\":\"48000000000\"}'\n",
        );
        let s = run_script(script.to_str().unwrap(), &OperatorArgs::default()).unwrap();
        assert_eq!(s.msisdn.as_deref(), Some("48000000000"));
    }

    #[test]
    fn nonzero_exit_surfaces_stderr() {
        let dir = tempdir();
        let script = write_executable(
            &dir,
            "fail.sh",
            "#!/bin/sh\necho 'kaboom: bad cookie' >&2\nexit 7\n",
        );
        let err = run_script(script.to_str().unwrap(), &OperatorArgs::default())
            .expect_err("non-zero must fail");
        match err {
            OperatorError::Runtime(m) => {
                assert!(m.contains("exited 7"), "got: {m}");
                assert!(m.contains("kaboom"), "stderr must be surfaced; got: {m}");
            }
            other => panic!("expected Runtime, got {other:?}"),
        }
    }

    #[test]
    fn invalid_json_is_runtime_with_clear_message() {
        let dir = tempdir();
        let script = write_executable(&dir, "junk.sh", "#!/bin/sh\necho 'not-json'\n");
        let err = run_script(script.to_str().unwrap(), &OperatorArgs::default())
            .expect_err("invalid JSON must fail");
        match err {
            OperatorError::Runtime(m) => {
                assert!(m.contains("invalid AccountStatus JSON"), "got: {m}");
            }
            other => panic!("expected Runtime, got {other:?}"),
        }
    }

    #[test]
    fn cellctl_env_vars_reach_the_script() {
        let dir = tempdir();
        // Echo the CELLCTL_MSISDN value back as the AccountStatus.msisdn — if
        // env propagation breaks, the assert below catches it.
        let script = write_executable(
            &dir,
            "echo-msisdn.sh",
            "#!/bin/sh\nprintf '{\"msisdn\":\"%s\"}' \"$CELLCTL_MSISDN\"\n",
        );
        let s = run_script(script.to_str().unwrap(), &args_with_msisdn("48999999999")).unwrap();
        assert_eq!(s.msisdn.as_deref(), Some("48999999999"));
    }

    #[test]
    fn device_token_reaches_the_script() {
        // Orange accounts whose CAAP login needs the DEVICE_TOKEN hint can't
        // be reproduced by a plugin unless --device-token is forwarded.
        let dir = tempdir();
        let script = write_executable(
            &dir,
            "echo-device-token.sh",
            "#!/bin/sh\nprintf '{\"msisdn\":\"%s\"}' \"$CELLCTL_DEVICE_TOKEN\"\n",
        );
        let args = OperatorArgs {
            device_token: Some("dt-42".into()),
            ..OperatorArgs::default()
        };
        let s = run_script(script.to_str().unwrap(), &args).unwrap();
        assert_eq!(s.msisdn.as_deref(), Some("dt-42"));
    }

    #[test]
    fn inherited_owned_env_is_scrubbed_before_overlay() {
        // Regression: `merge_env` only replaced keys present in `extra`, so an
        // invocation without --offline-token still forwarded whatever
        // CELLCTL_OFFLINE_TOKEN happened to sit in the operator's shell.
        let parent = alloc::vec![
            String::from("PATH=/usr/bin"),
            String::from("CELLCTL_OPERATOR_PATH=/opt/ops"),
            String::from("CELLCTL_OFFLINE_TOKEN=stale-secret"),
            String::from("CELLCTL_COOKIES=stale-cookies"),
            String::from("CELLCTL_MSISDN=48111111111"),
            String::from("CELLCTL_USER_ID=stale-uid"),
            String::from("CELLCTL_DEVICE_TOKEN=stale-dt"),
            String::from("CELLCTL_ARG_TAG=stale-tag"),
        ];
        let extra = alloc::vec![(String::from("CELLCTL_MSISDN"), String::from("48999999999"))];
        let merged = overlay_env(parent, &extra);

        // Every runner-owned var the invocation didn't set is gone...
        for stale in [
            "CELLCTL_OFFLINE_TOKEN",
            "CELLCTL_COOKIES",
            "CELLCTL_USER_ID",
            "CELLCTL_DEVICE_TOKEN",
            "CELLCTL_ARG_TAG",
        ] {
            assert!(
                !merged.iter().any(|l| l.starts_with(&format!("{stale}="))),
                "{stale} leaked from the parent env: {merged:?}"
            );
        }
        // ...the one it did set carries the flag value, not the shell's...
        assert!(merged.contains(&String::from("CELLCTL_MSISDN=48999999999")));
        assert!(!merged.contains(&String::from("CELLCTL_MSISDN=48111111111")));
        // ...and unrelated vars (search path included) survive.
        assert!(merged.contains(&String::from("PATH=/usr/bin")));
        assert!(merged.contains(&String::from("CELLCTL_OPERATOR_PATH=/opt/ops")));
    }

    #[test]
    fn script_arg_kv_pairs_become_cellctl_arg_env() {
        let dir = tempdir();
        let script = write_executable(
            &dir,
            "echo-arg.sh",
            "#!/bin/sh\nprintf '{\"msisdn\":\"%s\"}' \"$CELLCTL_ARG_TAG\"\n",
        );
        let args = OperatorArgs {
            script_args: alloc::vec![("TAG".into(), "smoke".into())],
            ..OperatorArgs::default()
        };
        let s = run_script(script.to_str().unwrap(), &args).unwrap();
        assert_eq!(s.msisdn.as_deref(), Some("smoke"));
    }

    #[test]
    fn parent_path_reaches_the_script() {
        // Regression: an earlier version of `merge_env` returned an empty
        // Vec on env-read failure, silently stripping `PATH`/`HOME`/`LANG`.
        // The script below relies on the parent `PATH` to find `printf`
        // (busybox sh on OpenWrt already has it builtin, but on a glibc
        // host `printf(1)` is on $PATH).
        let dir = tempdir();
        let script = write_executable(
            &dir,
            "needs-path.sh",
            "#!/bin/sh\n[ -n \"$PATH\" ] || exit 9\nprintf '%s' '{\"msisdn\":\"ok\"}'\n",
        );
        let s = run_script(script.to_str().unwrap(), &OperatorArgs::default()).unwrap();
        assert_eq!(s.msisdn.as_deref(), Some("ok"));
    }

    #[test]
    fn large_stderr_does_not_deadlock() {
        // Regression for the sequential-drain deadlock: write ~256 KiB to
        // stderr (well past the 64 KiB pipe buffer) BEFORE writing stdout
        // and exiting. A sequential drain would block on stderr write while
        // the parent waits for stdout EOF.
        let dir = tempdir();
        let script = write_executable(
            &dir,
            "noisy.sh",
            // 4096 chars × 64 lines ≈ 260 KiB on stderr, then stdout JSON.
            "#!/bin/sh\n\
             i=0\n\
             pad=$(printf '%4095s' '')\n\
             while [ $i -lt 64 ]; do\n\
               printf '%s\\n' \"$pad\" >&2\n\
               i=$((i+1))\n\
             done\n\
             printf '%s' '{\"msisdn\":\"48000000000\"}'\n",
        );
        let s = run_script(script.to_str().unwrap(), &OperatorArgs::default())
            .expect("must not deadlock");
        assert_eq!(s.msisdn.as_deref(), Some("48000000000"));
    }

    #[test]
    fn directory_with_executable_bit_is_rejected() {
        // Regression: `access(EXEC_OK)` returns success on directories.
        // The `S_IFREG` guard at `path_is_executable_file` must reject
        // them so a `script:` arg that happens to match a directory name
        // doesn't try to execve a directory.
        let dir = tempdir();
        // The tempdir itself is mode 0700+ on most setups → exec-bit set.
        let dir_str = dir.to_str().unwrap();
        let err = run_script(dir_str, &OperatorArgs::default())
            .expect_err("directory must not resolve as a script");
        assert!(matches!(err, OperatorError::Runtime(_)));
    }

    #[test]
    fn non_executable_file_is_not_resolved() {
        // A regular file that is *not* executable should not match.
        let dir = tempdir();
        let p = dir.join("plain.sh");
        fs::write(&p, "#!/bin/sh\nprintf '{}'\n").unwrap();
        let mut perms = fs::metadata(&p).unwrap().permissions();
        perms.set_mode(0o644);
        fs::set_permissions(&p, perms).unwrap();
        let err = run_script(p.to_str().unwrap(), &OperatorArgs::default())
            .expect_err("non-executable must not resolve");
        match err {
            OperatorError::Runtime(m) => assert!(m.contains("not found"), "got: {m}"),
            other => panic!("expected Runtime, got {other:?}"),
        }
    }
}
