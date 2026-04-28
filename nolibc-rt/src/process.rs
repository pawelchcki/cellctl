//! Subprocess spawn helper.
//!
//! `rustix`-backed `fork` + `pipe2` + `execve` wrapper. The `Child` it
//! returns owns the parent-side ends of two pipes wired to the
//! child's stdin/stdout. Integration tests use it; netifd
//! (`src/platform/netifd.rs`) uses it on the router to invoke
//! `/sbin/ifup`. Async-signal-safety reasoning lives in one place.
//!
//! Gated to `cfg(target_os = "linux")` — covers both the linux host
//! (dev/tests) and the `aarch64-unknown-linux-none` cross-build.
//!
//! `argv[0]` goes through `execve` directly — there is **no `$PATH`
//! search**. Pass an absolute path (or one that resolves relative to
//! the caller's cwd).
//!
//! ## argv / envp wrappers
//!
//! [`CArgs`] owns the C-string storage and the NUL-terminated pointer
//! table that `execve` consumes; building it before `fork` keeps the
//! post-fork child path allocator-free up to the `execve` call. Two
//! constructors:
//!
//!   * [`CArgs::from_cstrs`] — borrows pre-built `&CStr` values.
//!     Zero string copies; only the pointer table is allocated.
//!   * [`CArgs::from_strs`] — copies each `&str` into a [`CString`] so
//!     the kernel sees NUL-terminated bytes. One small allocation per
//!     entry plus the pointer table.
//!
//! [`Env`] picks the child environment:
//!
//!   * [`Env::Empty`] — `envp = { NULL }`. Zero allocation; uses a
//!     static null-terminator slot.
//!   * [`Env::Inherit`] — pass the parent's `environ` pointer to
//!     `execve`. The post-fork child has a copy-on-write view of the
//!     parent's address space, so handing the pointer through is a
//!     genuine zero-copy inherit.
//!   * [`Env::Explicit`] — caller-built environment via [`CArgs`].

use alloc::ffi::{CString, NulError};
use alloc::vec::Vec;
use core::ffi::CStr;
use core::marker::PhantomData;
use core::ptr;

use rustix::fd::OwnedFd;
use rustix::io::Errno;
use rustix::pipe::PipeFlags;
use rustix::process::{Pid as RPid, Signal, WaitOptions};
use rustix::runtime::Fork;

// POSIX `environ`. Provided by every Linux libc (glibc, musl); we only
// read the pointer (not the contents) and only feed it to `execve` in
// the post-fork child. No `libc` crate dependency — this is a single
// extern static, resolved by the host link.
extern "C" {
    static environ: *const *const u8;
}

// Sync wrapper for the `Env::Empty` static. Bare `*const u8` is not
// Sync, but a static read-only null terminator is trivially safe to
// share across threads.
#[repr(transparent)]
struct SyncPtr(*const u8);
// SAFETY: the static below is read-only and contains a single null;
// concurrent reads of a null pointer are safe.
unsafe impl Sync for SyncPtr {}

static EMPTY_ENVP: [SyncPtr; 1] = [SyncPtr(ptr::null())];

/// NUL-terminated C-string vector ready for `execve` — used for both
/// argv and envp. Owns the underlying [`CString`] storage (when
/// constructed from `&str`) plus the pointer table that `execve`
/// dereferences. The pointer table is built up-front so `spawn` does
/// no allocation between fork and exec.
pub struct CArgs<'a> {
    /// Owned NUL-terminated bytes, kept alive for the lifetime of the
    /// pointer table. `None` when constructed from borrowed `&CStr`.
    _own: Option<Vec<CString>>,
    /// `[ptr_0, ptr_1, …, ptr_n, NULL]`. Handed to `execve` directly.
    ptrs: Vec<*const u8>,
    _borrow: PhantomData<&'a CStr>,
}

