//! The scanner core against pseudo-random byte streams.
//!
//! What a stream may do to [`ScannerCore::handle_scan_byte`]: nothing.
//!
//! - The buffer never holds more than `buffer::MAX_SCAN_SIZE` bytes.
//! - A code that stops fitting is let go of exactly once: `BufferOverflow`
//!   is reported where its bytes stop fitting, the core is then letting go
//!   of the rest of it, and [`ScannerCore::overflows`] moved by one.
//! - A code is never reported complete empty, and never with an end of line
//!   in it.
//! - Whatever the stream leaves behind, an end of line and then a valid
//!   frame still decode.
//!
//! A valid frame here is what `scanner_core.rs` treats as one: bytes that
//! are neither CR nor LF, ended by CR. The core reports `Complete` once the
//! buffer ends with an end of line (CR, LF or CRLF, as `ScanBuffer::has_eol`
//! reads it) and holds more than that.
//!
//! Two families of stream, a seed at a time. A seed is in every failure
//! message, so a stream can be replayed by hand. The generator is xorshift32:
//! small, deterministic, and no new dependency.

use gm65_scanner::buffer::MAX_SCAN_SIZE;
use gm65_scanner::{ScanByteResult, ScannerCore, ScannerError, ScannerState};

/// Bytes per stream: four times the buffer, so a stream with no end of line
/// in it has to overflow.
const STREAM_LEN: usize = 4 * MAX_SCAN_SIZE;
/// One stream per seed, per family.
const SEEDS: u32 = 256;

#[derive(Debug, Clone, Copy)]
enum Family {
    /// Any byte, end of line included: short codes, back to back.
    AnyByte,
    /// Every byte except CR and LF: one code that never ends, until it stops fitting.
    NoEndOfLine,
}

struct XorShift(u32);

impl XorShift {
    fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }

    fn any_byte(&mut self) -> u8 {
        (self.next_u32() >> 24) as u8
    }

    fn code_byte(&mut self) -> u8 {
        // 0..=253, with LF and then CR skipped: any byte but those two.
        let mut byte = (self.next_u32() % 254) as u8;
        if byte >= b'\n' {
            byte += 1;
        }
        if byte >= b'\r' {
            byte += 1;
        }
        byte
    }
}

#[test]
fn random_streams_never_break_the_scan_buffer() {
    for family in [Family::AnyByte, Family::NoEndOfLine] {
        for seed in 1..=SEEDS {
            let mut rng = XorShift(seed);
            let mut core = ScannerCore::with_default_config();
            let mut overflows = 0u32;
            let at = |index: usize| format!("{family:?} stream, seed {seed}, byte {index}");

            for index in 0..STREAM_LEN {
                let byte = match family {
                    Family::AnyByte => rng.any_byte(),
                    Family::NoEndOfLine => rng.code_byte(),
                };
                match core.handle_scan_byte(byte) {
                    ScanByteResult::NeedMore => {}
                    ScanByteResult::Complete(code) => {
                        assert!(
                            !code.is_empty(),
                            "an empty code came back complete: {}",
                            at(index)
                        );
                        assert!(
                            !code.contains(&b'\r') && !code.contains(&b'\n'),
                            "an end of line came back inside a code: {code:?}: {}",
                            at(index)
                        );
                        assert!(code.len() <= MAX_SCAN_SIZE, "{}", at(index));
                        assert_eq!(core.state(), ScannerState::ScanComplete, "{}", at(index));
                        assert!(!core.is_discarding(), "{}", at(index));
                    }
                    ScanByteResult::BufferOverflow => {
                        overflows += 1;
                        assert!(
                            core.is_discarding(),
                            "not letting go of the rest: {}",
                            at(index)
                        );
                        assert_eq!(
                            core.state(),
                            ScannerState::Error(ScannerError::BufferOverflow),
                            "{}",
                            at(index)
                        );
                        assert!(core.buffer().is_empty(), "{}", at(index));
                    }
                }
                assert!(
                    core.buffer().len() <= MAX_SCAN_SIZE,
                    "buffer holds {} bytes: {}",
                    core.buffer().len(),
                    at(index)
                );
                assert_eq!(core.overflows(), overflows, "{}", at(index));
            }
            if matches!(family, Family::NoEndOfLine) {
                // One code four buffers long that never ends: let go of once.
                assert_eq!(overflows, 1, "seed {seed}");
                assert!(core.is_discarding(), "seed {seed}");
            }

            // Close what the stream left open (a code half read, or the rest
            // of one being let go of), then read a valid frame.
            let _ = core.handle_scan_byte(b'\r');
            let _ = core.handle_scan_byte(b'\n');
            for &byte in b"VALID-FRAME" {
                assert_eq!(
                    core.handle_scan_byte(byte),
                    ScanByteResult::NeedMore,
                    "seed {seed}"
                );
            }
            assert_eq!(
                core.handle_scan_byte(b'\r'),
                ScanByteResult::Complete(b"VALID-FRAME".to_vec()),
                "a valid frame after the stream must decode: seed {seed}"
            );
            assert!(!core.is_discarding(), "seed {seed}");
        }
    }
}

#[test]
fn the_generator_reaches_every_byte_and_skips_what_it_should() {
    let mut rng = XorShift(0x1234_5678);
    let mut seen = [false; 256];
    for _ in 0..100_000 {
        seen[rng.any_byte() as usize] = true;
    }
    assert!(seen.iter().all(|&saw| saw), "some byte never came up");
    for _ in 0..100_000 {
        let byte = rng.code_byte();
        assert_ne!(byte, b'\r');
        assert_ne!(byte, b'\n');
    }
}
