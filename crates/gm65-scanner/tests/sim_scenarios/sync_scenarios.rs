//! Scenarios through the blocking driver (`Gm65Scanner`) on the virtual
//! module. The blocking driver has no virtual time: its own polling does the
//! waiting, and everything the module sends is already on the wire.
//!
//! Every scenario of `async_scenarios` that is about the module or the
//! driver has a twin here, under the same name and with the same module
//! setup, but `find_baud_asks_the_module_its_rate`: the blocking driver has
//! no such call. Where an async scenario measures virtual time, the twin
//! asserts what the blocking driver does instead: a return, a state, or so
//! many empty polls (`VirtualGm65::empty_polls`).

use std::time::Instant;

use embedded_io_async::ErrorKind;
use gm65_scanner::sim::{BlockingHostUart, ReplyMode, VirtualGm65};
use gm65_scanner::{
    bench_baseline_settings, init_scanner_multi_baud_sync, Gm65Scanner, Register, ScanPolicy,
    ScannerDriverSync, ScannerError, ScannerModel, ScannerState,
};

use super::support::{success_response, too_long_code};

/// Find the module with the baud ladder and start continuous scanning, as an
/// application does at start-up.
fn bring_up_sync(module: &VirtualGm65) -> Gm65Scanner<BlockingHostUart> {
    let (mut scanner, model) = find_sync(module);
    assert_eq!(model, ScannerModel::Gm65);
    scanner
        .start_scanning(ScanPolicy::SilentContinuous)
        .expect("the policy applies");
    scanner
}

/// Find the module with the baud ladder; nothing else.
fn find_sync(module: &VirtualGm65) -> (Gm65Scanner<BlockingHostUart>, ScannerModel) {
    init_scanner_multi_baud_sync(module.host_uart().blocking())
        .unwrap_or_else(|_| panic!("the module answers somewhere on the ladder"))
}

// ------------------------------------------------------------------------
// Bring-up at every baud the ladder tries
// ------------------------------------------------------------------------

#[test]
fn a_module_at_115200_is_found_at_once() {
    let module = VirtualGm65::at_baud(115200);
    let (scanner, model) = find_sync(&module);
    assert_eq!(model, ScannerModel::Gm65);
    assert_eq!(scanner.state(), ScannerState::Ready);
    // The host never left its operating baud.
    assert!(module.host_bauds().is_empty());
    assert_eq!(module.baud(), 115200);
    // The init sequence wrote its configuration, and saved it.
    assert_eq!(module.register(Register::Settings), 0x91);
    assert_eq!(module.register(Register::Timeout), 0x14);
    assert_eq!(module.saved_register(Register::Settings), 0x91);
}

#[test]
fn the_module_sees_the_host_walk_the_ladder() {
    // Absent: every rung is tried, then the host is put back.
    let module = VirtualGm65::absent();
    let _ = init_scanner_multi_baud_sync(module.host_uart().blocking())
        .err()
        .expect("nothing answers");
    assert_eq!(module.host_bauds(), [9600, 57600, 115200]);
    assert_eq!(module.host_baud(), 115200);

    // At the factory rate: one rung, then back up to operating baud.
    let module = VirtualGm65::at_baud(9600);
    let _ = find_sync(&module);
    assert_eq!(module.host_bauds(), [9600, 115200]);

    // At the second rung.
    let module = VirtualGm65::at_baud(57600);
    let _ = find_sync(&module);
    assert_eq!(module.host_bauds(), [9600, 57600, 115200]);

    // At operating baud: no rung at all.
    let module = VirtualGm65::at_baud(115200);
    let _ = find_sync(&module);
    assert!(module.host_bauds().is_empty());
}

#[test]
fn a_module_left_at_9600_is_found_and_moved_to_115200() {
    let module = VirtualGm65::at_baud(9600);
    let mut scanner = bring_up_sync(&module);
    assert_eq!(module.host_bauds(), [9600, 115200]);
    assert_eq!(module.baud(), 115200);
    assert_eq!(
        module.settings().read_mode,
        gm65_scanner::ReadMode::Continuous
    );
    module.scan(b"found");
    assert_eq!(scanner.read_scan(), Some(b"found".to_vec()));
}

#[test]
fn a_module_left_at_57600_is_found_and_reads() {
    // The rung `driver/baud.rs` tries for an M3Y. The module that answers there
    // answered the GM65 register protocol, so it is reported as a GM65: the
    // baud is not the model (`ScannerModel`).
    let module = VirtualGm65::at_baud(57600);
    let mut scanner = bring_up_sync(&module);
    assert_eq!(scanner.status().model, ScannerModel::Gm65);
    assert_eq!(module.host_bauds(), [9600, 57600, 115200]);
    assert!(module.scan(b"found"));
    assert_eq!(scanner.read_scan(), Some(b"found".to_vec()));
}

#[test]
fn a_module_answering_gm65_registers_at_57600_is_reported_as_gm65() {
    // As through the async driver: baud rate does not identify the model.
    // This crate speaks only the GM65 register protocol, so a module that
    // answers the ladder at 57600 and switches to 115200 is a GM65.
    let module = VirtualGm65::at_baud(57600);
    let (_, model) = find_sync(&module);
    assert_eq!(model, ScannerModel::Gm65);
    assert_eq!(module.baud(), 115200);
}

