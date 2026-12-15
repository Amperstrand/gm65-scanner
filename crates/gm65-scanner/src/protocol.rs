//! GM65 Scanner Protocol
//!
//! Command and response handling for GM65 QR scanner modules.
//! Protocol reverse-engineered from specter-diy's qr.py:
//! <https://github.com/cryptoadvance/specter-diy/blob/master/src/hosts/qr.py>
//!
//! # Protocol Format
//!
//! All commands follow this structure:
//! `[7E 00] [type:1] [len:1] [addr_hi] [addr_lo] [value:N] [AB CD]`
//!
//! - Header: `7E 00` (2 bytes)
//! - Type: `07` (get) or `08` (set) or `09` (save)
//! - Length: number of bytes following this field (addr + value)
//! - Address: 2-byte register address, MSB first (big-endian)
//! - Value: data bytes
//! - Suffix: `AB CD` (sentinel, NOT a real checksum)
//!
//! # Response Format
//!
//! Responses are 7 bytes: `02 00 00 01 [value_byte] 33 31`
//!
//! - Bytes 0-3: prefix `02 00 00 01` (success indicator)
//! - Byte 4: the register value (for get_setting responses)
//! - Bytes 5-6: `33 31` (constant suffix)
//!
//! A frame is a response only with all three parts in place: 7 bytes, the
//! prefix at bytes 0-3 and the suffix at bytes 5-6. [`Gm65Response::parse`]
//! returns [`Gm65Response::Invalid`] for anything else.
//!
//! **CRITICAL**: Responses do NOT start with `7E 00` and do NOT end with `0x55`.
//! The datasheet protocol description is misleading/incorrect.

extern crate alloc;

use alloc::vec::Vec;

/// Command frame header bytes.
pub const HEADER: [u8; 2] = [0x7E, 0x00];

/// Sentinel suffix appended to set/get commands (not a real CRC).
// GM65: **The `AB CD` suffix is NOT a CRC/XOR checksum.** It is a constant sentinel meaning "no checksum". The specter-diy code names it `CRC_NO_CHECKSUM`.
pub const CRC_NO_CHECKSUM: [u8; 2] = [0xAB, 0xCD];

/// Sentinel suffix for the save-settings command.
///
/// The GM65 save command uses `0xDE 0xC8` instead of the standard
/// `0xAB 0xCD` sentinel, confirmed by specter-diy's protocol implementation.
pub const SAVE_SENTINEL: [u8; 2] = [0xDE, 0xC8];

/// Response prefix: `02 00 00 01` indicates a successful operation.
// GM65: **Critical**: Responses do NOT start with `7E 00` and do NOT end with `0x55`. The datasheet's response format is wrong.
pub const RESPONSE_PREFIX: [u8; 4] = [0x02, 0x00, 0x00, 0x01];

/// The last two bytes of every response: `33 31` at bytes 5 and 6.
// GM65: | Suffix | 5-6 | Always `33 31` |
pub const RESPONSE_SUFFIX: [u8; 2] = [0x33, 0x31];

/// Expected response frame length in bytes.
// GM65: For `get_setting` queries, the scanner responds with exactly 7 bytes:
pub const RESPONSE_LEN: usize = 7;

/// Command type: set register parameter.
pub const CMD_SET_PARAM: u8 = 0x08;

/// Command type: get register parameter.
pub const CMD_GET_PARAM: u8 = 0x07;

/// Command type: save settings to NVRAM.
pub const CMD_SAVE: u8 = 0x09;

/// GM65 register addresses.
///
/// Each variant's discriminant is the 16-bit register address used in
/// command frames. Use [`Register::address_bytes()`] to get the wire format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum Register {
    /// Serial output mode (0x000D). Bits 0-1 control output format.
    SerialOutput = 0x000D,
    /// Settings register (0x0000). Controls always-on, sound, aim, light, mode.
    Settings = 0x0000,
    /// Baud rate (0x002A). 2-byte value register.
    BaudRate = 0x002A,
    /// Scan enable (0x0002). Write 0x01 to trigger, 0x00 to stop.
    ScanEnable = 0x0002,
    /// Inter-scan timeout (0x0006). 0x00 disables timeout.
    Timeout = 0x0006,
    /// Scan interval in milliseconds (0x0005).
    ScanInterval = 0x0005,
    /// Delay before re-scanning same barcode (0x0013).
    SameBarcodeDelay = 0x0013,
    /// Firmware version (0x00E2). Read-only.
    Version = 0x00E2,
    /// Raw mode setting (0x00BC). Some firmware versions require specific value.
    RawMode = 0x00BC,
    /// Barcode type filter (0x002C).
    ///
    /// **Known issue on GM65 firmware 0.87**: Write is ACKed but not persisted.
    /// Verify-read returns the original value. This is a firmware quirk — QR
    /// scanning works regardless since the scanner auto-detects barcode types.
    BarType = 0x002C,
    /// QR code enable (0x003F). Set to 0x01 to enable QR decoding.
    QrEnable = 0x003F,
    /// Function register (0x00D9, write-only): 0x55 reset to defaults,
    /// 0xA0 mild sleep, 0xA5 deep sleep + module reboot on next UART
    /// activity (`deep_sleep_reboot`).
    FactoryReset = 0x00D9,
}

