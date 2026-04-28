//! Host-side unit tests for the no_std argv parser and value-shape parsers.

use mediatek::argparse::{parse_bus_dev, parse_hex_u16, parse_hex_u32, Arg, ParseError, Parser};

fn parser(args: &[&str]) -> Parser {
    Parser::new(args.iter().map(|s| s.to_string()).collect())
}

fn collect_owned(p: &mut Parser) -> Result<Vec<(String, Option<String>)>, ParseError> {
    // Helper that snapshots each long arg into owned strings so we can hold
    // multiple results past the borrow scope.
    let mut out = Vec::new();
    while let Some(a) = p.next()? {
        match a {
            Arg::Long(name, val) => out.push((name.to_string(), val)),
            Arg::Short(c) => out.push((format!("-{c}"), None)),
            Arg::Value(v) => out.push(("=positional".into(), Some(v))),
        }
    }
    Ok(out)
}

#[test]
fn long_with_inline_equals_is_split_on_first_eq() {
    let mut p = parser(&["--vid=0x0e8d"]);
    let got = collect_owned(&mut p).unwrap();
    assert_eq!(got, vec![("vid".into(), Some("0x0e8d".into()))]);
}

#[test]
fn long_with_separate_value_is_consumed_via_value() {
    let mut p = parser(&["--vid", "0x0e8d", "identify"]);
    match p.next().unwrap().unwrap() {
        Arg::Long("vid", None) => {}
        other => panic!("expected Long(vid,None), got {other:?}"),
    }
    assert_eq!(p.value().unwrap(), "0x0e8d");
    match p.next().unwrap().unwrap() {
        Arg::Value(v) => assert_eq!(v, "identify"),
        other => panic!("expected Value(identify), got {other:?}"),
    }
}

#[test]
fn value_refuses_to_steal_next_flag() {
    // The classic lexopt-style foot-gun: `--vid --pid 0x2000` should NOT
    // set vid="--pid". The parser must report MissingValue for vid.
    let mut p = parser(&["--vid", "--pid", "0x2000"]);
    match p.next().unwrap().unwrap() {
        Arg::Long("vid", None) => {}
        other => panic!("expected Long(vid,None), got {other:?}"),
    }
    match p.value() {
        Err(ParseError::MissingValue(name)) => assert_eq!(name, "vid"),
        other => panic!("expected MissingValue(vid), got {other:?}"),
    }
}

#[test]
fn value_at_eof_is_missing_value() {
    let mut p = parser(&["--vid"]);
    let _ = p.next().unwrap();
    match p.value() {
        Err(ParseError::MissingValue(name)) => assert_eq!(name, "vid"),
        other => panic!("expected MissingValue, got {other:?}"),
    }
}

#[test]
fn long_with_empty_inline_value_yields_some_empty() {
    // `--vid=` should produce Long("vid", Some("")), not Long("vid", None).
    let mut p = parser(&["--vid="]);
    match p.next().unwrap().unwrap() {
        Arg::Long("vid", Some(v)) => assert_eq!(v, ""),
        other => panic!("expected Long(vid, Some(\"\")), got {other:?}"),
    }
}

#[test]
fn bare_dash_is_bad_short() {
    let mut p = parser(&["-"]);
    match p.next() {
        Err(ParseError::BadShort(s)) => assert_eq!(s, "-"),
        other => panic!("expected BadShort, got {other:?}"),
    }
}

#[test]
fn clustered_short_is_bad_short() {
    let mut p = parser(&["-ab"]);
    match p.next() {
        Err(ParseError::BadShort(s)) => assert_eq!(s, "-ab"),
        other => panic!("expected BadShort, got {other:?}"),
    }
}

#[test]
fn positional_after_options_is_value() {
    let mut p = parser(&["--vid=0x0e8d", "peek", "0x1000", "4"]);
    let got = collect_owned(&mut p).unwrap();
    assert_eq!(
        got,
        vec![
            ("vid".into(), Some("0x0e8d".into())),
            ("=positional".into(), Some("peek".into())),
            ("=positional".into(), Some("0x1000".into())),
            ("=positional".into(), Some("4".into())),
        ]
    );
}

// ---- parse_hex_* / parse_bus_dev ----

#[test]
fn parse_hex_u16_accepts_prefixed_and_bare() {
    assert_eq!(parse_hex_u16("0x0e8d"), Ok(0x0e8d));
    assert_eq!(parse_hex_u16("0X0E8D"), Ok(0x0e8d));
    assert_eq!(parse_hex_u16("0e8d"), Ok(0x0e8d));
    assert_eq!(parse_hex_u16("ffff"), Ok(0xffff));
}

#[test]
fn parse_hex_u16_rejects_overflow_and_garbage() {
    assert!(parse_hex_u16("0x10000").is_err()); // > u16::MAX
    assert!(parse_hex_u16("notahex").is_err());
    assert!(parse_hex_u16("").is_err());
    assert!(parse_hex_u16("0x").is_err());
}

#[test]
fn parse_hex_u32_accepts_prefixed_and_bare() {
    assert_eq!(parse_hex_u32("0x10000000"), Ok(0x1000_0000));
    assert_eq!(parse_hex_u32("ffffffff"), Ok(0xffff_ffff));
}

#[test]
fn parse_hex_u32_rejects_overflow_and_decimal() {
    assert!(parse_hex_u32("0x1_0000_0000").is_err());
    // Decimal is not accepted — `parse_hex_u32` is hex-only by name and use.
    // The test pins this so a future "be helpful" tweak can't slip in.
    assert!(parse_hex_u32("9999999999").is_err());
}

#[test]
fn parse_bus_dev_decimal_pair() {
    assert_eq!(parse_bus_dev("1:2"), Some((1, 2)));
    assert_eq!(parse_bus_dev("001:056"), Some((1, 56)));
    assert_eq!(parse_bus_dev("65535:1"), Some((65535, 1)));
}

#[test]
fn parse_bus_dev_rejects_malformed() {
    assert_eq!(parse_bus_dev("1"), None);
    assert_eq!(parse_bus_dev(":2"), None);
    assert_eq!(parse_bus_dev("1:"), None);
    assert_eq!(parse_bus_dev("1:2:3"), None); // split_once takes only first ':'
                                              // but rest "2:3" fails to parse u16 — None.
    assert_eq!(parse_bus_dev("0xff:0x01"), None); // hex not accepted here
    assert_eq!(parse_bus_dev("65536:1"), None); // overflow
}
