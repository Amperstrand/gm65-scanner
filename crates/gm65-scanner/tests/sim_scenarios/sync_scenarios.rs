//! Scenarios through the blocking driver (`Gm65Scanner`) on the virtual
//! module. The blocking driver has no virtual time: its own polling does the
//! waiting, and everything the module sends is already on the wire.

use embedded_io_async::ErrorKind;
use gm65_scanner::sim::{BlockingHostUart, ReplyMode, VirtualGm65};
use gm65_scanner::{
    init_scanner_multi_baud_sync, Gm65Scanner, Register, ScanPolicy, ScannerDriverSync,
    ScannerError, ScannerModel, ScannerState,
};

use super::support::{success_response, too_long_code};

fn bring_up_sync(module: &VirtualGm65) -> Gm65Scanner<BlockingHostUart> {
    let (mut scanner, model) = init_scanner_multi_baud_sync(module.host_uart().blocking())
        .unwrap_or_else(|_| panic!("the module answers somewhere on the ladder"));
    assert_eq!(model, ScannerModel::Gm65);
    scanner
        .start_scanning(ScanPolicy::SilentContinuous)
        .expect("the policy applies");
    scanner
}

#[test]
fn a_module_left_at_9600_is_found_and_reads() {
    let module = VirtualGm65::at_baud(9600);
    let mut scanner = bring_up_sync(&module);
    assert_eq!(module.host_bauds(), [9600, 115200]);
    assert!(module.scan(b"found"));
    assert_eq!(scanner.try_read_scan(), Some(b"found".to_vec()));
}

#[test]
fn a_module_left_at_57600_is_found_and_reads() {
    // The rung `driver/baud.rs` tries for an M3Y. The module that answers there
    // answered the GM65 register protocol, so it is reported as a GM65: the
    // baud is not the model (`ScannerModel`).
    let module = VirtualGm65::at_baud(57600);
    let mut scanner = bring_up_sync(&module);
    assert_eq!(module.host_bauds(), [9600, 57600, 115200]);
    assert!(module.scan(b"found"));
    assert_eq!(scanner.try_read_scan(), Some(b"found".to_vec()));
}

#[test]
fn two_codes_back_to_back_are_read_in_turn() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up_sync(&module);
    assert!(module.scan(b"first"));
    assert!(module.scan(b"second"));
    assert_eq!(scanner.try_read_scan(), Some(b"first".to_vec()));
    assert_eq!(scanner.try_read_scan(), Some(b"second".to_vec()));
    // Nothing left on the wire.
    assert_eq!(scanner.try_read_scan(), None);
    assert_eq!(module.unread_bytes(), 0);
}

#[test]
fn a_corrupted_suffix_is_refused() {
    // As through the async driver: a response whose last two bytes the line
    // corrupted is not an answer, all through init.
    let module = VirtualGm65::at_baud(115200);
    module.set_reply_mode(ReplyMode::CorruptSuffix);
    let outcome = init_scanner_multi_baud_sync(module.host_uart().blocking());
    let failure = outcome
        .err()
        .expect("a corrupted suffix is not a detection");
    assert_eq!(failure.error, ScannerError::NotDetected);
    let mut scanner = failure.scanner;
    // Not a scanner that was brought up: nothing it needs init for works.
    assert!(!scanner.status().initialized);
    // Nothing was written: init stopped at its first read.
    assert_eq!(module.register(Register::Timeout), 0x00);
    // The module is asked still, and nothing it answers is taken for a value.
    assert_eq!(scanner.get_setting(Register::Timeout), None);
    assert_eq!(
        scanner.start_scanning(ScanPolicy::SilentContinuous),
        Err(ScannerError::NotInitialized)
    );
    // The module heard that read: it is the answer that was refused.
    let timeout_reads = module
        .host_frames()
        .iter()
        .filter(|frame| {
            frame.command == gm65_scanner::protocol::CMD_GET_PARAM
                && frame.address == Register::Timeout as u16
        })
        .count();
    assert_eq!(timeout_reads, 1);
    // The suffix alone: whole again, the same scanner finds the same module.
    module.set_reply_mode(ReplyMode::Honest);
    assert_eq!(scanner.init(), Ok(ScannerModel::Gm65));
    assert_eq!(scanner.get_setting(Register::Timeout), Some(0x14));
    assert_eq!(module.host_bauds(), [9600, 57600, 115200]);
}

