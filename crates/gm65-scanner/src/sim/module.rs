//! The module end: a model of a GM65 that reads the host's command frames
//! and answers them.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use embassy_time::Duration;
use embedded_io_async::ErrorKind;

use crate::protocol::{
    Register, CMD_GET_PARAM, CMD_SAVE, CMD_SET_PARAM, CRC_NO_CHECKSUM, HEADER, RESPONSE_PREFIX,
    SAVE_SENTINEL,
};
use crate::settings::{ReadMode, ScannerSettings};

use super::clock::VirtualClock;
use super::link::{HostUart, Wire};

/// The last two bytes of the find-baud frame (`protocol::build_find_baud`).
const FIND_BAUD_SUFFIX: [u8; 2] = [0xD8, 0x0F];
/// The last two bytes of every register response.
const RESPONSE_SUFFIX: [u8; 2] = [0x33, 0x31];
/// The value that factory-resets at the function register.
const FACTORY_RESET: u8 = 0x55;
/// The baud the module comes back at after a factory reset.
pub(crate) const FACTORY_BAUD: u32 = 9600;
/// The baud hosts run at, and the rate the baud ladder ends on.
pub(crate) const OPERATING_BAUD: u32 = 115200;
/// The firmware version the module reports unless told otherwise.
const FACTORY_VERSION: u8 = 0x87;

/// Registers of a module as it leaves the factory, and as it comes back
/// after a factory reset.
///
/// SETTINGS 0xD1 is the default the crate README describes: always on,
/// buzzer, aim while reading, light off, command mode. Scan interval 0x01
/// and same-barcode delay 0x85 are the values `settings.rs` carries.
/// SerialOutput 0xA0 and BarType 0xFF are modelling choices: the crate's
/// init sequence leaves the first alone and writes the second. None of these
/// is a bench reading.
const FACTORY_REGISTERS: [(Register, u8); 9] = [
    (Register::Settings, 0xD1),
    (Register::ScanEnable, 0x00),
    (Register::Timeout, 0x00),
    (Register::ScanInterval, 0x01),
    (Register::SameBarcodeDelay, 0x85),
    (Register::SerialOutput, 0xA0),
    (Register::BarType, 0xFF),
    (Register::QrEnable, 0x01),
    (Register::RawMode, 0x00),
];

/// The byte a host writes to `Register::BaudRate` for a baud.
fn baud_code(baud: u32) -> Option<u8> {
    match baud {
        9600 => Some(0x00),
        19200 => Some(0x01),
        38400 => Some(0x02),
        57600 => Some(0x03),
        115200 => Some(0x1A),
        _ => None,
    }
}

/// The baud a byte written to `Register::BaudRate` asks for.
fn baud_of_code(code: u8) -> Option<u32> {
    match code {
        0x00 => Some(9600),
        0x01 => Some(19200),
        0x02 => Some(38400),
        0x03 => Some(57600),
        0x1A => Some(115200),
        _ => None,
    }
}

/// What the find-baud echo says for a baud: the zone-bit codes listed on
/// `protocol::BaudRate::from_find_baud_code`.
fn zone_code(baud: u32) -> u16 {
    match baud {
        1200 => 0x09C4,
        4800 => 0x0271,
        9600 => 0x0139,
        14400 => 0x00D0,
        19200 => 0x009C,
        38400 => 0x004E,
        57600 => 0x0034,
        115200 => 0x001A,
        _ => 0x0000,
    }
}

/// The module's answer to a register command: prefix, value, suffix.
fn response(value: u8) -> Vec<u8> {
    [
        RESPONSE_PREFIX[0],
        RESPONSE_PREFIX[1],
        RESPONSE_PREFIX[2],
        RESPONSE_PREFIX[3],
        value,
        RESPONSE_SUFFIX[0],
        RESPONSE_SUFFIX[1],
    ]
    .to_vec()
}

fn is_only(bytes: &[u8], byte: u8) -> bool {
    bytes.len() == 1 && bytes[0] == byte
}