impl Register {
    /// Return the 2-byte register address in wire format (MSB first).
    pub fn address_bytes(&self) -> [u8; 2] {
        let addr = *self as u16;
        [(addr >> 8) as u8, (addr & 0xFF) as u8]
    }
}

/// Supported baud rates for the GM65 UART interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum BaudRate {
    /// 9600 baud.
    Bps9600 = 0x00,
    /// 19200 baud.
    Bps19200 = 0x01,
    /// 38400 baud.
    Bps38400 = 0x02,
    /// 57600 baud.
    Bps57600 = 0x03,
    /// 115200 baud (recommended default).
    Bps115200 = 0x1A,
}

impl BaudRate {
    /// Map a find-baud response zone-bit code to a baud rate (#107).
    ///
    /// The find-baud echo names the module's CURRENT baud as a zone-bit
    /// code — a DIFFERENT encoding from the 1-byte set-register values
    /// returned by [`BaudRate::value`]: a 9600-baud module answers
    /// `0x0139` while `BaudRate::Bps9600.value()` is `0x00`, and only
    /// 115200 (`0x001A`) coincides in both encodings. Table from the
    /// GM65 user manual (Appendix A/B, query-baud-rate replies):
    ///
    /// | Zone code | Baud |
    /// |-----------|------|
    /// | `0x09C4` | 1200 (not a `BaudRate` variant) |
    /// | `0x0271` | 4800 (not a `BaudRate` variant) |
    /// | `0x0139` | 9600 |
    /// | `0x00D0` | 14400 (not a `BaudRate` variant) |
    /// | `0x009C` | 19200 |
    /// | `0x004E` | 38400 |
    /// | `0x0034` | 57600 |
    /// | `0x001A` | 115200 |
    ///
    /// Returns `None` for codes outside the supported rates.
    pub fn from_find_baud_code(code: u16) -> Option<Self> {
        match code {
            0x0139 => Some(BaudRate::Bps9600),
            0x009C => Some(BaudRate::Bps19200),
            0x004E => Some(BaudRate::Bps38400),
            0x0034 => Some(BaudRate::Bps57600),
            0x001A => Some(BaudRate::Bps115200),
            _ => None,
        }
    }

    /// Return the 1-byte baud rate code used in set-baud commands.
    pub fn value(&self) -> u8 {
        *self as u8
    }

    /// Return the actual baud rate as an integer (e.g., 115200).
    pub fn as_u32(&self) -> u32 {
        match self {
            BaudRate::Bps9600 => 9600,
            BaudRate::Bps19200 => 19200,
            BaudRate::Bps38400 => 38400,
            BaudRate::Bps57600 => 57600,
            BaudRate::Bps115200 => 115200,
        }
    }
}

/// Build the manual's "find baud rate" frame (Appendix A):
/// `7E 00 07 01 00 2A 02 D8 0F`. The module replies with an 8-byte echo
/// `02 00 00 02 <code_lo> <code_hi> SS SS` naming its CURRENT baud
/// (zone-bit codes: 0x0139=9600 ... 0x001A=115200).
pub fn build_find_baud() -> [u8; 9] {
    [
        HEADER[0],
        HEADER[1],
        CMD_GET_PARAM,
        0x01,
        0x00,
        0x2A,
        0x02,
        0xD8,
        0x0F,
    ]
}