#[test]
fn a_code_that_comes_in_two_pieces_is_read_once_whole() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up_sync(&module);
    assert!(module.scan_raw(b"urn:bitcoin:"));
    // Not complete yet: nothing to read.
    assert_eq!(scanner.try_read_scan(), None);
    assert!(module.scan_raw(b"1abc:def\r\n"));
    assert_eq!(
        scanner.try_read_scan(),
        Some(b"urn:bitcoin:1abc:def".to_vec())
    );
}

#[test]
fn a_code_longer_than_the_buffer_is_let_go_of_and_counted() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up_sync(&module);
    assert!(module.scan(&too_long_code()));
    assert_eq!(scanner.try_read_scan(), None);
    assert_eq!(scanner.overflows(), 1);
    assert_eq!(
        scanner.state(),
        ScannerState::Error(ScannerError::BufferOverflow)
    );
    // The rest of that code is still on the wire; the reader lets it go.
    assert_eq!(scanner.try_read_scan(), None);
    assert_eq!(scanner.state(), ScannerState::Ready);
    assert!(module.scan(b"second"));
    assert_eq!(scanner.try_read_scan(), Some(b"second".to_vec()));
    assert_eq!(scanner.overflows(), 1);
}

#[test]
fn a_uart_error_ends_the_read_and_the_next_code_still_reads() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up_sync(&module);
    module.inject_read_error(ErrorKind::Other);
    assert_eq!(scanner.read_scan(), None);
    assert_eq!(
        scanner.state(),
        ScannerState::Error(ScannerError::UartError)
    );
    assert!(module.scan(b"next"));
    assert_eq!(scanner.try_read_scan(), Some(b"next".to_vec()));
}

#[test]
fn stale_response_bytes_before_a_code_are_stripped_by_read_scan() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up_sync(&module);
    module.leak_before_next_code(&success_response(0x01));
    assert!(module.scan(b"clean"));
    assert_eq!(scanner.read_scan(), Some(b"clean".to_vec()));
}

#[test]
fn try_read_scan_strips_stale_response_bytes_too() {
    // The blocking driver has two read paths, and a host that polls reads the
    // wire `read_scan` reads: the leak the crate documents (scanner_core.rs
    // `strip_leaked_responses`) reaches the host through neither.
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up_sync(&module);
    module.leak_before_next_code(&success_response(0x01));
    module.leak_before_next_code(&success_response(0x01));
    assert!(module.scan(b"clean"));
    assert_eq!(scanner.try_read_scan(), Some(b"clean".to_vec()));
}

#[test]
fn a_response_inside_a_code_is_not_stripped_by_either_read_path() {
    // The strip is at the head of a code only. A register response that comes
    // after the code's first byte cannot be told from payload bytes, and both
    // read paths return the code with it inside.
    for poll in [true, false] {
        let module = VirtualGm65::at_baud(115200);
        let mut scanner = bring_up_sync(&module);
        assert!(module.scan_raw(b"clean"));
        assert!(module.inject_noise(&success_response(0x01)));
        assert!(module.inject_noise(b"\r\n"));
        let read = if poll {
            scanner.try_read_scan()
        } else {
            scanner.read_scan()
        };
        assert_eq!(
            read,
            Some([b"clean".to_vec(), success_response(0x01)].concat())
        );
    }
}

#[test]
fn noise_bytes_between_codes_are_read_as_the_start_of_the_next_code() {
    // As through the async driver: the module sends a code as bare payload up
    // to an end of line, with nothing to mark where the code starts
    // (`docs/GM65-PROTOCOL-FINDINGS.md`, "Scan Data Format"), so the reader
    // cannot tell noise from the first bytes of a code; framing recovers at EOL.
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up_sync(&module);
    assert!(module.scan(b"first"));
    assert!(module.inject_noise(&[0x00, 0xFF]));
    assert!(module.scan(b"second"));
    assert!(module.scan(b"third"));
    assert_eq!(scanner.try_read_scan(), Some(b"first".to_vec()));
    let mut expected = vec![0x00, 0xFF];
    expected.extend_from_slice(b"second");
    assert_eq!(scanner.try_read_scan(), Some(expected));
    assert_eq!(scanner.try_read_scan(), Some(b"third".to_vec()));
}