/// How the module answers a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReplyMode {
    /// Response frames as the protocol defines them.
    #[default]
    Honest,
    /// As many bytes as an answer would have, none of them a response frame:
    /// a module that hears the host and answers nonsense.
    Garbage,
    /// Response frames whose last two bytes are wrong.
    CorruptSuffix,
}

/// A command frame the module read, as it read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFrame {
    /// `protocol::CMD_GET_PARAM`, `protocol::CMD_SET_PARAM` or `protocol::CMD_SAVE`.
    pub command: u8,
    /// The register the command is about; 0 for a save.
    pub address: u16,
    /// For a set: the bytes written. For a get: how many bytes were asked for.
    pub value: Vec<u8>,
}

/// The module end of the wire.
#[derive(Debug)]
pub(crate) struct Module {
    /// `false`: nothing is on the wire, at any baud.
    pub(crate) present: bool,
    /// The rate the module speaks.
    pub(crate) baud: u32,
    version: u8,
    /// Register values in effect now.
    live: BTreeMap<u16, u8>,
    /// Register values the last save committed.
    saved: BTreeMap<u16, u8>,
    /// The frame being read.
    frame: Vec<u8>,
    pub(crate) reply_mode: ReplyMode,
    pub(crate) command_trigger_scans: bool,
    pub(crate) persist_bar_type: bool,
    /// Stale bytes to send before the next code
    /// (see `VirtualGm65::leak_before_next_code`).
    pub(crate) leak: Vec<u8>,
    /// Every frame the module accepted, in order.
    pub(crate) host_frames: Vec<HostFrame>,
    pub(crate) rejected_frames: u32,
    pub(crate) missed_scans: u32,
    noise: u32,
}

impl Module {
    /// A module with its factory registers, speaking `baud`.
    fn factory(present: bool, baud: u32) -> Self {
        Self {
            present,
            baud,
            version: FACTORY_VERSION,
            live: Self::factory_registers(),
            saved: Self::factory_registers(),
            frame: Vec::new(),
            reply_mode: ReplyMode::Honest,
            command_trigger_scans: false,
            persist_bar_type: false,
            leak: Vec::new(),
            host_frames: Vec::new(),
            rejected_frames: 0,
            missed_scans: 0,
            noise: 0x2545_F491,
        }
    }

    fn factory_registers() -> BTreeMap<u16, u8> {
        FACTORY_REGISTERS
            .iter()
            .map(|&(register, value)| (register as u16, value))
            .collect()
    }

    fn read_at(&self, address: u16) -> u8 {
        if address == Register::Version as u16 {
            self.version
        } else if address == Register::BaudRate as u16 {
            baud_code(self.baud).unwrap_or(0x00)
        } else {
            self.live.get(&address).copied().unwrap_or(0x00)
        }
    }

    /// A register value now.
    pub(crate) fn read(&self, register: Register) -> u8 {
        self.read_at(register as u16)
    }

    /// Whether the decode engine runs: a code presented now is decoded
    /// and sent.
    pub(crate) fn engine_on(&self) -> bool {
        let mode = ScannerSettings::from_bits(self.read(Register::Settings)).read_mode;
        let mode_scans = match mode {
            ReadMode::Manual => false,
            ReadMode::Command => self.command_trigger_scans,
            ReadMode::Continuous | ReadMode::Induction => true,
        };
        mode_scans && self.read(Register::ScanEnable) == 0x01
    }

    /// Drop the frame being read, as the module does when its line changes.
    pub(crate) fn forget_frame(&mut self) {
        self.frame.clear();
    }

    /// Take one byte off the wire; append the module's answer to `reply`.
    pub(crate) fn hear(&mut self, byte: u8, reply: &mut Vec<u8>) {
        // A byte outside a frame is line noise.
        if self.frame.is_empty() && byte != HEADER[0] {
            return;
        }
        self.frame.push(byte);
        if self.frame.len() == 2 && byte != HEADER[1] {
            // Not a frame start after all.
            self.frame.clear();
            if byte == HEADER[0] {
                self.frame.push(byte);
            }
            return;
        }
        if self.frame.len() < 4 {
            return;
        }
        // [7E 00] [command] [value length] [address, 2 bytes] [value] [suffix, 2 bytes]
        let total = 8 + self.frame[3] as usize;
        if self.frame.len() < total {
            return;
        }
        let frame = std::mem::take(&mut self.frame);
        if let Some(answer) = self.accept(&frame) {
            reply.extend_from_slice(&self.apply_fault(answer));
        }
    }

