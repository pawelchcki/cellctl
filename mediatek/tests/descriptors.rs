//! USB config-descriptor parsing tests. Pure-byte, no syscalls — fast
//! enough to keep on every CI run, and the only check that catches CDC /
//! composite-layout regressions before hardware testing.

use mediatek::transport::descriptors::{parse_endpoints, DescError};

// Helpers for hand-building descriptor blocks.
fn config_desc(num_interfaces: u8) -> Vec<u8> {
    let mut d = vec![0u8; 9];
    d[0] = 9;
    d[1] = 0x02; // CONFIGURATION
    d[4] = num_interfaces;
    d
}

fn iface_desc(ifno: u8, num_eps: u8) -> Vec<u8> {
    let mut d = vec![0u8; 9];
    d[0] = 9;
    d[1] = 0x04; // INTERFACE
    d[2] = ifno;
    d[4] = num_eps;
    d
}

fn ep_desc(addr: u8, bulk: bool, max_packet: u16) -> Vec<u8> {
    let mut d = vec![0u8; 7];
    d[0] = 7;
    d[1] = 0x05; // ENDPOINT
    d[2] = addr;
    d[3] = if bulk { 0x02 } else { 0x03 }; // bulk vs interrupt
    d[4..6].copy_from_slice(&max_packet.to_le_bytes());
    d
}

#[test]
fn picks_first_bulk_pair_on_single_interface_device() {
    let mut buf = config_desc(1);
    buf.extend(iface_desc(0, 2));
    buf.extend(ep_desc(0x81, true, 64));
    buf.extend(ep_desc(0x01, true, 64));

    let (iface, num, ep_in, ep_out, mp) = parse_endpoints(&buf).unwrap();
    assert_eq!(iface, 0);
    assert_eq!(num, 1);
    assert_eq!(ep_in, 0x81);
    assert_eq!(ep_out, 0x01);
    assert_eq!(mp, 64);
}

#[test]
fn cdc_acm_layout_picks_data_interface_not_comms() {
    // Comms interface (iface 0) carries only an interrupt notify endpoint;
    // bulk pair lives on the data interface (iface 1). Parser must lock
    // onto iface 1.
    let mut buf = config_desc(2);
    buf.extend(iface_desc(0, 1));
    buf.extend(ep_desc(0x82, false, 16)); // interrupt notify
    buf.extend(iface_desc(1, 2));
    buf.extend(ep_desc(0x81, true, 64));
    buf.extend(ep_desc(0x01, true, 64));

    let (iface, num, ep_in, ep_out, _mp) = parse_endpoints(&buf).unwrap();
    assert_eq!(iface, 1);
    assert_eq!(num, 2);
    assert_eq!(ep_in, 0x81);
    assert_eq!(ep_out, 0x01);
}

#[test]
fn rejects_non_config_leading_byte() {
    let mut buf = config_desc(1);
    buf[1] = 0x01; // pretend it's a device descriptor
    assert_eq!(parse_endpoints(&buf), Err(DescError::Bad));
}

#[test]
fn rejects_truncated_input() {
    assert_eq!(parse_endpoints(&[]), Err(DescError::Bad));
    assert_eq!(parse_endpoints(&[9, 2, 0, 0]), Err(DescError::Bad));
}

#[test]
fn rejects_descriptor_with_oversized_len() {
    // A descriptor whose self-reported length exceeds the buffer.
    let mut buf = config_desc(1);
    buf.extend([99u8, 0x04, 0, 0, 1, 0xff, 0, 0, 0]); // bLength=99
    assert_eq!(parse_endpoints(&buf), Err(DescError::Bad));
}

#[test]
fn rejects_descriptor_with_zero_length() {
    let mut buf = config_desc(1);
    buf.extend([0u8, 0x04]); // bLength=0 — would loop forever without the check.
    assert_eq!(parse_endpoints(&buf), Err(DescError::Bad));
}

#[test]
fn no_bulk_pair_returns_no_bulk() {
    // Only interrupt endpoints — no bulk pair to find.
    let mut buf = config_desc(1);
    buf.extend(iface_desc(0, 2));
    buf.extend(ep_desc(0x81, false, 16));
    buf.extend(ep_desc(0x01, false, 16));
    assert_eq!(parse_endpoints(&buf), Err(DescError::NoBulk));
}

#[test]
fn bulk_in_only_no_out_returns_no_bulk() {
    let mut buf = config_desc(1);
    buf.extend(iface_desc(0, 1));
    buf.extend(ep_desc(0x81, true, 64));
    assert_eq!(parse_endpoints(&buf), Err(DescError::NoBulk));
}

#[test]
fn max_packet_size_masks_high_bits() {
    // wMaxPacketSize encodes additional-transactions in bits 11..13. The
    // packet size proper is the low 11 bits. 0x6040 → 0x040 = 64.
    let mut buf = config_desc(1);
    buf.extend(iface_desc(0, 2));
    buf.extend(ep_desc(0x81, true, 0x6040));
    buf.extend(ep_desc(0x01, true, 0x6040));
    let (_, _, _, _, mp) = parse_endpoints(&buf).unwrap();
    assert_eq!(mp, 64);
}

#[test]
fn does_not_pair_in_from_iface0_with_out_from_iface1() {
    // Pathological capture: iface 0 has only IN, iface 1 has only OUT.
    // Parser must not synthesize a bulk pair across interfaces — that
    // would point claim() at the wrong iface and the kernel would reject
    // bulk transfers.
    let mut buf = config_desc(2);
    buf.extend(iface_desc(0, 1));
    buf.extend(ep_desc(0x81, true, 64));
    buf.extend(iface_desc(1, 1));
    buf.extend(ep_desc(0x01, true, 64));

    assert_eq!(parse_endpoints(&buf), Err(DescError::NoBulk));
}
