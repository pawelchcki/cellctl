//! Pure-byte USB config-descriptor parsing. Lives outside `usbfs` (which
//! requires the `linux-usbfs` feature) so the parser can be unit-tested
//! against captured descriptor blobs without dragging in syscalls.

#[derive(Debug, PartialEq, Eq)]
pub enum DescError {
    /// Truncated or malformed bytes — length fields run past the buffer,
    /// or the leading descriptor isn't CONFIG (0x02).
    Bad,
    /// No interface contained both a bulk-IN and a bulk-OUT endpoint.
    NoBulk,
}

/// Parse a config-descriptor block returned by usbfs (kernel concatenates
/// the device descriptor + first configuration descriptor block). The
/// caller must pass the bytes *after* the 18-byte device descriptor —
/// i.e. starting at the configuration descriptor.
///
/// Returns `(interface, num_interfaces, ep_in, ep_out, max_packet)`.
/// `interface` is the one that owns the first complete bulk-IN /
/// bulk-OUT pair — for a CDC ACM device that's the CDC Data interface
/// (typically 1), not the Communications interface (0) which has only
/// an interrupt notification endpoint.
pub fn parse_endpoints(mut buf: &[u8]) -> Result<(u8, u8, u8, u8, u16), DescError> {
    // First descriptor must be CONFIG (0x02); bNumInterfaces is at offset 4.
    if buf.len() < 9 || buf[1] != 0x02 {
        return Err(DescError::Bad);
    }
    let num_interfaces = buf[4];

    let mut current_iface: Option<u8> = None;
    let mut found_iface: Option<u8> = None;
    let mut ep_in: Option<u8> = None;
    let mut ep_out: Option<u8> = None;
    let mut max_packet: u16 = 64;

    while !buf.is_empty() {
        if buf.len() < 2 {
            return Err(DescError::Bad);
        }
        let len = buf[0] as usize;
        let ty = buf[1];
        if len < 2 || len > buf.len() {
            return Err(DescError::Bad);
        }
        let desc = &buf[..len];
        match ty {
            // Interface descriptor (USB 2.0 §9.6.5). On a new iface, drop
            // any partial bulk pair carried over so we don't pair an IN
            // from one interface with an OUT from another.
            0x04 if desc.len() >= 3 => {
                let n = desc[2];
                if current_iface != Some(n) {
                    current_iface = Some(n);
                    if found_iface.is_none() {
                        ep_in = None;
                        ep_out = None;
                    }
                }
            }
            // Endpoint descriptor (USB 2.0 §9.6.6). Bulk transfer type is
            // bmAttributes & 0x03 == 0x02; direction is the MSB of
            // bEndpointAddress.
            0x05 if current_iface.is_some() && desc.len() >= 6 => {
                let addr = desc[2];
                let attr = desc[3];
                let mp = u16::from_le_bytes([desc[4], desc[5]]) & 0x07FF;
                if attr & 0x03 == 0x02 {
                    let iface = current_iface.unwrap();
                    if addr & 0x80 != 0 && ep_in.is_none() {
                        ep_in = Some(addr);
                        max_packet = mp.max(max_packet);
                    } else if addr & 0x80 == 0 && ep_out.is_none() {
                        ep_out = Some(addr);
                        max_packet = mp.max(max_packet);
                    }
                    if ep_in.is_some() && ep_out.is_some() && found_iface.is_none() {
                        found_iface = Some(iface);
                    }
                }
            }
            _ => {}
        }
        buf = &buf[len..];
        if found_iface.is_some() {
            break;
        }
    }
    match (found_iface, ep_in, ep_out) {
        (Some(i), Some(a), Some(b)) => Ok((i, num_interfaces, a, b, max_packet)),
        _ => Err(DescError::NoBulk),
    }
}