    /// Read one whole frame; `None` when the module ignores it.
    fn accept(&mut self, frame: &[u8]) -> Option<Vec<u8>> {
        let command = frame[2];
        let address = u16::from_be_bytes([frame[4], frame[5]]);
        let value = &frame[6..frame.len() - 2];
        // Every frame the crate builds carries at least one value byte.
        if value.is_empty() || !known_suffix(frame, command, address, value) {
            self.rejected_frames += 1;
            return None;
        }
        let answer = match command {
            CMD_GET_PARAM => self.on_get(address, value),
            CMD_SET_PARAM => {
                self.on_set(address, value);
                response(value[0])
            }
            CMD_SAVE => {
                self.saved = self.live.clone();
                response(0x00)
            }
            _ => {
                self.rejected_frames += 1;
                return None;
            }
        };
        self.host_frames.push(HostFrame {
            command,
            address,
            value: value.to_vec(),
        });
        Some(answer)
    }

    fn on_get(&self, address: u16, value: &[u8]) -> Vec<u8> {
        // The find-baud frame asks for two bytes and is answered with an
        // eight-byte echo naming the module's baud.
        if address == Register::BaudRate as u16 && is_only(value, 0x02) {
            let zone = zone_code(self.baud);
            return [
                0x02,
                0x00,
                0x00,
                0x02,
                zone as u8,
                (zone >> 8) as u8,
                0x00,
                0x00,
            ]
            .to_vec();
        }
        response(self.read_at(address))
    }

    fn on_set(&mut self, address: u16, value: &[u8]) {
        let first = value[0];
        if address == Register::BaudRate as u16 {
            // The answer to this write goes out first; the module switches at once.
            if let Some(baud) = baud_of_code(first) {
                self.baud = baud;
            }
        } else if address == Register::FactoryReset as u16 {
            if first == FACTORY_RESET {
                self.live = Self::factory_registers();
                self.saved = Self::factory_registers();
                self.baud = FACTORY_BAUD;
            }
            // Mild sleep (0xA0) and deep sleep (0xA5) change no register here.
        } else if address == Register::Version as u16 {
            // Read-only: acknowledged, not stored.
        } else if address == Register::BarType as u16 && !self.persist_bar_type {
            // Acknowledged, not stored: the firmware 0.87 quirk on `Register::BarType`.
        } else {
            self.live.insert(address, first);
        }
    }

    /// Put the reply fault in force on a finished answer.
    fn apply_fault(&mut self, mut answer: Vec<u8>) -> Vec<u8> {
        match self.reply_mode {
            ReplyMode::Honest => {}
            ReplyMode::Garbage => {
                for (position, byte) in answer.iter_mut().enumerate() {
                    *byte = if position == 0 {
                        HEADER[0]
                    } else {
                        self.noise_byte()
                    };
                }
            }
            ReplyMode::CorruptSuffix => {
                let n = answer.len();
                answer[n - 2..].fill(0x00);
            }
        }
        answer
    }

    fn noise_byte(&mut self) -> u8 {
        self.noise = self
            .noise
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        (self.noise >> 16) as u8
    }
}

/// The suffix each kind of frame ends with: `AB CD` for a get or a set,
/// `DE C8` for a save, `D8 0F` for the find-baud frame.
fn known_suffix(frame: &[u8], command: u8, address: u16, value: &[u8]) -> bool {
    let suffix = [frame[frame.len() - 2], frame[frame.len() - 1]];
    let find_baud =
        command == CMD_GET_PARAM && address == Register::BaudRate as u16 && is_only(value, 0x02);
    if find_baud {
        return suffix == FIND_BAUD_SUFFIX;
    }
    if command == CMD_SAVE {
        return suffix == SAVE_SENTINEL;
    }
    suffix == CRC_NO_CHECKSUM
}