#[test]
fn a_firmware_that_needs_the_raw_mode_fix_gets_it() {
    let module = VirtualGm65::at_baud(115200);
    module.set_version(0x69);
    let _ = find_sync(&module);
    assert_eq!(module.register(Register::RawMode), 0x08);
}

// ------------------------------------------------------------------------
// Nothing answers
// ------------------------------------------------------------------------

#[test]
fn an_absent_module_is_not_detected_in_bounded_virtual_time() {
    // No virtual time here. The bound is the blocking driver's own, a budget
    // of polls per command (`driver/sync.rs`), and it holds in real time.
    let module = VirtualGm65::absent();
    let started = Instant::now();
    let failure = init_scanner_multi_baud_sync(module.host_uart().blocking())
        .err()
        .expect("nothing answers");
    assert_eq!(failure.error, ScannerError::NotDetected);
    assert_eq!(module.host_bauds(), [9600, 57600, 115200]);
    // Three inits' worth of poll budgets, and no real seconds.
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

#[test]
fn a_module_that_goes_away_times_out_in_virtual_time_only() {
    // The blocking driver's command timeout is its poll budget: the read
    // comes back `None` once the module has not answered for that long.
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up_sync(&module);
    module.set_present(false);
    assert_eq!(scanner.get_setting(Register::Timeout), None);
}

// ------------------------------------------------------------------------
// Garbage on the line
// ------------------------------------------------------------------------

#[test]
fn a_module_answering_garbage_is_not_detected_and_does_not_hang() {
    let module = VirtualGm65::at_baud(115200);
    module.set_reply_mode(ReplyMode::Garbage);
    let failure = init_scanner_multi_baud_sync(module.host_uart().blocking())
        .err()
        .expect("garbage is not a detection");
    assert_eq!(failure.error, ScannerError::NotDetected);
    assert_eq!(module.host_bauds(), [9600, 57600, 115200]);
}

#[test]
fn a_plain_init_against_garbage_costs_only_its_drains() {
    let module = VirtualGm65::at_baud(115200);
    module.set_reply_mode(ReplyMode::Garbage);
    let mut scanner = Gm65Scanner::with_default_config(module.host_uart().blocking());
    assert_eq!(scanner.init(), Err(ScannerError::NotDetected));
}

#[test]
fn garbage_after_bring_up_fails_the_command() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up_sync(&module);
    module.set_reply_mode(ReplyMode::Garbage);
    // The blocking driver's register write a host can make.
    assert!(!scanner.set_scanner_settings(bench_baseline_settings()));
    assert_eq!(scanner.get_setting(Register::Timeout), None);
    assert_eq!(
        scanner.start_scanning(ScanPolicy::SilentContinuous),
        Err(ScannerError::ConfigFailed)
    );
}

// ------------------------------------------------------------------------
// Codes
// ------------------------------------------------------------------------

#[test]
fn one_code_comes_out_whole_without_its_end_of_line() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up_sync(&module);
    assert_eq!(module.unread_bytes(), 0);
    assert!(module.scan(b"https://example.com/r/abc"));
    assert_eq!(module.unread_bytes(), "https://example.com/r/abc".len() + 2);
    assert_eq!(
        scanner.read_scan(),
        Some(b"https://example.com/r/abc".to_vec())
    );
    assert_eq!(scanner.state(), ScannerState::ScanComplete);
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
fn stale_response_bytes_before_a_code_are_stripped() {
    // The leak the crate documents (scanner_core.rs `strip_leaked_responses`):
    // a register response lands in front of a decode.
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up_sync(&module);
    module.leak_before_next_code(&success_response(0x01));
    module.leak_before_next_code(&success_response(0x01));
    assert!(module.scan(b"clean"));
    assert_eq!(scanner.read_scan(), Some(b"clean".to_vec()));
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

#[test]
fn noise_between_codes_that_is_only_an_end_of_line_is_skipped() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up_sync(&module);
    assert!(module.scan(b"first"));
    // An empty code: the module clearing its throat.
    assert!(module.inject_noise(b"\r\n"));
    assert!(module.scan(b"second"));
    assert_eq!(scanner.read_scan(), Some(b"first".to_vec()));
    assert_eq!(scanner.read_scan(), Some(b"second".to_vec()));
}

#[test]
fn noise_between_commands_is_drained_before_the_next_one() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up_sync(&module);
    // Half a frame and a stray byte, left on the line before a command.
    assert!(module.inject_noise(&[0x7E, 0x00, 0x55]));
    assert_eq!(scanner.get_setting(Register::Timeout), Some(0x14));
    assert_eq!(module.rejected_frames(), 0);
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
    assert_eq!(scanner.state(), ScannerState::ScanComplete);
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
fn a_code_that_arrives_later_is_read_when_it_arrives() {
    // The blocking driver has no clock: "later" is so many empty polls. Its
    // `read_scan` keeps polling for the code and reads it as it arrives;
    // `try_read_scan` would have come back at once without it.
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up_sync(&module);
    module.scan_after_empty_polls(120, b"late");
    let before = module.empty_polls();
    assert_eq!(scanner.read_scan(), Some(b"late".to_vec()));
    assert_eq!(module.empty_polls() - before, 120);
}