/// Parse an 8-byte find-baud echo into a baud-rate zone-bit code.
/// Returns None for wrong shape.
pub fn parse_find_baud_response(data: &[u8]) -> Option<u16> {
    if data.len() < 6 || data[0..4] != [0x02, 0x00, 0x00, 0x02] {
        return None;
    }
    Some(u16::from_le_bytes([data[4], data[5]]))
}

/// Build a get-setting command frame (9 bytes).
///
/// Returns a complete command frame that reads the register at `addr`.
pub fn build_get_setting(addr: [u8; 2]) -> [u8; 9] {
    [
        HEADER[0],
        HEADER[1],
        CMD_GET_PARAM,
        0x01,
        addr[0],
        addr[1],
        0x01,
        CRC_NO_CHECKSUM[0],
        CRC_NO_CHECKSUM[1],
    ]
}

/// Build a set-setting command frame (9 bytes) with a 1-byte value.
pub fn build_set_setting(addr: [u8; 2], value: u8) -> [u8; 9] {
    [
        HEADER[0],
        HEADER[1],
        CMD_SET_PARAM,
        0x01,
        addr[0],
        addr[1],
        value,
        CRC_NO_CHECKSUM[0],
        CRC_NO_CHECKSUM[1],
    ]
}

/// Build a set-setting command frame (10 bytes) with a 2-byte value.
///
/// Used for registers that require 2-byte values (e.g., baud rate).
pub fn build_set_setting_2byte(addr: [u8; 2], value: [u8; 2]) -> [u8; 10] {
    [
        HEADER[0],
        HEADER[1],
        CMD_SET_PARAM,
        0x02,
        addr[0],
        addr[1],
        value[0],
        value[1],
        CRC_NO_CHECKSUM[0],
        CRC_NO_CHECKSUM[1],
    ]
}

/// Build a save-settings command frame (9 bytes).
///
/// Uses the save-specific sentinel `0xDE 0xC8` instead of the standard
/// `0xAB 0xCD` suffix. This is confirmed by the specter-diy protocol
/// implementation.
pub fn build_save_settings() -> [u8; 9] {
    [
        0x7E,
        0x00,
        0x09,
        0x01,
        0x00,
        0x00,
        0x00,
        SAVE_SENTINEL[0],
        SAVE_SENTINEL[1],
    ]
}

/// Build a factory-reset command frame (9 bytes).
pub fn build_factory_reset() -> [u8; 9] {
    let addr = Register::FactoryReset.address_bytes();
    [
        0x7E,
        0x00,
        0x08,
        0x01,
        addr[0],
        addr[1],
        0x55,
        CRC_NO_CHECKSUM[0],
        CRC_NO_CHECKSUM[1],
    ]
}

/// Build a trigger-scan command frame (9 bytes).
///
/// Equivalent to `build_set_setting(Register::ScanEnable, 0x01)`.
pub fn build_trigger_scan() -> [u8; 9] {
    build_set_setting(Register::ScanEnable.address_bytes(), 0x01)
}

/// Parsed GM65 response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Gm65Response {
    /// Successful response carrying a register value byte.
    SuccessWithValue(u8),
    /// Successful response with no value (set/save operations).
    Success,
    /// Invalid or unrecognized response frame.
    Invalid,
}

/// Whether `data` is a whole response frame: [`RESPONSE_LEN`] bytes, the
/// [`RESPONSE_PREFIX`] at bytes 0-3 and the [`RESPONSE_SUFFIX`] at bytes 5-6.
fn is_response_frame(data: &[u8]) -> bool {
    data.len() == RESPONSE_LEN && data[..4] == RESPONSE_PREFIX && data[5..] == RESPONSE_SUFFIX
}

impl Gm65Response {
    /// Parse a 7-byte response frame.
    ///
    /// Returns `SuccessWithValue(v)` for a frame of exactly 7 bytes whose
    /// bytes 0-3 are the prefix `02 00 00 01` and whose bytes 5-6 are the
    /// suffix `33 31`; `v` is byte 4. Returns `Invalid` for anything else:
    /// a wrong length, a wrong prefix, or a suffix that is missing or
    /// corrupted.
    pub fn parse(data: &[u8]) -> Self {
        if !is_response_frame(data) {
            return Gm65Response::Invalid;
        }
        Gm65Response::SuccessWithValue(data[4])
    }

    /// Parse a get-setting response. Alias for [`Self::parse()`].
    pub fn parse_get_response(data: &[u8]) -> Self {
        Self::parse(data)
    }