/// A virtual GM65 module: the far end of the wire that [`HostUart`] is the
/// near end of.
///
/// Cloning the value gives another handle on the same module, so a test can
/// hand the [`HostUart`] to a driver and keep acting on, and looking at, the
/// module.
///
/// # What it models
///
/// - **Command frames**, byte by byte: `[7E 00] [command] [value length]
///   [address, 2 bytes] [value] [suffix, 2 bytes]`. A frame is answered as
///   soon as its last byte is in. Bytes outside a frame are ignored. A frame
///   with another suffix is ignored and counted
///   ([`rejected_frames`](Self::rejected_frames)).
/// - **Answers**: a get answers `02 00 00 01 <value> 33 31`; a set or a save
///   answers the same, with the value written (0 for a save). The find-baud
///   frame (`protocol::build_find_baud`) answers the eight-byte echo the
///   manual describes.
/// - **Registers**: factory values that a set changes, a save commits and a
///   factory reset (0x55 at `Register::FactoryReset`) restores, together
///   with the factory baud. Writing `Register::BarType` is acknowledged but
///   not stored, the firmware 0.87 quirk described on `Register::BarType`,
///   unless [`set_bar_type_persisted`](Self::set_bar_type_persisted) says
///   otherwise. The version register answers
///   [`set_version`](Self::set_version)'s value, 0x87 by default.
/// - **Baud**: the module speaks one rate ([`baud`](Self::baud)). A host at
///   another rate is not heard, and does not hear it: its bytes are counted
///   in [`unheard_bytes`](Self::unheard_bytes), and codes decoded while it
///   listens elsewhere in [`lost_codes`](Self::lost_codes). Writing
///   `Register::BaudRate` changes the rate at once; the answer to that write
///   still reaches the host, whatever rate it listens at.
/// - **The decode engine**: [`scan`](Self::scan) sends only while
///   [`engine_on`](Self::engine_on): ScanEnable is 1, and the read mode is
///   continuous or induction. In command mode the module acknowledges
///   ScanEnable writes and does not scan, unless
///   [`set_command_trigger_scans`](Self::set_command_trigger_scans) says
///   this unit's firmware does. In manual mode it never scans. A code can be
///   asked for later, on the virtual clock
///   ([`scan_after`](Self::scan_after)) or, for the blocking driver, after
///   so many of its empty polls
///   ([`scan_after_empty_polls`](Self::scan_after_empty_polls)).
/// - **Faults**: garbage or corrupted answers
///   ([`set_reply_mode`](Self::set_reply_mode)), a UART read error
///   ([`inject_read_error`](Self::inject_read_error)), stale bytes on the
///   line ([`leak_before_next_code`](Self::leak_before_next_code),
///   [`inject_noise`](Self::inject_noise)), and a module that is absent or
///   goes away ([`absent`](Self::absent), [`set_present`](Self::set_present)).
///
/// # What it does not model
///
/// - The module's own timing: answers and codes arrive at once, with no gaps
///   between bytes or frames.
/// - What a factory reset does to the line: registers and baud change at
///   once, and the module is silent for no time at all.
/// - Baud auto-detection, the buzzer, the LEDs, the always-on bit.
/// - The M3Y ASCII command protocol (`5A 00 ... A5`): only the GM65 binary
///   register protocol (`7E 00 ... AB CD`) is modelled, matching the crate's
///   drivers.
///
/// # Example
///
/// ```rust
/// use gm65_scanner::sim::{self, VirtualGm65};
/// use gm65_scanner::{init_scanner_multi_baud, ScanPolicy, ScannerDriver};
///
/// // A module left at its factory baud: the host finds it with the baud ladder.
/// let module = VirtualGm65::at_baud(9600);
/// let (mut scanner, _model) =
///     sim::run(init_scanner_multi_baud(module.host_uart())).expect("the module answers");
/// sim::run(scanner.start_scanning(ScanPolicy::SilentContinuous)).unwrap();
///
/// module.scan(b"https://example.com/r/abc");
/// assert_eq!(
///     sim::run(scanner.read_scan()),
///     Some(b"https://example.com/r/abc".to_vec())
/// );
///
/// // The module end saw the host try the ladder, in order.
/// assert_eq!(module.host_bauds(), [9600, 115200]);
/// ```
#[derive(Debug, Clone)]
pub struct VirtualGm65(Rc<RefCell<Wire>>);

