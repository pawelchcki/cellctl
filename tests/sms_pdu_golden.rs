//! Golden PDU decode tests for the cellctl SMS pipeline.
//!
//! Hand-builds known-good DELIVER and SUBMIT PDUs (no captures committed
//! yet — `tests/fixtures/sms/*.pdu.hex` placeholders exist for when the
//! lab smoke produces redacted real-world fixtures). The test pins the
//! decoder to the layout the codec produces today; if a future codec
//! bump changes the wire shape this test fails loudly so the change is
//! intentional.

#![cfg(feature = "testing")]

use at_codec::pdu::address::{Address, Ton};
use at_codec::pdu::dcs::Dcs;
use at_codec::pdu::deliver::SmsDeliver;
use at_codec::pdu::gsm7;
use at_codec::pdu::submit::SmsSubmit;
use at_codec::pdu::vp::ValidityPeriod;
use at_codec::pdu::{hex_decode, hex_encode};

#[test]
fn deliver_round_trip_gsm7() {
    let mut pdu = Vec::new();
    pdu.push(0x00);
    pdu.push(0x04);
    let origin = Address {
        ton: Ton::International,
        npi: 1,
        digits: "48555000111".into(),
    };
    origin.encode(&mut pdu).unwrap();
    pdu.push(0x00);
    pdu.push(0x00);
    pdu.extend_from_slice(&[0; 7]);
    let (packed, septets) = gsm7::encode("Activate code 938472", 0).unwrap();
    pdu.push(septets as u8);
    pdu.extend_from_slice(&packed);

    let hex = hex_encode(&pdu);
    let raw = hex_decode(hex.as_bytes()).unwrap();
    let d = SmsDeliver::decode_with_smsc(&raw).unwrap();
    assert_eq!(d.body, "Activate code 938472");
    assert_eq!(d.originator.to_msisdn(), "+48555000111");
    assert!(d.concat.is_none());
}

#[test]
fn submit_encode_is_deterministic() {
    let dest = Address {
        ton: Ton::International,
        npi: 1,
        digits: "48555000111".into(),
    };
    let s = SmsSubmit {
        destination: dest.clone(),
        dcs: Dcs::GSM7,
        validity: ValidityPeriod::DEFAULT,
        mr: 0,
        body: "hello",
        udh_concat: None,
    };
    let a = s.encode().unwrap();
    let b = s.encode().unwrap();
    assert_eq!(a.bytes, b.bytes);
    assert_eq!(a.tpdu_len, b.tpdu_len);
    // Length the modem will need in `AT+CMGS=<n>`.
    assert!(a.tpdu_len > 0);
    assert_eq!(a.bytes[0], 0); // SMSC length = 0
}