    /// Parse a set-setting response.
    ///
    /// Returns `Success` (no value) for a frame of exactly 7 bytes whose
    /// bytes 0-3 are the prefix `02 00 00 01` and whose bytes 5-6 are the
    /// suffix `33 31`; `Invalid` for anything else.
    /// Note: the actual driver code uses [`Self::parse()`] for all response types.
    // GM65: For `set_setting` commands, the response is the same 7-byte format (value byte may be ignored).
    pub fn parse_set_response(data: &[u8]) -> Self {
        if !is_response_frame(data) {
            return Gm65Response::Invalid;
        }
        Gm65Response::Success
    }

    /// Returns `true` if the response indicates success.
    #[must_use]
    pub fn is_success(&self) -> bool {
        !matches!(self, Gm65Response::Invalid)
    }
}

/// Heap-allocated convenience wrappers around `build_*` functions.
///
/// **Note**: These allocate `Vec<u8>` on every call. In `no_std` embedded
/// code, prefer the stack-allocated `build_*` functions directly.
pub mod commands {
    use super::*;

    /// Build a factory-reset command (heap-allocated).
    pub fn factory_reset() -> Vec<u8> {
        build_factory_reset().to_vec()
    }

    /// Build a save-settings command (heap-allocated).
    pub fn save_settings() -> Vec<u8> {
        build_save_settings().to_vec()
    }

    /// Build an enable-serial-output command (heap-allocated).
    pub fn enable_serial_output() -> Vec<u8> {
        build_set_setting(Register::SerialOutput.address_bytes(), 0xA0).to_vec()
    }

    /// Build a set-baud-rate command (heap-allocated, 2-byte value).
    pub fn set_baud_rate(rate: BaudRate) -> Vec<u8> {
        build_set_setting_2byte(Register::BaudRate.address_bytes(), [rate.value(), 0x00]).to_vec()
    }

    /// Build an enable-raw-mode command (heap-allocated).
    pub fn enable_raw_mode() -> Vec<u8> {
        build_set_setting(Register::RawMode.address_bytes(), 0x08).to_vec()
    }

    /// Build a set-QR-only command (heap-allocated).
    pub fn set_qr_only() -> Vec<u8> {
        build_set_setting(Register::QrEnable.address_bytes(), 0x01).to_vec()
    }

    /// Build a trigger-scan command (heap-allocated).
    pub fn trigger_scan() -> Vec<u8> {
        build_trigger_scan().to_vec()
    }

    /// Build a get-setting command (heap-allocated).
    pub fn get_setting(addr: [u8; 2]) -> Vec<u8> {
        build_get_setting(addr).to_vec()
    }

    /// Build a set-setting command (heap-allocated, 1-byte value).
    pub fn set_setting(addr: [u8; 2], value: u8) -> Vec<u8> {
        build_set_setting(addr, value).to_vec()
    }

