//! What the scenario files share.

use gm65_scanner::sim::{self, HostUart, VirtualGm65};
use gm65_scanner::{init_scanner_multi_baud, Gm65ScannerAsync, ScanPolicy, ScannerModel};

/// Find the module with the baud ladder and start continuous scanning, as an
/// application does at start-up. The module is left at 115200 with the
/// policy's SETTINGS written.
pub fn bring_up(module: &VirtualGm65) -> Gm65ScannerAsync<HostUart> {
    let (mut scanner, model) = find(module);
    assert_eq!(model, ScannerModel::Gm65);
    sim::run(scanner.start_scanning(ScanPolicy::SilentContinuous)).expect("the policy applies");
    scanner
}

/// Find the module with the baud ladder; nothing else.
pub fn find(module: &VirtualGm65) -> (Gm65ScannerAsync<HostUart>, ScannerModel) {
    sim::run(init_scanner_multi_baud(module.host_uart()))
        .unwrap_or_else(|_| panic!("the module answers somewhere on the ladder"))
}

/// The answer a module gives to a command that carried this value.
pub fn success_response(value: u8) -> Vec<u8> {
    vec![0x02, 0x00, 0x00, 0x01, value, 0x33, 0x31]
}

/// A code 252 bytes longer than the scanner's buffer.
pub fn too_long_code() -> Vec<u8> {
    vec![b'x'; gm65_scanner::buffer::MAX_SCAN_SIZE + 252]
}
