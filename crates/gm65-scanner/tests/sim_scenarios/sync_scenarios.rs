//! Scenarios through the blocking driver (`Gm65Scanner`) on the virtual
//! module. The blocking driver has no virtual time: its own polling does the
//! waiting, and everything the module sends is already on the wire.

use embedded_io_async::ErrorKind;
use gm65_scanner::sim::{BlockingHostUart, VirtualGm65};
use gm65_scanner::{
    init_scanner_multi_baud_sync, Gm65Scanner, ScanPolicy, ScannerDriverSync, ScannerError,
    ScannerModel, ScannerState,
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
#[ignore = "defect: sync try_read_scan returns the code without the cleanup \
            the other read paths apply. scanner_core.rs documents that both \
            drivers strip a leaked register response in their read paths; \
            the blocking driver's read_scan does, its try_read_scan does not."]
fn try_read_scan_strips_stale_response_bytes_too() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up_sync(&module);
    module.leak_before_next_code(&success_response(0x01));
    assert!(module.scan(b"clean"));
    assert_eq!(scanner.try_read_scan(), Some(b"clean".to_vec()));
}

#[test]
fn try_read_scan_returns_the_stale_response_bytes_in_front_of_the_code() {
    // Pins what the crate does today; the test above says what it should do.
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up_sync(&module);
    module.leak_before_next_code(&success_response(0x01));
    assert!(module.scan(b"clean"));
    assert_eq!(
        scanner.try_read_scan(),
        Some([success_response(0x01), b"clean".to_vec()].concat())
    );
}
