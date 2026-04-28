//! Tiny no_std argv parser. Replaces `lexopt` (which pulls in `std`).
//!
//! Supports the only forms our CLI uses:
//!   - `--long=value`
//!   - `--long value`
//!   - `-h`
//!   - bare positional values
//!
//! No `--` end-of-options handling and no clustered shorts. Non-utf-8
//! argv is rejected at the boundary by `collect_args`.

use alloc::string::String;
use alloc::vec::Vec;

#[derive(Debug)]
pub enum Arg<'a> {
    Long(&'a str, Option<String>),
    Short(char),
    Value(String),
}

#[derive(Debug)]
pub enum ParseError {
    /// Long option with no value, but caller asked for one.
    MissingValue(String),
    /// Bad short cluster (e.g. `-`).
    BadShort(String),
}

pub struct Parser {
    args: Vec<String>,
    next: usize,
    /// Name of the last long option, used for `MissingValue` error reporting.
    last_long: Option<String>,
}

impl Parser {
    /// Build from already-collected, utf-8-validated argv (skip argv[0]).
    pub fn new(args: Vec<String>) -> Self {
        Self {
            args,
            next: 0,
            last_long: None,
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<Arg<'_>>, ParseError> {
        if self.next >= self.args.len() {
            return Ok(None);
        }
        let raw = &self.args[self.next];
        self.next += 1;

        if let Some(rest) = raw.strip_prefix("--") {
            if let Some(eq) = rest.find('=') {
                let (name, val) = rest.split_at(eq);
                let val = &val[1..];
                self.last_long = Some(name.into());
                return Ok(Some(Arg::Long(
                    self.last_long.as_deref().unwrap(),
                    Some(val.into()),
                )));
            }
            self.last_long = Some(rest.into());
            return Ok(Some(Arg::Long(self.last_long.as_deref().unwrap(), None)));
        }
        if let Some(rest) = raw.strip_prefix('-') {
            if rest.is_empty() {
                return Err(ParseError::BadShort(raw.clone()));
            }
            let mut chars = rest.chars();
            let c = chars.next().unwrap();
            if chars.next().is_some() {
                return Err(ParseError::BadShort(raw.clone()));
            }
            self.last_long = None;
            return Ok(Some(Arg::Short(c)));
        }
        let v = raw.clone();
        self.last_long = None;
        Ok(Some(Arg::Value(v)))
    }

    /// Take the value following the most recent long option (i.e. the
    /// `--name value` form). Refuses to consume a token that begins with
    /// `-`, since `mediatek --vid --pid 0x2000` would otherwise silently
    /// set `vid="--pid"` and lose the `--pid` flag entirely.
    pub fn value(&mut self) -> Result<String, ParseError> {
        let name = || self.last_long.clone().unwrap_or_else(|| "?".into());
        if self.next >= self.args.len() {
            return Err(ParseError::MissingValue(name()));
        }
        if self.args[self.next].starts_with('-') {
            return Err(ParseError::MissingValue(name()));
        }
        let v = self.args[self.next].clone();
        self.next += 1;
        Ok(v)
    }
}

/// Hex parser accepting an optional `0x` / `0X` prefix.
#[allow(clippy::result_unit_err)]
pub fn parse_hex_u16(s: &str) -> Result<u16, ()> {
    let stripped = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    u16::from_str_radix(stripped, 16).map_err(|_| ())
}

/// Hex parser accepting an optional `0x` / `0X` prefix.
#[allow(clippy::result_unit_err)]
pub fn parse_hex_u32(s: &str) -> Result<u32, ()> {
    let stripped = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    u32::from_str_radix(stripped, 16).map_err(|_| ())
}

/// Decimal `BUS:DEV` pair, matching the `/dev/bus/usb/<bus>/<dev>` layout.
pub fn parse_bus_dev(s: &str) -> Option<(u16, u16)> {
    let (a, b) = s.split_once(':')?;
    let bus = a.parse().ok()?;
    let dev = b.parse().ok()?;
    Some((bus, dev))
}

/// Read libc-style argv into a Vec of utf-8 strings, skipping argv[0].
///
/// # Safety
///
/// `argv` must point at an array of at least `argc` `*const u8` pointers
/// (the libc main / `origin` contract). Each non-null pointer in that
/// array must be a NUL-terminated C string. A pointer past the end of
/// the array, or a non-NUL-terminated string, is undefined behavior.
#[allow(clippy::result_unit_err)]
pub unsafe fn collect_args(argc: isize, argv: *const *const u8) -> Result<Vec<String>, ()> {
    if argc <= 1 || argv.is_null() {
        return Ok(Vec::new());
    }
    let argc = argc as usize;
    let mut out = Vec::with_capacity(argc - 1);
    for i in 1..argc {
        // SAFETY: argv is a null-terminated array of NUL-terminated C
        // strings, per the caller's contract; argc bounds the loop.
        let p = unsafe { *argv.add(i) };
        if p.is_null() {
            break;
        }
        let mut len = 0;
        unsafe {
            while *p.add(len) != 0 {
                len += 1;
            }
        }
        let slice = unsafe { core::slice::from_raw_parts(p, len) };
        match core::str::from_utf8(slice) {
            Ok(s) => out.push(String::from(s)),
            Err(_) => return Err(()),
        }
    }
    Ok(out)
}