impl VirtualGm65 {
    /// A module that is on the wire and speaks `baud`, with its factory
    /// registers.
    pub fn at_baud(baud: u32) -> Self {
        Self::from_module(Module::factory(true, baud))
    }

    /// Nothing on the wire: no baud answers, and no byte ever arrives.
    pub fn absent() -> Self {
        Self::from_module(Module::factory(false, FACTORY_BAUD))
    }

    fn from_module(module: Module) -> Self {
        Self(Rc::new(RefCell::new(Wire::new(module))))
    }

    /// The host end of the wire to this module, for the async driver.
    pub fn host_uart(&self) -> HostUart {
        HostUart::new(Rc::clone(&self.0))
    }

    /// Put the module on the wire, or take it off. Off the wire it answers
    /// no baud, and a code presented to it is lost ([`lost_codes`](Self::lost_codes)).
    pub fn set_present(&self, present: bool) -> &Self {
        self.0.borrow_mut().module.present = present;
        self
    }

    /// The baud the host runs at before its first `set_baud`: 115200 unless
    /// changed.
    pub fn set_host_baud(&self, baud: u32) -> &Self {
        self.0.borrow_mut().host_baud = baud;
        self
    }

    /// What the module answers at the version register.
    pub fn set_version(&self, version: u8) -> &Self {
        self.0.borrow_mut().module.version = version;
        self
    }

    /// A register value in effect now. A factory reset returns it to the
    /// factory value.
    pub fn set_register(&self, register: Register, value: u8) -> &Self {
        self.0
            .borrow_mut()
            .module
            .live
            .insert(register as u16, value);
        self
    }

    /// How the module answers commands.
    pub fn set_reply_mode(&self, mode: ReplyMode) -> &Self {
        self.0.borrow_mut().module.reply_mode = mode;
        self
    }

    /// Whether a trigger makes this unit's firmware scan in command mode.
    /// Off by default: the module then acknowledges ScanEnable writes and
    /// does not scan.
    pub fn set_command_trigger_scans(&self, scans: bool) -> &Self {
        self.0.borrow_mut().module.command_trigger_scans = scans;
        self
    }

    /// Whether a `Register::BarType` write is stored. Off by default.
    pub fn set_bar_type_persisted(&self, persisted: bool) -> &Self {
        self.0.borrow_mut().module.persist_bar_type = persisted;
        self
    }

    /// The module decodes `code` now and sends it: the bytes, then CR LF.
    ///
    /// Returns `false` when the decode engine is off: the code is not
    /// decoded, and [`missed_scans`](Self::missed_scans) counts it. Returns
    /// `true` when it was sent, also when the host listens at another rate
    /// and loses it ([`lost_codes`](Self::lost_codes)).
    pub fn scan(&self, code: &[u8]) -> bool {
        self.deliver(code, true)
    }

    /// [`scan`](Self::scan) without the end of line: part of a code, which
    /// the host's reader keeps waiting on until the rest arrives.
    pub fn scan_raw(&self, bytes: &[u8]) -> bool {
        self.deliver(bytes, false)
    }

    /// [`scan`](Self::scan), once the clock has moved `delay` further. The
    /// clock moves only under [`run`](super::run) and
    /// [`VirtualClock::advance`](super::VirtualClock::advance): the blocking
    /// driver runs neither, and takes a code
    /// [after so many empty polls](Self::scan_after_empty_polls) instead.
    pub fn scan_after(&self, delay: Duration, code: &[u8]) {
        let module = self.clone();
        let code = code.to_vec();
        VirtualClock::after(delay, move || {
            module.scan(&code);
        });
    }