impl<'a> CArgs<'a> {
    /// Build from already-NUL-terminated `&CStr` values. Zero string
    /// copies — the pointer table aliases into the caller's storage,
    /// so the lifetime `'a` ties the result to that storage.
    pub fn from_cstrs(items: &'a [&'a CStr]) -> Self {
        let mut ptrs: Vec<*const u8> = Vec::with_capacity(items.len() + 1);
        for c in items {
            ptrs.push(c.as_ptr().cast());
        }
        ptrs.push(ptr::null());
        Self {
            _own: None,
            ptrs,
            _borrow: PhantomData,
        }
    }

    /// Build from `&str`. Each entry is copied into a [`CString`] so
    /// the kernel sees NUL-terminated bytes; an interior NUL fails
    /// the whole build.
    pub fn from_strs(items: &[&str]) -> Result<Self, NulError> {
        let owned: Vec<CString> = items
            .iter()
            .map(|s| CString::new(*s))
            .collect::<Result<_, _>>()?;
        let mut ptrs: Vec<*const u8> = Vec::with_capacity(owned.len() + 1);
        for c in &owned {
            ptrs.push(c.as_ptr().cast());
        }
        ptrs.push(ptr::null());
        Ok(Self {
            _own: Some(owned),
            ptrs,
            _borrow: PhantomData,
        })
    }

    /// Number of entries (excluding the trailing null).
    pub fn len(&self) -> usize {
        self.ptrs.len() - 1
    }

    /// `true` when the only entry is the null terminator.
    pub fn is_empty(&self) -> bool {
        self.ptrs.len() <= 1
    }

    /// Pointer to the head of the NUL-terminated table, suitable for
    /// `execve`. The pointer is valid for the lifetime of `self`.
    fn as_execve_ptr(&self) -> *const *const u8 {
        self.ptrs.as_ptr()
    }
}

/// Child environment selector for [`spawn`].
pub enum Env<'a> {
    /// `envp = { NULL }`. The child sees no environment variables.
    Empty,
    /// Hand the parent's `environ` pointer to `execve`. The post-fork
    /// child holds a copy-on-write view of the parent's address space,
    /// so the kernel reads the same env table the parent had — without
    /// our copying anything.
    Inherit,
    /// Caller-built environment. Each entry should look like
    /// `KEY=VALUE`; the kernel does not validate this.
    Explicit(&'a CArgs<'a>),
}

impl Env<'_> {
    fn as_execve_ptr(&self) -> *const *const u8 {
        match self {
            Env::Empty => (&EMPTY_ENVP as *const [SyncPtr; 1]).cast::<*const u8>(),
            // SAFETY: `environ` is initialized by the host libc before
            // `main` and we only read it on the parent side, before
            // (or right at) fork. We take the pointer value, not the
            // contents — execve in the post-fork child resolves it
            // through the COW pages we inherited.
            Env::Inherit => unsafe { environ },
            Env::Explicit(args) => args.as_execve_ptr(),
        }
    }
}

/// Process identifier returned by [`spawn`]. Wraps the kernel pid_t so
/// callers can `wait`/`kill` without leaking the C type.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct Pid(pub i32);

impl Pid {
    fn to_rustix(self) -> Option<RPid> {
        RPid::from_raw(self.0)
    }
}

/// Parent-side ends of the child's stdio pipes.
#[derive(Debug)]
pub struct ChildStdio {
    /// Parent reads child's stdout from here.
    pub stdout_r: OwnedFd,
    /// Parent writes to child's stdin via here.
    pub stdin_w: OwnedFd,
}

/// Outcome of [`spawn`].
#[derive(Debug)]
pub struct Child {
    pub pid: Pid,
    pub stdio: ChildStdio,
}

/// Errors from [`spawn`].
#[derive(Debug)]
pub enum SpawnError {
    /// `pipe2(2)` failed.
    Pipe(Errno),
    /// `fork(2)` failed before exec.
    Fork(Errno),
    /// The argv vector was empty (no program path to exec).
    EmptyArgv,
}

