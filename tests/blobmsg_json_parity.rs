//! JSON-to-blob differential parity for the daemon reply encoder against real
//! `libblobmsg_json`. The semantic gate renders both encodings through the C
//! formatter, so attr-width choices do not matter.

#![cfg(feature = "testing")]

use serde_json::{Number, Value};
use ubus_testkit::{json, skip};

const SEEDS: u64 = 512;

// ---- deterministic PRNG (SplitMix64) --------------------------------

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        // Fold the seed so seed 0 doesn't degenerate to an all-zero
        // stream; SplitMix64 is otherwise fine from any state.
        Self(seed ^ 0xA0761D6478BD642F)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n` (n > 0).
    fn below(&mut self, n: u32) -> u32 {
        (self.next_u64() % u64::from(n)) as u32
    }
}

fn random_string(rng: &mut Rng) -> String {
    let mut value = String::new();
    for _ in 0..rng.below(13) {
        let c = match rng.below(102) {
            n @ 0..=94 => char::from_u32(u32::from(b' ') + n).expect("printable ASCII"),
            95 => 'é',
            96 => '☕',
            97 => '\t',
            98 => '\n',
            99 => '\r',
            100 => '\u{0008}',
            _ => '\u{001f}',
        };
        value.push(c);
    }
    value
}

fn unique_key(rng: &mut Rng, object: &serde_json::Map<String, Value>) -> String {
    let mut key = random_string(rng);
    if !object.contains_key(&key) {
        return key;
    }

    let base = key.clone();
    let mut suffix = 1;
    loop {
        key = format!("{base}{suffix}");
        if !object.contains_key(&key) {
            return key;
        }
        suffix += 1;
    }
}

fn biased_int(rng: &mut Rng) -> i64 {
    const BOUNDARIES: [i64; 9] = [
        0,
        1,
        -1,
        i32::MAX as i64,
        i32::MAX as i64 + 1,
        i32::MIN as i64,
        i32::MIN as i64 - 1,
        i64::MAX,
        i64::MIN,
    ];

    if rng.below(3) != 0 {
        BOUNDARIES[rng.below(BOUNDARIES.len() as u32) as usize]
    } else {
        rng.next_u64() as i64
    }
}

fn biased_u64_overflow(rng: &mut Rng) -> u64 {
    const BOUNDARIES: [u64; 2] = [i64::MAX as u64 + 1, u64::MAX];

    if rng.below(3) != 0 {
        BOUNDARIES[rng.below(BOUNDARIES.len() as u32) as usize]
    } else {
        i64::MAX as u64 + 1 + rng.next_u64() % (u64::MAX - i64::MAX as u64)
    }
}

fn random_double(rng: &mut Rng) -> f64 {
    const FIXED: [f64; 5] = [1.5, 0.1, 1e20, 100.0, 0.30000000000000004];

    if rng.below(3) != 0 {
        FIXED[rng.below(FIXED.len() as u32) as usize]
    } else {
        (rng.next_u64() as i64) as f64 / f64::from(rng.below(1024) + 1)
    }
}

fn random_object(rng: &mut Rng, depth: u8) -> serde_json::Map<String, Value> {
    let mut object = serde_json::Map::new();
    for _ in 0..rng.below(7) {
        let key = unique_key(rng, &object);
        object.insert(key, random_value(rng, depth));
    }
    object
}

fn random_value(rng: &mut Rng, depth: u8) -> Value {
    match if depth == 3 {
        rng.below(6)
    } else {
        rng.below(8)
    } {
        0 => Value::String(random_string(rng)),
        1 => Value::Number(Number::from(biased_int(rng))),
        2 => Value::Number(Number::from_f64(random_double(rng)).expect("finite double")),
        3 => Value::Bool(rng.below(2) != 0),
        4 => Value::Null,
        5 => Value::Number(Number::from(biased_u64_overflow(rng))),
        6 => Value::Object(random_object(rng, depth + 1)),
        _ => Value::Array(
            (0..rng.below(5))
                .map(|_| random_value(rng, depth + 1))
                .collect(),
        ),
    }
}

#[test]
fn json_reply_semantic_parity_random_values() {
    if !json::AVAILABLE_JSON {
        skip::or_skip(
            "blobmsg_json_parity json_reply_semantic_parity_random_values",
            "libblobmsg_json unavailable",
        );
        return;
    }

    for seed in 0..SEEDS {
        let mut rng = Rng::new(seed);
        let value = Value::Object(random_object(&mut rng, 0));
        let table = cellctl::ubus_methods::json_reply(&value).expect("encode JSON reply");
        let mine = json::format_attr_bytes(table.as_slice(), true).expect("format cellctl blob");
        let reference = json::reference_from_json(&value.to_string()).expect("reference JSON");
        assert_eq!(mine, reference.formatted, "seed {seed}, value {value}");
    }
}

#[test]
fn json_reply_empty_object() {
    if !json::AVAILABLE_JSON {
        skip::or_skip(
            "blobmsg_json_parity json_reply_empty_object",
            "libblobmsg_json unavailable",
        );
        return;
    }

    let value = serde_json::json!({});
    let table = cellctl::ubus_methods::json_reply(&value).expect("encode empty JSON reply");
    let mine = json::format_attr_bytes(table.as_slice(), true).expect("format cellctl blob");
    let reference = json::reference_from_json("{}").expect("reference JSON");
    assert_eq!(mine, reference.formatted);
}

#[test]
fn promoted_null_and_u64_regressions() {
    if !json::AVAILABLE_JSON {
        skip::or_skip(
            "blobmsg_json_parity promoted_null_and_u64_regressions",
            "libblobmsg_json unavailable",
        );
        return;
    }

    for value in [
        serde_json::json!({"n": null}),
        serde_json::json!({"u": 18446744073709551615u64}),
    ] {
        let table = cellctl::ubus_methods::json_reply(&value).expect("encode JSON reply");
        let mine = json::format_attr_bytes(table.as_slice(), true).expect("format cellctl blob");
        let reference = json::reference_from_json(&value.to_string()).expect("reference JSON");
        assert_eq!(mine, reference.formatted, "value {value}");
        assert_eq!(table.contents(), reference.inner_bytes, "value {value}");
    }
}
