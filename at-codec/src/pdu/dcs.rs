//! TS 23.038 §4 Data Coding Scheme.
//!
//! For TX cellctl emits only GSM-7 (`0x00`) or UCS-2 (`0x08`). For RX we
//! decode the alphabet plus message class and Message Waiting Indicator
//! group (used by some carriers for voicemail-light semantics).

use super::PduErr;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Alphabet {
    Gsm7,
    Data8,
    Ucs2,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MessageClass {
    None,
    Class0, // alert / flash
    Class1, // ME-specific (default)
    Class2, // SIM-specific
    Class3, // TE-specific
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Dcs {
    pub raw: u8,
    pub alphabet: Alphabet,
    pub class: MessageClass,
    /// Message Waiting Indicator group flag — true for the 0xC0..0xFF
    /// MWI groups (voicemail / fax / email / other), false otherwise.
    pub is_mwi: bool,
}

impl Dcs {
    pub const GSM7: Dcs = Dcs {
        raw: 0x00,
        alphabet: Alphabet::Gsm7,
        class: MessageClass::None,
        is_mwi: false,
    };
    pub const UCS2: Dcs = Dcs {
        raw: 0x08,
        alphabet: Alphabet::Ucs2,
        class: MessageClass::None,
        is_mwi: false,
    };

    pub fn decode(raw: u8) -> Result<Dcs, PduErr> {
        // §4 coding-group split.
        let group = raw >> 4;
        match group {
            // 0000xxxx — general data coding indication
            0b0000..=0b0011 => {
                let alphabet = match (raw >> 2) & 0b11 {
                    0 => Alphabet::Gsm7,
                    1 => Alphabet::Data8,
                    2 => Alphabet::Ucs2,
                    _ => return Err(PduErr::BadDcs),
                };
                let class = if raw & 0b10000 != 0 {
                    match raw & 0b11 {
                        0 => MessageClass::Class0,
                        1 => MessageClass::Class1,
                        2 => MessageClass::Class2,
                        _ => MessageClass::Class3,
                    }
                } else {
                    MessageClass::None
                };
                Ok(Dcs {
                    raw,
                    alphabet,
                    class,
                    is_mwi: false,
                })
            }
            // 1100..1110 — MWI groups (1100 discard, 1101 store GSM7,
            // 1110 store UCS2). The text alphabet differs per group.
            0b1100 | 0b1101 => Ok(Dcs {
                raw,
                alphabet: Alphabet::Gsm7,
                class: MessageClass::None,
                is_mwi: true,
            }),
            0b1110 => Ok(Dcs {
                raw,
                alphabet: Alphabet::Ucs2,
                class: MessageClass::None,
                is_mwi: true,
            }),
            // 1111 — data coding / message class
            0b1111 => {
                let alphabet = if raw & 0b100 == 0 {
                    Alphabet::Gsm7
                } else {
                    Alphabet::Data8
                };
                let class = match raw & 0b11 {
                    0 => MessageClass::Class0,
                    1 => MessageClass::Class1,
                    2 => MessageClass::Class2,
                    _ => MessageClass::Class3,
                };
                Ok(Dcs {
                    raw,
                    alphabet,
                    class,
                    is_mwi: false,
                })
            }
            _ => Ok(Dcs {
                raw,
                alphabet: Alphabet::Gsm7,
                class: MessageClass::None,
                is_mwi: false,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gsm7_zero() {
        let d = Dcs::decode(0x00).unwrap();
        assert_eq!(d.alphabet, Alphabet::Gsm7);
        assert_eq!(d.class, MessageClass::None);
    }

    #[test]
    fn ucs2_8() {
        let d = Dcs::decode(0x08).unwrap();
        assert_eq!(d.alphabet, Alphabet::Ucs2);
    }

    #[test]
    fn class_set_via_general_group() {
        // 0001_0001 = general, has-class-bit=1, class 1 (ME)
        let d = Dcs::decode(0b0001_0001).unwrap();
        assert_eq!(d.class, MessageClass::Class1);
        assert_eq!(d.alphabet, Alphabet::Gsm7);
    }

    #[test]
    fn mwi_ucs2_group() {
        let d = Dcs::decode(0xE5).unwrap();
        assert_eq!(d.alphabet, Alphabet::Ucs2);
        assert!(d.is_mwi);
    }
}