    /// Build a query-version command (heap-allocated).
    pub fn query_version() -> Vec<u8> {
        build_get_setting(Register::Version.address_bytes()).to_vec()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn find_baud_roundtrip() {
        let frame = build_find_baud();
        assert_eq!(
            frame,
            [0x7E, 0x00, 0x07, 0x01, 0x00, 0x2A, 0x02, 0xD8, 0x0F]
        );
        // manual table: 9600 -> 02 00 00 02 39 01 SS SS
        assert_eq!(
            parse_find_baud_response(&[0x02, 0x00, 0x00, 0x02, 0x39, 0x01, 0x00, 0x00]),
            Some(0x0139)
        );
        assert_eq!(
            parse_find_baud_response(&[0x02, 0x00, 0x00, 0x02, 0x1A, 0x00, 0x00, 0x00]),
            Some(0x001A)
        );
        assert_eq!(
            parse_find_baud_response(&[0x02, 0x00, 0x00, 0x01, 0x39, 0x01, 0x00, 0x00]),
            None
        );
        assert_eq!(parse_find_baud_response(&[0x02]), None);
    }

    #[test]
    fn find_baud_zone_codes_pin_every_rate() {
        // Manual Appendix A/B zone-bit table (query-baud-rate replies).
        assert_eq!(
            BaudRate::from_find_baud_code(0x0139),
            Some(BaudRate::Bps9600)
        );
        assert_eq!(
            BaudRate::from_find_baud_code(0x009C),
            Some(BaudRate::Bps19200)
        );
        assert_eq!(
            BaudRate::from_find_baud_code(0x004E),
            Some(BaudRate::Bps38400)
        );
        assert_eq!(
            BaudRate::from_find_baud_code(0x0034),
            Some(BaudRate::Bps57600)
        );
        assert_eq!(
            BaudRate::from_find_baud_code(0x001A),
            Some(BaudRate::Bps115200)
        );
        // Rates the enum does not carry, and garbage.
        assert_eq!(BaudRate::from_find_baud_code(0x09C4), None); // 1200
        assert_eq!(BaudRate::from_find_baud_code(0x0271), None); // 4800
        assert_eq!(BaudRate::from_find_baud_code(0x00D0), None); // 14400
        assert_eq!(BaudRate::from_find_baud_code(0x0000), None);
        assert_eq!(BaudRate::from_find_baud_code(0xFFFF), None);
        // Zone codes are NOT the set-register values (#107): 9600 must
        // not map via `value()`.
        assert_ne!(BaudRate::Bps9600.value() as u16, 0x0139);
    }

    use super::*;

    #[test]
    fn test_get_setting_serial_addr() {
        let cmd = build_get_setting(Register::SerialOutput.address_bytes());
        assert_eq!(&cmd[..2], &[0x7E, 0x00]);
        assert_eq!(cmd[2], 0x07);
        assert_eq!(cmd[4], 0x00);
        assert_eq!(cmd[5], 0x0D);
        assert_eq!(&cmd[7..], &[0xAB, 0xCD]);
    }

    #[test]
    fn test_set_setting_baud_115200() {
        let cmd = build_set_setting_2byte(Register::BaudRate.address_bytes(), [0x1A, 0x00]);
        assert_eq!(&cmd[..2], &[0x7E, 0x00]);
        assert_eq!(cmd[2], 0x08);
        assert_eq!(cmd[3], 0x02);
        assert_eq!(&cmd[8..], &[0xAB, 0xCD]);
    }

    #[test]
    fn test_save_settings() {
        let cmd = build_save_settings();
        assert_eq!(&cmd[..2], &[0x7E, 0x00]);
        assert_eq!(cmd[2], 0x09);
        assert_eq!(&cmd[7..], &[0xDE, 0xC8]);
    }

    #[test]
    fn test_parse_success_response() {
        let resp = [0x02, 0x00, 0x00, 0x01, 0x87, 0x33, 0x31];
        let parsed = Gm65Response::parse_get_response(&resp);
        assert!(parsed.is_success());
        assert_eq!(parsed, Gm65Response::SuccessWithValue(0x87));
    }

    #[test]
    fn test_parse_invalid_response_wrong_len() {
        let resp = [0x02, 0x00, 0x00, 0x01];
        let parsed = Gm65Response::parse_get_response(&resp);
        assert_eq!(parsed, Gm65Response::Invalid);
    }

    /// A response frame around `value`: the prefix, the value, the suffix.
    fn response(value: u8, suffix: [u8; 2]) -> [u8; 7] {
        [0x02, 0x00, 0x00, 0x01, value, suffix[0], suffix[1]]
    }

    /// What byte 4 can be: what a read returns, what a write is
    /// acknowledged with, and a byte that is no setting of this crate (an
    /// error value). The parser has no table of values, so byte 4 rides
    /// along as it is; the suffix is what decides.
    const RESPONSE_VALUES: [(&str, u8); 3] = [
        ("a read's value", 0x87),
        ("a write's acknowledgement", 0x00),
        ("an error value", 0xFF),
    ];

    /// The suffix with one byte changed, swapped, or missing.
    const DAMAGED_SUFFIXES: [(&str, [u8; 2]); 5] = [
        ("first byte changed", [0x32, 0x31]),
        ("second byte changed", [0x33, 0x30]),
        ("swapped", [0x31, 0x33]),
        ("missing", [0x00, 0x00]),
        ("missing, line noise in its place", [0x7E, 0xAB]),
    ];

    #[test]
    fn test_parse_response_with_the_suffix() {
        for (what, value) in RESPONSE_VALUES {
            let resp = response(value, RESPONSE_SUFFIX);
            assert_eq!(
                Gm65Response::parse(&resp),
                Gm65Response::SuccessWithValue(value),
                "{what}"
            );
            assert_eq!(
                Gm65Response::parse_get_response(&resp),
                Gm65Response::SuccessWithValue(value),
                "{what}"
            );
            assert_eq!(
                Gm65Response::parse_set_response(&resp),
                Gm65Response::Success,
                "{what}"
            );
        }
    }

    #[test]
    fn test_parse_response_with_a_damaged_suffix_is_invalid() {
        for (what, value) in RESPONSE_VALUES {
            for (damage, suffix) in DAMAGED_SUFFIXES {
                let resp = response(value, suffix);
                assert_eq!(
                    Gm65Response::parse(&resp),
                    Gm65Response::Invalid,
                    "{what}, suffix {damage}"
                );
                assert_eq!(
                    Gm65Response::parse_get_response(&resp),
                    Gm65Response::Invalid,
                    "{what}, suffix {damage}"
                );
                assert_eq!(
                    Gm65Response::parse_set_response(&resp),
                    Gm65Response::Invalid,
                    "{what}, suffix {damage}"
                );
            }
        }
    }

    #[test]
    fn test_parse_response_cut_before_its_suffix_is_invalid() {
        // The frame stops before the suffix is whole.
        for (what, value) in RESPONSE_VALUES {
            let resp = response(value, RESPONSE_SUFFIX);
            for len in [0, 4, 5, 6] {
                assert_eq!(
                    Gm65Response::parse(&resp[..len]),
                    Gm65Response::Invalid,
                    "{what}, {len} bytes"
                );
            }
        }
    }

    #[test]
    fn test_parse_every_value_needs_the_suffix() {
        // Byte 4 is never looked at for the decision: all 256 of them are
        // good with the suffix and refused without it.
        for value in 0..=255u8 {
            assert_eq!(
                Gm65Response::parse(&response(value, RESPONSE_SUFFIX)),
                Gm65Response::SuccessWithValue(value)
            );
            assert_eq!(
                Gm65Response::parse(&response(value, [0x00, 0x00])),
                Gm65Response::Invalid
            );
        }
    }

    #[test]
    fn test_parse_leaves_the_find_baud_echo_to_its_own_parser() {
        // The find-baud echo is the other shape the protocol document
        // gives, `02 00 00 02 <code_lo> <code_hi> ..`: not a response
        // frame, even where its last two bytes happen to be `33 31`, and
        // still read by `parse_find_baud_response`.
        let echo = [0x02, 0x00, 0x00, 0x02, 0x39, 0x01, 0x33, 0x31];
        assert_eq!(Gm65Response::parse(&echo), Gm65Response::Invalid);
        assert_eq!(parse_find_baud_response(&echo), Some(0x0139));
    }

    #[test]
    fn test_register_addresses_match_specter_diy() {
        assert_eq!(Register::SerialOutput.address_bytes(), [0x00, 0x0D]);
        assert_eq!(Register::BaudRate.address_bytes(), [0x00, 0x2A]);
        assert_eq!(Register::RawMode.address_bytes(), [0x00, 0xBC]);
        assert_eq!(Register::FactoryReset.address_bytes(), [0x00, 0xD9]);
        assert_eq!(Register::Version.address_bytes(), [0x00, 0xE2]);
        assert_eq!(Register::ScanInterval.address_bytes(), [0x00, 0x05]);
        assert_eq!(Register::SameBarcodeDelay.address_bytes(), [0x00, 0x13]);
        assert_eq!(Register::BarType.address_bytes(), [0x00, 0x2C]);
        assert_eq!(Register::QrEnable.address_bytes(), [0x00, 0x3F]);
    }

    #[test]
    fn test_register_addresses_all() {
        assert_eq!(Register::Settings.address_bytes(), [0x00, 0x00]);
        assert_eq!(Register::ScanEnable.address_bytes(), [0x00, 0x02]);
        assert_eq!(Register::Timeout.address_bytes(), [0x00, 0x06]);
        assert_eq!(Register::ScanInterval.address_bytes(), [0x00, 0x05]);
        assert_eq!(Register::SameBarcodeDelay.address_bytes(), [0x00, 0x13]);
        assert_eq!(Register::SerialOutput.address_bytes(), [0x00, 0x0D]);
        assert_eq!(Register::BaudRate.address_bytes(), [0x00, 0x2A]);
        assert_eq!(Register::BarType.address_bytes(), [0x00, 0x2C]);
        assert_eq!(Register::QrEnable.address_bytes(), [0x00, 0x3F]);
        assert_eq!(Register::RawMode.address_bytes(), [0x00, 0xBC]);
        assert_eq!(Register::FactoryReset.address_bytes(), [0x00, 0xD9]);
        assert_eq!(Register::Version.address_bytes(), [0x00, 0xE2]);
    }

    #[test]
    fn test_build_set_setting() {
        let cmd = build_set_setting(Register::Settings.address_bytes(), 0x81);
        assert_eq!(&cmd[..2], &[0x7E, 0x00]);
        assert_eq!(cmd[2], 0x08);
        assert_eq!(cmd[3], 0x01);
        assert_eq!(cmd[6], 0x81);
        assert_eq!(&cmd[7..], &[0xAB, 0xCD]);
    }

    #[test]
    fn test_build_factory_reset() {
        let cmd = build_factory_reset();
        assert_eq!(&cmd[..2], &[0x7E, 0x00]);
        assert_eq!(cmd[2], 0x08);
        assert_eq!(cmd[4], 0x00);
        assert_eq!(cmd[5], 0xD9);
        assert_eq!(cmd[6], 0x55);
        assert_eq!(&cmd[7..], &[0xAB, 0xCD]);
    }

    #[test]
    fn test_build_trigger_scan() {
        let cmd = build_trigger_scan();
        assert_eq!(&cmd[..2], &[0x7E, 0x00]);
        assert_eq!(cmd[2], 0x08);
        assert_eq!(cmd[4..6], Register::ScanEnable.address_bytes());
        assert_eq!(cmd[6], 0x01);
        assert_eq!(&cmd[7..], &[0xAB, 0xCD]);
    }

    #[test]
    fn test_parse_set_response() {
        let resp = [0x02, 0x00, 0x00, 0x01, 0x00, 0x33, 0x31];
        let parsed = Gm65Response::parse_set_response(&resp);
        assert!(parsed.is_success());
        assert_eq!(parsed, Gm65Response::Success);
    }

    #[test]
    fn test_parse_set_response_invalid() {
        let resp = [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        let parsed = Gm65Response::parse_set_response(&resp);
        assert_eq!(parsed, Gm65Response::Invalid);
    }

    #[test]
    fn test_is_success() {
        assert!(Gm65Response::SuccessWithValue(0x87).is_success());
        assert!(Gm65Response::Success.is_success());
        assert!(!Gm65Response::Invalid.is_success());
    }

    #[test]
    fn test_baud_rate_value() {
        assert_eq!(BaudRate::Bps9600.value(), 0x00);
        assert_eq!(BaudRate::Bps19200.value(), 0x01);
        assert_eq!(BaudRate::Bps38400.value(), 0x02);
        assert_eq!(BaudRate::Bps57600.value(), 0x03);
        assert_eq!(BaudRate::Bps115200.value(), 0x1A);
    }

    #[test]
    fn test_baud_rate_as_u32() {
        assert_eq!(BaudRate::Bps9600.as_u32(), 9600);
        assert_eq!(BaudRate::Bps19200.as_u32(), 19200);
        assert_eq!(BaudRate::Bps38400.as_u32(), 38400);
        assert_eq!(BaudRate::Bps57600.as_u32(), 57600);
        assert_eq!(BaudRate::Bps115200.as_u32(), 115200);
    }

    #[test]
    fn test_commands_convenience() {
        let trigger = commands::trigger_scan();
        assert_eq!(trigger.as_slice(), &build_trigger_scan());

        let save = commands::save_settings();
        assert_eq!(save.as_slice(), &build_save_settings());

        let reset = commands::factory_reset();
        assert_eq!(reset.as_slice(), &build_factory_reset());

        let version = commands::query_version();
        assert_eq!(
            version.as_slice(),
            &build_get_setting(Register::Version.address_bytes())
        );

        let qr = commands::set_qr_only();
        assert_eq!(
            qr.as_slice(),
            &build_set_setting(Register::QrEnable.address_bytes(), 0x01)
        );

        let serial = commands::enable_serial_output();
        assert_eq!(
            serial.as_slice(),
            &build_set_setting(Register::SerialOutput.address_bytes(), 0xA0)
        );

        let baud = commands::set_baud_rate(BaudRate::Bps115200);
        assert_eq!(
            baud.as_slice(),
            &build_set_setting_2byte(Register::BaudRate.address_bytes(), [0x1A, 0x00])
        );

        let raw = commands::enable_raw_mode();
        assert_eq!(
            raw.as_slice(),
            &build_set_setting(Register::RawMode.address_bytes(), 0x08)
        );
    }
}