    /// [`scan`](Self::scan), sent by the host's `polls`-th read that finds
    /// the wire empty: a code that arrives while the blocking driver is
    /// reading, which waits by polling and has no clock. Zero or one is the
    /// next such read. Like [`scan`](Self::scan), it is sent only while
    /// [`engine_on`](Self::engine_on).
    pub fn scan_after_empty_polls(&self, polls: u32, code: &[u8]) {
        self.0.borrow_mut().late_code = Some((polls, code.to_vec()));
    }

    fn deliver(&self, bytes: &[u8], with_eol: bool) -> bool {
        self.0.borrow_mut().deliver(bytes, with_eol)
    }

    /// Stale bytes the module sends before its next code: what a module
    /// that has lost its place in its output sends in the middle of a code.
    pub fn leak_before_next_code(&self, bytes: &[u8]) {
        self.0.borrow_mut().module.leak.extend_from_slice(bytes);
    }

    /// The host's next read fails with `error`, then reads go on.
    pub fn inject_read_error(&self, error: ErrorKind) {
        self.0.borrow_mut().read_error = Some(error);
    }

    /// Bytes that appear on the line from nowhere in particular: line noise.
    /// They reach the host as they are, with no end of line after them.
    /// Because scan output on the wire is bare payload + EOL with no start
    /// delimiter, non-EOL noise injected before a code becomes the start of
    /// that code; EOL-only noise is skipped by the reader.
    /// Returns `false` when the host listens at another rate.
    pub fn inject_noise(&self, bytes: &[u8]) -> bool {
        self.0.borrow_mut().send_code(bytes)
    }

    /// The rate the module speaks.
    pub fn baud(&self) -> u32 {
        self.0.borrow().module.baud
    }

    /// The rate the host listens at.
    pub fn host_baud(&self) -> u32 {
        self.0.borrow().host_baud
    }

    /// Every baud the host asked for, in order: its walk down the baud
    /// ladder as the module saw it.
    pub fn host_bauds(&self) -> Vec<u32> {
        self.0.borrow().host_bauds.clone()
    }

    /// Every command frame the module accepted, in order.
    pub fn host_frames(&self) -> Vec<HostFrame> {
        self.0.borrow().module.host_frames.clone()
    }

    /// A register value in effect now.
    pub fn register(&self, register: Register) -> u8 {
        self.0.borrow().module.read(register)
    }

    /// A register value as the last save left it.
    pub fn saved_register(&self, register: Register) -> u8 {
        self.0
            .borrow()
            .module
            .saved
            .get(&(register as u16))
            .copied()
            .unwrap_or(0x00)
    }

    /// The SETTINGS register, decoded.
    pub fn settings(&self) -> ScannerSettings {
        ScannerSettings::from_bits(self.register(Register::Settings))
    }

    /// Whether the decode engine runs (see the type documentation).
    pub fn engine_on(&self) -> bool {
        self.0.borrow().module.engine_on()
    }

    /// Bytes on their way to the host that it has not read yet.
    pub fn unread_bytes(&self) -> usize {
        self.0.borrow().unread_bytes()
    }

    /// Codes presented while the decode engine was off.
    pub fn missed_scans(&self) -> u32 {
        self.0.borrow().module.missed_scans
    }

    /// Codes decoded while the host listened at another rate.
    pub fn lost_codes(&self) -> u32 {
        self.0.borrow().lost_codes
    }

    /// How many times the host read its UART and found nothing: what a
    /// blocking read's waiting is made of, and the clock of a code that
    /// arrives [`after so many empty polls`](Self::scan_after_empty_polls).
    pub fn empty_polls(&self) -> u64 {
        self.0.borrow().empty_polls
    }

    /// Frames read whole whose suffix the module did not know.
    pub fn rejected_frames(&self) -> u32 {
        self.0.borrow().module.rejected_frames
    }