/// Fork a child whose stdin and stdout are wired to fresh pipes, then
/// exec `argv[0]` with the rest as arguments. The parent gets back
/// the pid plus the parent-side ends of both pipes.
///
/// Pipes are created with `O_CLOEXEC` so they don't leak into other
/// children, then duplicated onto fd 0/1 in the child via
/// [`rustix::stdio::dup2_stdin`] / [`rustix::stdio::dup2_stdout`].
///
/// **Caller must guarantee the process is single-threaded at the call
/// site.** The child runs allocator-free until `execve`, but any
/// other thread holding an allocator lock at the moment of `fork`
/// will leave that lock held in the child with no owner — a class of
/// hang that's untraceable in production. cellctl satisfies this by
/// only spawning from the CLI before any exporter thread is started.
pub fn spawn(argv: &CArgs<'_>, env: Env<'_>) -> Result<Child, SpawnError> {
    if argv.is_empty() {
        return Err(SpawnError::EmptyArgv);
    }

    let argv_ptr = argv.as_execve_ptr();
    let envp_ptr = env.as_execve_ptr();
    // SAFETY of `argv[0].as_c_str()`: `argv` has at least one entry
    // (checked above), and `from_cstrs`/`from_strs` only insert real
    // C-string pointers — never the trailing null — into positions
    // `[0, len)`. We re-derive the &CStr from the first slot for the
    // execve `path` parameter.
    let path: &CStr = unsafe { CStr::from_ptr(argv.ptrs[0].cast()) };

    let (stdin_r, stdin_w) =
        rustix::pipe::pipe_with(PipeFlags::CLOEXEC).map_err(SpawnError::Pipe)?;
    let (stdout_r, stdout_w) =
        rustix::pipe::pipe_with(PipeFlags::CLOEXEC).map_err(SpawnError::Pipe)?;

    // SAFETY: see the doc-comment — caller must guarantee
    // single-threadedness. The child below stays allocator-free
    // until execve.
    let fork = unsafe { rustix::runtime::kernel_fork() }.map_err(SpawnError::Fork)?;
    match fork {
        Fork::Child(_) => {
            // CHILD. Only async-signal-safe calls allowed until execve.
            // dup2 failures are fatal — proceeding would run the child
            // with the parent's stdio still wired, which would be
            // mysterious and untraceable. Surface as a distinct exit
            // code so the parent reaping the child can tell "fork OK
            // but stdio wiring failed" from "execve returned 127" and
            // from a generic non-zero command exit.
            if rustix::stdio::dup2_stdin(&stdin_r).is_err() {
                rustix::runtime::exit_group(125);
            }
            if rustix::stdio::dup2_stdout(&stdout_w).is_err() {
                rustix::runtime::exit_group(125);
            }
            // Close the original pipe ends. `OwnedFd::drop` calls
            // `close(2)`, which is async-signal-safe.
            drop(stdin_r);
            drop(stdin_w);
            drop(stdout_r);
            drop(stdout_w);

            // SAFETY: argv_ptr / envp_ptr are NUL-terminated tables
            // built before fork; their storage lives in `argv` / `env`
            // which the parent still holds, and the child sees the
            // same addresses through COW. execve only returns on
            // failure. POSIX convention: 127 for "exec failed".
            let _err = unsafe { rustix::runtime::execve(path, argv_ptr, envp_ptr) };
            rustix::runtime::exit_group(127);
        }
        Fork::ParentOf(child_pid) => {
            drop(stdin_r);
            drop(stdout_w);
            Ok(Child {
                pid: Pid(child_pid.as_raw_nonzero().get()),
                stdio: ChildStdio { stdout_r, stdin_w },
            })
        }
    }
}