// ------------------------------------------------------------------------
// UART errors
// ------------------------------------------------------------------------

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
    assert_eq!(scanner.state(), ScannerState::ScanComplete);
}

#[test]
fn a_uart_error_is_reported_by_read_scan_alone() {
    // Pins what the blocking driver does, and where it is not as the async
    // driver. It has two read paths, and only `read_scan` reports a UART
    // error (`driver/sync.rs`): `try_read_scan` comes back as for an empty
    // wire and the state says nothing, so a host that polls never learns of
    // it. The async driver has the one read path, and it reports the error.
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up_sync(&module);
    module.inject_read_error(ErrorKind::Other);
    assert_eq!(scanner.try_read_scan(), None);
    assert_eq!(scanner.state(), ScannerState::Ready);
    assert!(module.scan(b"next"));
    assert_eq!(scanner.try_read_scan(), Some(b"next".to_vec()));
}

// ------------------------------------------------------------------------
// Baud
// ------------------------------------------------------------------------

#[test]
fn a_host_at_another_baud_hears_nothing_and_is_not_heard() {
    let module = VirtualGm65::at_baud(9600);
    let mut scanner = Gm65Scanner::with_default_config(module.host_uart().blocking());
    // The host is at 115200, the module at 9600.
    assert_eq!(module.host_baud(), 115200);
    assert_eq!(scanner.get_setting(Register::Timeout), None);
    assert_eq!(module.unheard_bytes(), 9);
    assert_eq!(module.rejected_frames(), 0);
    assert!(module.host_frames().is_empty());
    // And a code the module decodes is lost on such a host.
    module.set_register(Register::Settings, 0x92);
    module.set_register(Register::ScanEnable, 0x01);
    assert!(module.scan(b"lost"));
    assert_eq!(module.lost_codes(), 1);
    assert_eq!(module.unread_bytes(), 0);
}

#[test]
fn a_factory_reset_returns_the_module_to_its_factory_state() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up_sync(&module);
    assert_eq!(module.register(Register::Settings), 0x92);
    assert!(scanner.factory_reset());
    assert_eq!(module.register(Register::Settings), 0xD1);
    assert_eq!(module.saved_register(Register::Settings), 0xD1);
    assert_eq!(module.baud(), 9600);

    // The host still listens at 115200: silence, until the poll budget is spent.
    assert_eq!(scanner.get_setting(Register::Timeout), None);

    // The ladder finds the module again at the factory rate.
    let (mut scanner, _) = find_from(scanner);
    assert_eq!(module.host_bauds(), [9600, 115200]);
    assert_eq!(module.baud(), 115200);
    scanner
        .start_scanning(ScanPolicy::SilentContinuous)
        .unwrap();
    assert!(module.scan(b"back"));
    assert_eq!(scanner.read_scan(), Some(b"back".to_vec()));
}

/// Run the baud ladder again on the scanner's wire.
fn find_from(
    scanner: Gm65Scanner<BlockingHostUart>,
) -> (Gm65Scanner<BlockingHostUart>, ScannerModel) {
    let (uart, ..) = scanner.into_parts();
    init_scanner_multi_baud_sync(uart)
        .unwrap_or_else(|_| panic!("the module answers at its factory rate"))
}

// ------------------------------------------------------------------------
// The decode engine
// ------------------------------------------------------------------------

#[test]
fn nothing_is_read_while_the_decode_engine_is_off() {
    // After a plain init the module is in command mode with scanning off.
    let module = VirtualGm65::at_baud(115200);
    let (mut scanner, _) = find_sync(&module);
    assert!(!module.engine_on());
    assert!(!module.scan(b"missed"));
    assert_eq!(module.missed_scans(), 1);
    // Nothing comes. `read_scan` gives up after its poll budget, and the
    // state says the read was cancelled (`driver/sync.rs`).
    let before = module.empty_polls();
    assert_eq!(scanner.read_scan(), None);
    assert_eq!(module.empty_polls() - before, 500_000);
    assert_eq!(
        scanner.state(),
        ScannerState::Error(ScannerError::Cancelled)
    );
}

#[test]
fn a_command_mode_module_scans_on_trigger_only_if_its_firmware_does() {
    let module = VirtualGm65::at_baud(115200);
    module.set_command_trigger_scans(true);
    let (mut scanner, _) = find_sync(&module);
    assert!(!module.engine_on());
    scanner.trigger_scan().unwrap();
    assert!(module.engine_on());
    assert!(module.scan(b"on command"));
    assert_eq!(scanner.read_scan(), Some(b"on command".to_vec()));
    assert!(scanner.stop_scan());
    assert!(!module.engine_on());
    assert!(!module.scan(b"missed"));
    assert_eq!(module.missed_scans(), 1);
}