    /// Bytes the host sent while the module could not hear them.
    pub fn unheard_bytes(&self) -> usize {
        self.0.borrow().unheard_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol;
    use embedded_io_async::Read;
    use futures_executor::block_on;

    /// Feed bytes through the module one at a time; collect its answers.
    fn exchange(module: &mut Module, bytes: &[u8]) -> Vec<u8> {
        let mut reply = Vec::new();
        for &byte in bytes {
            module.hear(byte, &mut reply);
        }
        reply
    }

    fn get(module: &mut Module, register: Register) -> Vec<u8> {
        exchange(
            module,
            &protocol::build_get_setting(register.address_bytes()),
        )
    }

    fn set(module: &mut Module, register: Register, value: u8) -> Vec<u8> {
        exchange(
            module,
            &protocol::build_set_setting(register.address_bytes(), value),
        )
    }

    fn present() -> Module {
        Module::factory(true, OPERATING_BAUD)
    }

    #[test]
    fn a_get_answers_the_register_value() {
        let mut module = present();
        assert_eq!(
            get(&mut module, Register::Settings),
            [0x02, 0x00, 0x00, 0x01, 0xD1, 0x33, 0x31]
        );
        assert_eq!(
            get(&mut module, Register::Version),
            [0x02, 0x00, 0x00, 0x01, 0x87, 0x33, 0x31]
        );
    }

    #[test]
    fn a_set_is_stored_and_acknowledged_with_its_value() {
        let mut module = present();
        assert_eq!(
            set(&mut module, Register::Settings, 0x92),
            [0x02, 0x00, 0x00, 0x01, 0x92, 0x33, 0x31]
        );
        assert_eq!(module.read(Register::Settings), 0x92);
    }

    #[test]
    fn frames_arrive_byte_by_byte_and_noise_between_them_is_ignored() {
        let mut module = present();
        let mut reply = Vec::new();
        for byte in [0x00, 0xFF, 0x7E, 0x55] {
            module.hear(byte, &mut reply);
        }
        assert!(reply.is_empty());
        for &byte in &protocol::build_get_setting(Register::SerialOutput.address_bytes()) {
            module.hear(byte, &mut reply);
        }
        assert_eq!(reply, [0x02, 0x00, 0x00, 0x01, 0xA0, 0x33, 0x31]);
        assert_eq!(module.rejected_frames, 0);
        assert_eq!(module.host_frames.len(), 1);
    }

    #[test]
    fn a_frame_with_another_suffix_is_ignored_and_counted() {
        let mut module = present();
        let mut frame = protocol::build_set_setting(Register::Settings.address_bytes(), 0x92);
        frame[8] ^= 0xFF;
        assert!(exchange(&mut module, &frame).is_empty());
        assert_eq!(module.read(Register::Settings), 0xD1);
        assert_eq!(module.rejected_frames, 1);
        assert!(module.host_frames.is_empty());
    }

    #[test]
    fn a_baud_write_moves_the_module_after_answering() {
        let mut module = present();
        let frame =
            protocol::build_set_setting_2byte(Register::BaudRate.address_bytes(), [0x00, 0x00]);
        // The answer is built before the switch: read the reply, then the baud.
        let mut reply = Vec::new();
        for &byte in &frame[..frame.len() - 1] {
            module.hear(byte, &mut reply);
        }
        assert_eq!(module.baud, OPERATING_BAUD);
        module.hear(frame[frame.len() - 1], &mut reply);
        assert_eq!(reply, [0x02, 0x00, 0x00, 0x01, 0x00, 0x33, 0x31]);
        assert_eq!(module.baud, 9600);
    }

    #[test]
    fn the_find_baud_frame_is_echoed_in_eight_bytes() {
        for (baud, zone) in [(9600u32, 0x0139u16), (57600, 0x0034), (115200, 0x001A)] {
            let mut module = Module::factory(true, baud);
            let reply = exchange(&mut module, &protocol::build_find_baud());
            assert_eq!(reply.len(), 8);
            let code = protocol::parse_find_baud_response(&reply).unwrap();
            assert_eq!(code, zone);
            assert_eq!(baud_of_code(baud_code(baud).unwrap()), Some(baud));
        }
    }

    #[test]
    fn a_save_commits_and_a_factory_reset_restores() {
        let mut module = present();
        set(&mut module, Register::Settings, 0x92);
        set(&mut module, Register::Timeout, 0x14);
        assert_eq!(
            exchange(&mut module, &protocol::build_save_settings()),
            [0x02, 0x00, 0x00, 0x01, 0x00, 0x33, 0x31]
        );
        assert_eq!(module.saved[&(Register::Settings as u16)], 0x92);
        set(&mut module, Register::Settings, 0xD1);
        set(&mut module, Register::BaudRate, 0x1A);
        set(&mut module, Register::FactoryReset, FACTORY_RESET);
        assert_eq!(module.read(Register::Settings), 0xD1);
        assert_eq!(module.read(Register::Timeout), 0x00);
        assert_eq!(module.baud, FACTORY_BAUD);
    }

    #[test]
    fn bar_type_writes_are_acknowledged_but_not_stored_unless_told() {
        let mut module = present();
        assert!(!set(&mut module, Register::BarType, 0x01).is_empty());
        assert_eq!(module.read(Register::BarType), 0xFF);
        module.persist_bar_type = true;
        set(&mut module, Register::BarType, 0x01);
        assert_eq!(module.read(Register::BarType), 0x01);
    }

    #[test]
    fn the_engine_runs_only_when_enabled() {
        let mut module = present();
        assert!(!module.engine_on());
        set(&mut module, Register::ScanEnable, 0x01);
        // Command mode: acknowledged, but no scan.
        assert!(!module.engine_on());
        module.command_trigger_scans = true;
        assert!(module.engine_on());
        module.command_trigger_scans = false;
        set(&mut module, Register::Settings, 0x92);
        assert!(module.engine_on());
        set(&mut module, Register::Settings, 0x93);
        assert!(module.engine_on());
        set(&mut module, Register::Settings, 0x90);
        assert!(!module.engine_on());
        set(&mut module, Register::Settings, 0x92);
        set(&mut module, Register::ScanEnable, 0x00);
        assert!(!module.engine_on());
    }

    #[test]
    fn garbage_answers_are_not_response_frames() {
        let mut module = present();
        module.reply_mode = ReplyMode::Garbage;
        let reply = get(&mut module, Register::Settings);
        assert_eq!(reply.len(), protocol::RESPONSE_LEN);
        assert_ne!(reply[0], protocol::RESPONSE_PREFIX[0]);
        assert_eq!(
            protocol::Gm65Response::parse(&reply),
            protocol::Gm65Response::Invalid
        );
        // The register was still read: only the answer is wrong.
        assert_eq!(module.host_frames.len(), 1);
    }

    #[test]
    fn corrupt_suffix_answers_are_refused() {
        // Pins what the crate's parser does: it checks the last two bytes
        // as well as the prefix and the length.
        let mut module = present();
        module.reply_mode = ReplyMode::CorruptSuffix;
        let reply = get(&mut module, Register::Settings);
        assert_eq!(reply, [0x02, 0x00, 0x00, 0x01, 0xD1, 0x00, 0x00]);
        assert_eq!(
            protocol::Gm65Response::parse(&reply),
            protocol::Gm65Response::Invalid
        );
        // The register was still read: only the answer is wrong.
        assert_eq!(module.host_frames.len(), 1);
    }

    #[test]
    fn a_scan_is_the_code_and_its_end_of_line() {
        let module = VirtualGm65::at_baud(OPERATING_BAUD);
        assert!(!module.scan(b"too early"));
        assert_eq!(module.missed_scans(), 1);
        assert_eq!(module.unread_bytes(), 0);
        module.set_register(Register::Settings, 0x92);
        module.set_register(Register::ScanEnable, 0x01);
        assert!(module.scan(b"abc"));
        assert_eq!(module.unread_bytes(), 5);
        let mut uart = module.host_uart();
        let mut buf = [0u8; 16];
        assert_eq!(block_on(uart.read(&mut buf)).unwrap(), 5);
        assert_eq!(&buf[..5], b"abc\r\n");
    }
}