/// Send SIGTERM to a child and reap it. Errors from `kill`/`waitpid`
/// are folded into a unit return — once we get to `Drop` there is no
/// good way to surface them.
pub fn terminate_and_reap(pid: Pid) {
    let Some(rpid) = pid.to_rustix() else {
        return;
    };
    let _ = rustix::process::kill_process(rpid, Signal::TERM);
    let _ = rustix::process::waitpid(Some(rpid), WaitOptions::empty());
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::fd::AsFd;
    use rustix::process::waitpid;

    /// Block until `pid` exits; return the exit status (or -1 on signal).
    fn wait_exit(pid: Pid) -> i32 {
        let rpid = pid.to_rustix().expect("non-zero pid");
        let (_, st) = waitpid(Some(rpid), WaitOptions::empty())
            .expect("waitpid failed")
            .expect("child to be reapable");
        st.exit_status().unwrap_or(-1)
    }

    fn argv(items: &[&str]) -> CArgs<'static> {
        CArgs::from_strs(items).expect("argv build")
    }

    #[test]
    fn empty_argv_rejected() {
        let a = CArgs::from_strs(&[]).expect("zero-arg build ok");
        match spawn(&a, Env::Empty) {
            Err(SpawnError::EmptyArgv) => {}
            other => panic!("expected EmptyArgv, got {other:?}"),
        }
    }

    #[test]
    fn interior_nul_rejected() {
        match CArgs::from_strs(&["bad\0name"]) {
            Err(_) => {}
            Ok(_) => panic!("expected NulError"),
        }
    }

    #[test]
    fn true_exits_zero() {
        let child = spawn(&argv(&["/bin/true"]), Env::Inherit).expect("spawn /bin/true");
        assert_eq!(wait_exit(child.pid), 0);
    }

    #[test]
    fn missing_binary_exits_127() {
        // execve failure path: the parent reaps the child and sees
        // POSIX-conventional 127.
        let child = spawn(&argv(&["/no/such/binary/cellctl-test"]), Env::Empty)
            .expect("fork should succeed");
        assert_eq!(wait_exit(child.pid), 127);
    }

    #[test]
    fn cat_round_trips_stdin_to_stdout() {
        // /bin/cat with no args copies stdin to stdout. Closing the
        // parent's write end gives cat EOF, which makes it exit 0.
        let child = spawn(&argv(&["/bin/cat"]), Env::Empty).expect("spawn /bin/cat");
        let payload = b"hello cellctl\n";
        let written =
            rustix::io::write(child.stdio.stdin_w.as_fd(), payload).expect("write to child stdin");
        assert_eq!(written, payload.len());
        // Drop the write end so cat sees EOF.
        drop(child.stdio.stdin_w);

        let mut buf = [0u8; 64];
        let mut got = 0usize;
        loop {
            let n = rustix::io::read(child.stdio.stdout_r.as_fd(), &mut buf[got..]).expect("read");
            if n == 0 {
                break;
            }
            got += n;
        }
        assert_eq!(&buf[..got], payload);
        assert_eq!(wait_exit(child.pid), 0);
    }

    #[test]
    fn terminate_and_reap_handles_live_child() {
        // /bin/cat with no input blocks reading stdin; SIGTERM should
        // wake it up and we should reap without leaking a zombie.
        let child = spawn(&argv(&["/bin/cat"]), Env::Empty).expect("spawn /bin/cat");
        let pid = child.pid;
        // Drop stdio so cat doesn't see EOF before the signal arrives.
        drop(child.stdio);
        terminate_and_reap(pid);
        // Second waitpid must report no such child (already reaped).
        let rpid = pid.to_rustix().expect("non-zero pid");
        match waitpid(Some(rpid), WaitOptions::NOHANG) {
            Err(rustix::io::Errno::CHILD) => {}
            other => panic!("expected ECHILD after reap, got {other:?}"),
        }
    }

    #[test]
    fn from_cstrs_is_zero_string_copy() {
        // Caller-owned CStrings; CArgs only allocates the pointer table.
        let owned = [
            CString::new("/bin/true").unwrap(),
            CString::new("--ignored").unwrap(),
        ];
        let refs: alloc::vec::Vec<&CStr> = owned.iter().map(|c| c.as_c_str()).collect();
        let a = CArgs::from_cstrs(&refs);
        assert_eq!(a.len(), 2);
        assert!(!a.is_empty());
        let child = spawn(&a, Env::Empty).expect("spawn /bin/true via CStr argv");
        assert_eq!(wait_exit(child.pid), 0);
    }

    #[test]
    fn env_inherit_passes_parent_environ() {
        // `env` (no args) prints the inherited environment. We assume
        // the test runner has at least PATH set (true on every CI we
        // run on). With Env::Empty the child would print nothing; with
        // Env::Inherit it should print at least one line.
        let mut argv_v = argv(&["/usr/bin/env"]);
        // /usr/bin/env may not exist on every distro; fall back to /bin/env.
        if !path_exists("/usr/bin/env") {
            argv_v = argv(&["/bin/env"]);
        }
        let child = spawn(&argv_v, Env::Inherit).expect("spawn env");
        let mut buf = [0u8; 4096];
        let mut got = 0usize;
        loop {
            let n =
                rustix::io::read(child.stdio.stdout_r.as_fd(), &mut buf[got..]).expect("read env");
            if n == 0 || got == buf.len() {
                break;
            }
            got += n;
        }
        assert_eq!(wait_exit(child.pid), 0);
        // We don't assert exact contents — the test environment is
        // out of our control — but a successful inherit should print
        // *something*.
        assert!(got > 0, "Env::Inherit should pass through parent env");
    }

    #[test]
    fn env_explicit_overrides_with_caller_table() {
        // Build a controlled environment and read it back via `env`.
        let envp = CArgs::from_strs(&["CELLCTL_TEST=1", "FOO=bar"]).unwrap();
        let argv_v = if path_exists("/usr/bin/env") {
            argv(&["/usr/bin/env"])
        } else {
            argv(&["/bin/env"])
        };
        let child = spawn(&argv_v, Env::Explicit(&envp)).expect("spawn env");
        let mut out = alloc::vec::Vec::new();
        let mut buf = [0u8; 256];
        loop {
            let n = rustix::io::read(child.stdio.stdout_r.as_fd(), &mut buf).expect("read");
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        assert_eq!(wait_exit(child.pid), 0);
        let s = core::str::from_utf8(&out).expect("env output utf8");
        assert!(
            s.contains("CELLCTL_TEST=1") && s.contains("FOO=bar"),
            "explicit env not delivered: {s:?}"
        );
    }

    fn path_exists(p: &str) -> bool {
        let cs = CString::new(p).unwrap();
        rustix::fs::access(cs.as_c_str(), rustix::fs::Access::EXISTS).is_ok()
    }
}
