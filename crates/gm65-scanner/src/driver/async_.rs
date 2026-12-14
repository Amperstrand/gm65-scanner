//! Async GM65 scanner implementation.
//!
//! This module provides `Gm65ScannerAsync<UART>` with true async I/O operations
//! using `embedded-io-async` traits. All state management is delegated to
//! `ScannerCore`.
//!
//! **Important**: This driver requires `embassy-time` for timeouts on all UART
//! read operations. Embassy's `BufferedUart::read()` yields until data arrives,
//! so without timeouts the driver would hang forever when no data is available.

extern crate alloc;

use alloc::vec::Vec;

use crate::driver::{
    ScannerConfig, ScannerDriver, ScannerError, ScannerModel, ScannerState, ScannerStatus,
};
use crate::protocol::{self, BaudRate, Gm65Response, Register, RESPONSE_LEN};
use crate::scanner_core::{ScanByteResult, ScannerCore, ScannerSettings};
use embassy_time::{with_timeout, Duration};

const CMD_TIMEOUT: Duration = Duration::from_secs(2);
const DRAIN_TIMEOUT: Duration = Duration::from_millis(50);

/// GM65/M3Y QR scanner driver (async version).
///
/// This type implements `ScannerDriver` using true async UART operations.
/// It uses `embedded-io-async` traits for compatibility with async executors.
///
/// # Example
///
/// ```rust,ignore
/// use gm65_scanner::{Gm65ScannerAsync, ScannerDriver, ScannerConfig};
///
/// let mut scanner = Gm65ScannerAsync::new(uart, ScannerConfig::default());
/// scanner.init().await?;
/// scanner.trigger_scan().await?;
/// if let Some(data) = scanner.read_scan().await {
///     // process QR code data
/// }
/// ```
pub struct Gm65ScannerAsync<UART> {
    core: ScannerCore,
    uart: UART,
}

impl<UART> Gm65ScannerAsync<UART> {
    /// Create a new async scanner with the given UART and configuration.
    pub fn new(uart: UART, config: ScannerConfig) -> Self {
        Self {
            core: ScannerCore::new(config),
            uart,
        }
    }

    /// Create a new async scanner with default configuration.
    pub fn with_default_config(uart: UART) -> Self {
        Self::new(uart, ScannerConfig::default())
    }

    /// Release ownership of the UART peripheral.
    pub fn release(self) -> UART {
        self.uart
    }

    /// Decompose into parts for recovery or reconfiguration.
    pub fn into_parts(self) -> (UART, ScannerState, bool, ScannerModel) {
        (
            self.uart,
            self.core.state(),
            self.core.is_initialized(),
            self.core.detected_model(),
        )
    }

    pub fn cancel_scan(&mut self) {
        self.core.fail(ScannerError::Cancelled);
    }

    /// Back to `Ready` with an empty buffer, as the sync driver does.
    pub fn reset_to_ready(&mut self) {
        self.core.reset_to_ready();
    }

    /// How many codes longer than the buffer were let go of (#119).
    #[must_use]
    pub fn overflows(&self) -> u32 {
        self.core.overflows()
    }

    /// Get scanner settings as bitflags.
    pub async fn get_scanner_settings(&mut self) -> Option<ScannerSettings>
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        self.get_setting(Register::Settings)
            .await
            .map(ScannerSettings::from_bits)
    }

    /// Set scanner settings from bitflags.
    pub async fn set_scanner_settings(&mut self, settings: ScannerSettings) -> bool
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        self.set_setting(Register::Settings, settings.bits()).await
    }

    // ========================================================================
    // Internal UART Operations (Async)
    // ========================================================================

    async fn uart_write_all(&mut self, data: &[u8]) -> Result<(), ()>
    where
        UART: embedded_io_async::Write,
    {
        self.uart.write_all(data).await.map_err(|_| ())
    }

    async fn send_command(&mut self, cmd: &[u8]) -> Option<Gm65Response>
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        if self.core.state() != ScannerState::Scanning {
            self.drain_uart().await;
        }
        if self.uart_write_all(cmd).await.is_err() {
            return None;
        }

        let mut resp = [0u8; RESPONSE_LEN];
        let mut offset = 0;

        while offset < RESPONSE_LEN {
            let remaining = &mut resp[offset..];
            match with_timeout(CMD_TIMEOUT, self.uart.read(remaining)).await {
                Ok(Ok(0)) => {
                    if offset == 0 {
                        return None;
                    }
                }
                Ok(Ok(n)) => {
                    offset += n;
                }
                Ok(Err(_)) => {
                    return None;
                }
                Err(_) => {
                    return None;
                }
            }
        }

        let parsed = Gm65Response::parse(&resp);
        if parsed == Gm65Response::Invalid {
            return None;
        }

        Some(parsed)
    }

    async fn drain_uart(&mut self)
    where
        UART: embedded_io_async::Read,
    {
        let mut buf = [0u8; 16];
        loop {
            match with_timeout(DRAIN_TIMEOUT, self.uart.read(&mut buf)).await {
                Ok(Ok(0)) | Err(_) => break,
                Ok(Ok(_n)) => {}
                Ok(Err(_)) => break,
            }
        }
    }

    /// Read a register value. Pass result to `init_advance()`.
    pub async fn get_setting(&mut self, reg: Register) -> Option<u8>
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        let cmd = protocol::build_get_setting(reg.address_bytes());
        match self.send_command(&cmd).await {
            Some(Gm65Response::SuccessWithValue(v)) => Some(v),
            _ => None,
        }
    }

    /// Write a value to a register. Returns true on success.
    pub async fn set_setting(&mut self, reg: Register, value: u8) -> bool
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        let cmd = protocol::build_set_setting(reg.address_bytes(), value);
        self.send_command(&cmd)
            .await
            .is_some_and(|r| r != Gm65Response::Invalid)
    }

    async fn save_settings(&mut self) -> bool
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        let cmd = protocol::build_save_settings();
        let result = self
            .send_command(&cmd)
            .await
            .is_some_and(|r| r != Gm65Response::Invalid);
        #[cfg(feature = "defmt")]
        defmt::info!("save_settings: {}", if result { "OK" } else { "FAIL" });
        result
    }

    /// Factory-reset the module (register 0x00D9 = 0x55). The module's
    /// register server accepts this even when its decode engine is wedged
    /// (bench 2026-09-10). WARNING: may restore the module's default 9600
    /// baud — the host must be prepared to re-probe/re-configure.
    /// Ask the module its CURRENT baud (manual Appendix A find-baud
    /// frame; the reply is an 8-byte echo, not the usual 7-byte register
    /// response). Useful when a heal/factory reset may have moved the
    /// module off the host's rate — and as a bench probe for whether the
    /// module auto-bauds on this frame at all.
    pub async fn find_baud_rate(&mut self) -> Option<BaudRate>
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        let cmd = protocol::build_find_baud();
        if self.uart_write_all(&cmd).await.is_err() {
            return None;
        }
        let mut resp = [0u8; 8];
        let mut offset = 0;
        while offset < resp.len() {
            match with_timeout(CMD_TIMEOUT, self.uart.read(&mut resp[offset..])).await {
                Ok(Ok(0)) => return None,
                Ok(Ok(n)) => offset += n,
                _ => return None,
            }
        }
        let code = protocol::parse_find_baud_response(&resp)?;
        // The echo carries a zone-bit code, NOT the set-register value
        // (0x0139=9600 ... 0x001A=115200) — map it, don't compare it
        // with `BaudRate::value()` (#107).
        BaudRate::from_find_baud_code(code)
    }

    /// Multi-baud init (#85, #107): plain init, then the recovery baud
    /// ladder through the host's [`BaudSwitch`](crate::BaudSwitch) hook.
    /// See `driver/baud.rs` for the sequence.
    pub async fn init_multi_baud<S: crate::driver::BaudSwitch>(
        &mut self,
        switch: &mut S,
    ) -> Result<ScannerModel, ScannerError>
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        match self.init().await {
            Ok(model) => return Ok(model),
            Err(ScannerError::NotDetected) => {}
            Err(e) => return Err(e),
        }
        // Recovery ladder: factory-default 9600, then 57600 (M3Y retain
        // rate — findings doc "Multi-Baud Rate Probing"; #107).
        for probe in [9600u32, 57600] {
            if !switch.set_baud(probe) {
                break;
            }
            match self.init().await {
                Ok(_) => {
                    // Module answered at `probe`: bring it (and the host)
                    // to operating baud, then verify with a full init.
                    let _ = self.set_baud_115200().await;
                    if !switch.set_baud(115200) {
                        return Err(ScannerError::UartError);
                    }
                    return self.init().await;
                }
                Err(ScannerError::NotDetected) => {}
                Err(e) => {
                    // Real fault at this baud — restore the host, report.
                    let _ = switch.set_baud(115200);
                    return Err(e);
                }
            }
        }
        // Nothing answered anywhere — restore the host and report.
        let _ = switch.set_baud(115200);
        Err(ScannerError::NotDetected)
    }

    /// Apply a blessed scan policy (see [`crate::policy::ScanPolicy`]):
    /// stop, write SETTINGS, then write ScanEnable=1 — the module needs
    /// the start signal (bench lesson 68dd5e2, issue #75).
    pub async fn start_scanning(
        &mut self,
        policy: crate::policy::ScanPolicy,
    ) -> Result<(), ScannerError>
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        if !self.core.is_initialized() {
            return Err(ScannerError::NotInitialized);
        }
        let _ = self.do_stop_scan().await;
        let settings_ok = self.set_scanner_settings(policy.settings()).await;
        let enable_ok = self.set_setting(Register::ScanEnable, 0x01).await;
        if settings_ok && enable_ok {
            Ok(())
        } else {
            Err(ScannerError::ConfigFailed)
        }
    }

    /// Command the module back to 115200 baud (2-byte register 0x002A).
    /// Must be sent while the host UART is at the module's CURRENT baud
    /// (9600 after a factory reset). The module switches immediately; the
    /// ACK may arrive at either rate, so the return value is advisory —
    /// verify with a full init afterwards. Async mirror of the sync
    /// driver's `set_baud_115200`.
    pub async fn set_baud_115200(&mut self) -> bool
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        let cmd =
            protocol::build_set_setting_2byte(Register::BaudRate.address_bytes(), [0x1A, 0x00]);
        self.send_command(&cmd)
            .await
            .is_some_and(|r| r != Gm65Response::Invalid)
    }

    /// Deep-sleep reboot (0xA5 at the function register): module reboots,
    /// wakes on the next UART activity, KEEPS settings and baud — the
    /// cheapest module heal for state carry-over (issue #100 Tier A).
    /// Async parity with the sync driver's `deep_sleep_reboot`.
    pub async fn deep_sleep_reboot(&mut self) -> bool
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        let cmd = protocol::build_set_setting(Register::FactoryReset.address_bytes(), 0xA5);
        self.send_command(&cmd)
            .await
            .is_some_and(|r| r != Gm65Response::Invalid)
    }

    pub async fn factory_reset(&mut self) -> bool
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        let cmd = protocol::build_factory_reset();
        let result = self
            .send_command(&cmd)
            .await
            .is_some_and(|r| r != Gm65Response::Invalid);
        #[cfg(feature = "defmt")]
        defmt::info!("factory_reset: {}", if result { "OK" } else { "FAIL" });
        result
    }

    async fn do_init(&mut self) -> Result<ScannerModel, ScannerError>
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        use crate::scanner_core::InitAction;
        let mut action = self.core.init_begin();
        loop {
            match action {
                InitAction::DrainAndRead(reg) => {
                    self.drain_uart().await;
                    let result = self.get_setting(reg).await;
                    action = self.core.init_advance(result);
                }
                InitAction::ReadRegister(reg) => {
                    let result = self.get_setting(reg).await;
                    action = self.core.init_advance(result);
                }
                InitAction::WriteRegister(reg, val) => {
                    let ok = self.set_setting(reg, val).await;
                    action = self.core.init_advance(if ok { Some(val) } else { None });
                }
                InitAction::VerifyRegister(_reg, _expected) => {
                    #[cfg(feature = "defmt")]
                    {
                        let verify = self.get_setting(_reg).await;
                        if let Some(verify) = verify {
                            if verify != _expected {
                                defmt::warn!(
                                    "init: VERIFY FAIL {:02x}: wrote 0x{:02x}, read 0x{:02x}",
                                    _reg.address_bytes(),
                                    _expected,
                                    verify
                                );
                            }
                        }
                    }
                    action = self.core.init_advance_verify();
                }
                InitAction::Complete(model) => {
                    let _ = self.save_settings().await;
                    #[cfg(feature = "defmt")]
                    defmt::info!("init: complete");
                    self.core.complete_init(model);
                    return Ok(model);
                }
                InitAction::Fail(e) => {
                    return Err(e);
                }
            }
        }
    }

    async fn do_trigger_scan(&mut self) -> Result<(), ScannerError>
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        self.core.begin_scan()?;
        let cmd = protocol::build_set_setting(Register::ScanEnable.address_bytes(), 0x01);
        let _resp = self.send_command(&cmd).await;
        #[cfg(feature = "defmt")]
        match &_resp {
            Some(_) => defmt::info!("Trigger ScanEnable: ack ok"),
            None => defmt::warn!("Trigger ScanEnable: NO RESPONSE"),
        }
        Ok(())
    }

    async fn do_stop_scan(&mut self) -> bool
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        if !self.core.is_initialized() {
            return false;
        }
        let cmd = protocol::build_set_setting(Register::ScanEnable.address_bytes(), 0x00);
        let resp = self.send_command(&cmd).await;
        #[cfg(feature = "defmt")]
        match &resp {
            Some(_) => defmt::info!("Stop ScanEnable: ack ok"),
            None => defmt::warn!("Stop ScanEnable: NO RESPONSE"),
        }
        resp.is_some()
    }

    async fn do_read_scan(&mut self) -> Option<Vec<u8>>
    where
        UART: embedded_io_async::Read,
    {
        if !self.core.is_initialized() {
            return None;
        }

        let mut buf = [0u8; 1];

        loop {
            match self.uart.read(&mut buf).await {
                Ok(0) => {
                    self.core.fail(ScannerError::UartError);
                    return None;
                }
                Ok(_) => match self.core.handle_scan_byte(buf[0]) {
                    ScanByteResult::Complete(data) => {
                        return Some(crate::scanner_core::strip_leaked_responses(data))
                    }
                    ScanByteResult::BufferOverflow => return None,
                    ScanByteResult::NeedMore => {}
                },
                Err(_) => {
                    self.core.fail(ScannerError::UartError);
                    return None;
                }
            }
        }
    }
}

impl<UART> ScannerDriver for Gm65ScannerAsync<UART>
where
    UART: embedded_io_async::Write + embedded_io_async::Read,
{
    async fn init(&mut self) -> Result<ScannerModel, ScannerError> {
        self.do_init().await
    }

    async fn ping(&mut self) -> bool {
        self.get_setting(Register::SerialOutput).await.is_some()
    }

    async fn trigger_scan(&mut self) -> Result<(), ScannerError> {
        self.do_trigger_scan().await
    }

    async fn stop_scan(&mut self) -> bool {
        self.do_stop_scan().await
    }

    async fn read_scan(&mut self) -> Option<Vec<u8>> {
        self.do_read_scan().await
    }

    fn state(&self) -> ScannerState {
        self.core.state()
    }

    fn status(&self) -> ScannerStatus {
        self.core.status()
    }

    fn data_ready(&self) -> bool {
        self.core.data_ready()
    }
}

#[cfg(feature = "hil-tests")]
pub mod hil_tests {
    use super::*;
    use crate::scanner_core::HilTestResults;

    pub async fn run_hil_tests<UART>(scanner: &mut Gm65ScannerAsync<UART>) -> HilTestResults
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        defmt::info!("==== HIL TESTS STARTING ====");

        let mut results = HilTestResults {
            init_detects_scanner: false,
            ping_after_init: false,
            trigger_and_stop: false,
            read_scan_timeout: false,
            state_transitions: false,
        };

        defmt::info!("HIL: test_init_detects_scanner");
        results.init_detects_scanner = test_init(scanner).await;
        defmt::info!(
            "HIL: {} - init_detects_scanner",
            if results.init_detects_scanner {
                "PASS"
            } else {
                "FAIL"
            }
        );

        if !results.init_detects_scanner {
            defmt::warn!("HIL: Aborting remaining tests - no scanner detected");
            return results;
        }

        defmt::info!("HIL: test_ping_after_init");
        results.ping_after_init = test_ping(scanner).await;
        defmt::info!(
            "HIL: {} - ping_after_init",
            if results.ping_after_init {
                "PASS"
            } else {
                "FAIL"
            }
        );

        defmt::info!("HIL: test_trigger_and_stop");
        results.trigger_and_stop = test_trigger_stop(scanner).await;
        defmt::info!(
            "HIL: {} - trigger_and_stop",
            if results.trigger_and_stop {
                "PASS"
            } else {
                "FAIL"
            }
        );

        defmt::info!("HIL: test_read_scan_timeout");
        results.read_scan_timeout = test_read_scan_timeout(scanner).await;
        defmt::info!(
            "HIL: {} - read_scan_timeout",
            if results.read_scan_timeout {
                "PASS"
            } else {
                "FAIL"
            }
        );

        defmt::info!("HIL: test_state_transitions");
        results.state_transitions = test_state_transitions(scanner).await;
        defmt::info!(
            "HIL: {} - state_transitions",
            if results.state_transitions {
                "PASS"
            } else {
                "FAIL"
            }
        );

        defmt::info!(
            "==== HIL TESTS COMPLETE: {}/5 passed ====",
            results.passed_count()
        );

        defmt::info!("HIL: running extended tests...");
        let _ = run_extended_hil_tests(scanner).await;

        results
    }

    async fn test_init<UART>(scanner: &mut Gm65ScannerAsync<UART>) -> bool
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        match scanner.init().await {
            Ok(model) => {
                defmt::info!("HIL: detected model = {:?}", model);
                true
            }
            Err(e) => {
                defmt::error!("HIL: init failed with {:?}", e);
                false
            }
        }
    }

    async fn test_ping<UART>(scanner: &mut Gm65ScannerAsync<UART>) -> bool
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        let result = scanner.ping().await;
        if !result {
            defmt::warn!("HIL: ping returned false");
        }
        result
    }

    async fn test_trigger_stop<UART>(scanner: &mut Gm65ScannerAsync<UART>) -> bool
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        if scanner.trigger_scan().await.is_err() {
            defmt::error!("HIL: trigger_scan failed");
            return false;
        }

        if !matches!(scanner.state(), ScannerState::Scanning) {
            defmt::error!("HIL: state not Scanning after trigger");
            return false;
        }

        if !scanner.stop_scan().await {
            defmt::error!("HIL: stop_scan failed");
            return false;
        }

        true
    }

    async fn test_read_scan_timeout<UART>(scanner: &mut Gm65ScannerAsync<UART>) -> bool
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        if scanner.trigger_scan().await.is_err() {
            defmt::error!("HIL: trigger_scan failed in timeout test");
            return false;
        }

        let result = with_timeout(Duration::from_secs(2), scanner.read_scan()).await;
        let timed_out = result.is_err();

        if timed_out {
            scanner.cancel_scan();
        }

        let _ = scanner.stop_scan().await;

        if timed_out {
            matches!(
                scanner.state(),
                ScannerState::Error(ScannerError::Cancelled)
            )
        } else {
            defmt::warn!(
                "HIL: read_scan_timeout: ambient barcode detected (scanner working, not a failure)"
            );
            true
        }
    }

    async fn test_state_transitions<UART>(scanner: &mut Gm65ScannerAsync<UART>) -> bool
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        let initial_state = scanner.state();
        defmt::info!("HIL: initial state = {:?}", initial_state);

        match scanner.init().await {
            Ok(_) => {
                let final_state = scanner.state();
                defmt::info!("HIL: final state = {:?}", final_state);
                matches!(final_state, ScannerState::Ready)
            }
            Err(e) => {
                defmt::error!("HIL: re-init failed: {:?}", e);
                false
            }
        }
    }

    pub async fn run_hil_test_with_qr<UART>(scanner: &mut Gm65ScannerAsync<UART>) -> bool
    where
        UART: embedded_io_async::Write + embedded_io_async::Read,
    {
        defmt::info!("==== HIL TEST: SCAN WITH QR ====");
        defmt::info!("HIL: Present QR code within 5 seconds...");

        if scanner.trigger_scan().await.is_err() {
            defmt::error!("HIL: trigger failed");
            return false;
        }

        let result = with_timeout(Duration::from_secs(5), scanner.read_scan()).await;

        match result {
            Ok(Some(payload)) => {
                defmt::info!("HIL: PASS - scanned {} bytes", payload.len());
                true
            }
            _ => {
                defmt::error!("HIL: FAIL - no scan data");
                false
            }
        }
    }
}

#[cfg(feature = "hil-tests")]
async fn test_cancel_then_rescan<UART>(scanner: &mut Gm65ScannerAsync<UART>) -> bool
where
    UART: embedded_io_async::Write + embedded_io_async::Read,
{
    defmt::info!("HIL: test_cancel_then_rescan");

    if scanner.trigger_scan().await.is_err() {
        defmt::error!("HIL: initial trigger failed");
        return false;
    }

    let _ = with_timeout(Duration::from_secs(1), scanner.read_scan()).await;
    scanner.cancel_scan();
    let _ = scanner.stop_scan().await;

    defmt::info!("HIL: state after cancel = {:?}", scanner.state());

    if scanner.trigger_scan().await.is_err() {
        defmt::error!("HIL: re-trigger after cancel failed");
        return false;
    }

    let result = with_timeout(Duration::from_secs(3), scanner.read_scan()).await;
    let _ = scanner.stop_scan().await;

    match result {
        Ok(Some(data)) => {
            defmt::info!("HIL: rescan after cancel got {} bytes", data.len());
            true
        }
        Ok(None) => {
            defmt::warn!("HIL: rescan returned None (not timeout)");
            true
        }
        Err(_) => {
            defmt::warn!("HIL: rescan timed out (no QR, but trigger worked)");
            true
        }
    }
}

#[cfg(feature = "hil-tests")]
async fn test_rapid_triggers<UART>(scanner: &mut Gm65ScannerAsync<UART>) -> bool
where
    UART: embedded_io_async::Write + embedded_io_async::Read,
{
    defmt::info!("HIL: test_rapid_triggers");

    for i in 0..5u8 {
        if scanner.trigger_scan().await.is_err() {
            defmt::error!("HIL: trigger #{} failed", i);
            return false;
        }
        embassy_time::Timer::after(Duration::from_millis(50)).await;
        let _ = scanner.stop_scan().await;
        embassy_time::Timer::after(Duration::from_millis(50)).await;
    }

    let _ = with_timeout(Duration::from_millis(500), scanner.read_scan()).await;
    scanner.cancel_scan();
    let _ = scanner.stop_scan().await;

    let final_state = scanner.state();
    defmt::info!("HIL: state after 5 rapid triggers = {:?}", final_state);

    let valid = matches!(
        final_state,
        ScannerState::Ready | ScannerState::Error(ScannerError::Cancelled)
    );
    if !valid {
        defmt::warn!(
            "HIL: unexpected state after rapid triggers: {:?}",
            final_state
        );
    }
    valid
}

#[cfg(feature = "hil-tests")]
async fn test_read_idle_no_trigger<UART>(scanner: &mut Gm65ScannerAsync<UART>) -> bool
where
    UART: embedded_io_async::Write + embedded_io_async::Read,
{
    defmt::info!("HIL: test_read_idle_no_trigger");

    let result = with_timeout(Duration::from_millis(500), scanner.read_scan()).await;

    match result {
        Ok(Some(_)) => {
            defmt::warn!("HIL: read_scan returned data without trigger");
            false
        }
        Ok(None) => {
            defmt::error!("HIL: read_scan returned None (Ok(0) path - UART bug)");
            false
        }
        Err(_) => {
            defmt::info!("HIL: read_scan correctly timed out without trigger");
            true
        }
    }
}

#[cfg(feature = "hil-tests")]
pub async fn run_extended_hil_tests<UART>(scanner: &mut Gm65ScannerAsync<UART>) -> bool
where
    UART: embedded_io_async::Write + embedded_io_async::Read,
{
    defmt::info!("==== EXTENDED HIL TESTS STARTING ====");

    let cancel_rescan = test_cancel_then_rescan(scanner).await;
    defmt::info!(
        "HIL: {} - cancel_then_rescan",
        if cancel_rescan { "PASS" } else { "FAIL" }
    );

    let rapid = test_rapid_triggers(scanner).await;
    defmt::info!(
        "HIL: {} - rapid_triggers",
        if rapid { "PASS" } else { "FAIL" }
    );

    let idle = test_read_idle_no_trigger(scanner).await;
    defmt::info!(
        "HIL: {} - read_idle_no_trigger",
        if idle { "PASS" } else { "FAIL" }
    );

    let all_pass = cancel_rescan && rapid && idle;
    defmt::info!(
        "==== EXTENDED HIL TESTS COMPLETE: {} ====",
        if all_pass { "ALL PASS" } else { "SOME FAIL" }
    );

    all_pass
}

// The unit tests above never leave a future pending, so a clock that never
// moves is enough for them. With `sim` on, the crate itself provides the
// real (virtual) `embassy-time` driver — `crate::sim` — and a binary may
// define the driver symbols only once.
#[cfg(all(test, not(feature = "sim")))]
mod time_driver {
    use core::sync::atomic::{AtomicU64, Ordering};

    static MOCK_TIME: AtomicU64 = AtomicU64::new(1_000_000_000_000u64);

    #[no_mangle]
    extern "C" fn _embassy_time_now() -> u64 {
        MOCK_TIME.load(Ordering::Relaxed)
    }

    #[no_mangle]
    extern "C" fn _embassy_time_schedule_wake(at: u64) {
        MOCK_TIME.store(at, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::rc::Rc;
    use alloc::vec::Vec;
    use core::cell::RefCell;

    use crate::driver::baud::BaudSwitch as _;
    use crate::driver::test_helpers::{init_response_sequence, success_response, MockInner};
    use alloc::format;
    use alloc::vec;
    use core::cell::Cell;
    use embedded_io_async::Read as _;
    use embedded_io_async::Write as _;

    struct MockAsyncUart {
        inner: Rc<RefCell<MockInner>>,
    }

    impl MockAsyncUart {
        fn new() -> Self {
            Self {
                inner: Rc::new(RefCell::new(MockInner {
                    read_queue: Vec::new(),
                    written: Vec::new(),
                    pending_responses: Vec::new(),
                })),
            }
        }

        fn with_responses(responses: &[u8]) -> Self {
            Self {
                inner: Rc::new(RefCell::new(MockInner {
                    read_queue: Vec::new(),
                    written: Vec::new(),
                    pending_responses: Vec::from([Vec::from(responses)]),
                })),
            }
        }

        fn with_response_sequence(responses: &[&[u8]]) -> Self {
            Self {
                inner: Rc::new(RefCell::new(MockInner {
                    read_queue: Vec::new(),
                    written: Vec::new(),
                    pending_responses: responses.iter().map(|r| Vec::from(*r)).collect(),
                })),
            }
        }

        fn written_bytes(&self) -> Vec<u8> {
            self.inner.borrow().written.clone()
        }
    }

    impl Clone for MockAsyncUart {
        fn clone(&self) -> Self {
            Self {
                inner: Rc::clone(&self.inner),
            }
        }
    }

    impl embedded_io_async::ErrorType for MockAsyncUart {
        type Error = embedded_io_async::ErrorKind;
    }

    impl embedded_io_async::Write for MockAsyncUart {
        async fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
            self.inner.borrow_mut().written.extend_from_slice(buf);
            Ok(buf.len())
        }

        async fn flush(&mut self) -> Result<(), Self::Error> {
            let mut inner = self.inner.borrow_mut();
            if !inner.pending_responses.is_empty() {
                let resp = inner.pending_responses.remove(0);
                inner.read_queue.extend_from_slice(&resp);
            }
            Ok(())
        }

        async fn write_all(&mut self, buf: &[u8]) -> Result<(), Self::Error> {
            self.inner.borrow_mut().written.extend_from_slice(buf);
            let mut inner = self.inner.borrow_mut();
            if !inner.pending_responses.is_empty() {
                let resp = inner.pending_responses.remove(0);
                inner.read_queue.extend_from_slice(&resp);
            }
            Ok(())
        }
    }

    impl embedded_io_async::Read for MockAsyncUart {
        async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
            let mut inner = self.inner.borrow_mut();
            if inner.read_queue.is_empty() {
                return Err(embedded_io_async::ErrorKind::Other);
            }
            let len = buf.len().min(inner.read_queue.len());
            buf[..len].copy_from_slice(&inner.read_queue[..len]);
            inner.read_queue.drain(..len);
            Ok(len)
        }
    }

    #[test]
    fn test_mock_uart_write_read() {
        futures_executor::block_on(async {
            let mut mock = MockAsyncUart::new();
            mock.write_all(&[0xAA, 0xBB]).await.unwrap();
            let mut buf = [0u8; 1];
            assert!(mock.read(&mut buf).await.is_err());
            mock.flush().await.unwrap();
            assert!(mock.read(&mut buf).await.is_err());
        });
    }

    #[test]
    fn test_mock_uart_flush_loads_response() {
        futures_executor::block_on(async {
            let mock = MockAsyncUart::with_responses(&[0x01, 0x02, 0x03]);
            let mut mock = mock;
            let mut buf = [0u8; 1];
            assert!(mock.read(&mut buf).await.is_err());
            mock.flush().await.unwrap();
            assert_eq!(mock.read(&mut buf).await.unwrap(), 1);
            assert_eq!(buf[0], 0x01);
            assert_eq!(mock.read(&mut buf).await.unwrap(), 1);
            assert_eq!(buf[0], 0x02);
            assert_eq!(mock.read(&mut buf).await.unwrap(), 1);
            assert_eq!(buf[0], 0x03);
            assert!(mock.read(&mut buf).await.is_err());
        });
    }

    #[test]
    fn test_mock_uart_empty_read_returns_err() {
        futures_executor::block_on(async {
            let mut mock = MockAsyncUart::new();
            let mut buf = [0u8; 1];
            assert!(mock.read(&mut buf).await.is_err());
        });
    }

    #[test]
    fn test_initial_state_uninitialized() {
        let mock = MockAsyncUart::new();
        let scanner = Gm65ScannerAsync::with_default_config(mock);
        assert_eq!(scanner.state(), ScannerState::Uninitialized);
        assert!(!scanner.data_ready());
        let status = scanner.status();
        assert!(!status.connected);
        assert!(!status.initialized);
    }

    #[test]
    fn test_ping_success() {
        futures_executor::block_on(async {
            let resp = success_response(0xA0);
            let mock = MockAsyncUart::with_responses(&resp);
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            assert!(scanner.ping().await);
        });
    }

    #[test]
    fn test_ping_failure_no_response() {
        futures_executor::block_on(async {
            let mock = MockAsyncUart::new();
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            assert!(!scanner.ping().await);
        });
    }

    #[test]
    fn test_ping_command_bytes_on_wire() {
        futures_executor::block_on(async {
            let resp = success_response(0xA0);
            let mock = MockAsyncUart::with_responses(&resp);
            let handle = mock.clone();
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            let _ = scanner.ping().await;
            let written = handle.written_bytes();
            let expected = protocol::build_get_setting(Register::SerialOutput.address_bytes());
            assert_eq!(
                &written[..],
                &expected[..],
                "ping should send get_setting(SerialOutput)"
            );
        });
    }

    #[test]
    fn test_get_setting_returns_value() {
        futures_executor::block_on(async {
            let resp = success_response(0x42);
            let mock = MockAsyncUart::with_responses(&resp);
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            let result = scanner.get_setting(Register::Timeout).await;
            assert_eq!(result, Some(0x42));
        });
    }

    #[test]
    fn test_get_setting_invalid_response_returns_none() {
        futures_executor::block_on(async {
            let bad_resp: [u8; 7] = [0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
            let mock = MockAsyncUart::with_responses(&bad_resp);
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            let result = scanner.get_setting(Register::Timeout).await;
            assert_eq!(result, None);
        });
    }

    #[test]
    fn test_get_setting_no_response_returns_none() {
        futures_executor::block_on(async {
            let mock = MockAsyncUart::new();
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            let result = scanner.get_setting(Register::Timeout).await;
            assert_eq!(result, None);
        });
    }

    #[test]
    fn test_get_setting_command_bytes() {
        futures_executor::block_on(async {
            let resp = success_response(0x00);
            let mock = MockAsyncUart::with_responses(&resp);
            let handle = mock.clone();
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            let _ = scanner.get_setting(Register::Version).await;
            let written = handle.written_bytes();
            let expected = protocol::build_get_setting(Register::Version.address_bytes());
            assert_eq!(&written[..], &expected[..]);
        });
    }

    #[test]
    fn test_set_setting_success() {
        futures_executor::block_on(async {
            let resp = success_response(0x81);
            let mock = MockAsyncUart::with_responses(&resp);
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            let result = scanner.set_setting(Register::Settings, 0x81).await;
            assert!(result);
        });
    }

    #[test]
    fn test_set_setting_command_bytes() {
        futures_executor::block_on(async {
            let resp = success_response(0x01);
            let mock = MockAsyncUart::with_responses(&resp);
            let handle = mock.clone();
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            let _ = scanner.set_setting(Register::Settings, 0x81).await;
            let written = handle.written_bytes();
            let expected = protocol::build_set_setting(Register::Settings.address_bytes(), 0x81);
            assert_eq!(&written[..], &expected[..]);
        });
    }

    #[test]
    fn test_get_scanner_settings_valid() {
        futures_executor::block_on(async {
            let resp = success_response(0x81);
            let mock = MockAsyncUart::with_responses(&resp);
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            let settings = scanner.get_scanner_settings().await;
            assert!(settings.is_some());
            let s = settings.unwrap();
            assert_eq!(s.read_mode, crate::scanner_core::ReadMode::Command);
            assert!(s.always_on);
        });
    }

    #[test]
    fn test_get_scanner_settings_invalid_bits() {
        futures_executor::block_on(async {
            let resp = success_response(0x00);
            let mock = MockAsyncUart::with_responses(&resp);
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            let settings = scanner.get_scanner_settings().await;
            assert!(settings.is_some());
        });
    }

    #[test]
    fn test_set_scanner_settings() {
        futures_executor::block_on(async {
            let resp = success_response(0x81);
            let mock = MockAsyncUart::with_responses(&resp);
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            let settings = ScannerSettings::default();
            let result = scanner.set_scanner_settings(settings).await;
            assert!(result);
        });
    }

    #[test]
    fn test_release_returns_uart() {
        let mock = MockAsyncUart::new();
        let scanner = Gm65ScannerAsync::with_default_config(mock);
        let _mock = scanner.release();
    }

    #[test]
    fn test_into_parts() {
        let mock = MockAsyncUart::new();
        let scanner = Gm65ScannerAsync::with_default_config(mock);
        let (_uart, state, initialized, model) = scanner.into_parts();
        assert_eq!(state, ScannerState::Uninitialized);
        assert!(!initialized);
        assert_eq!(model, ScannerModel::Unknown);
    }

    #[test]
    fn test_cancel_scan() {
        let mock = MockAsyncUart::new();
        let mut scanner = Gm65ScannerAsync::with_default_config(mock);
        scanner.cancel_scan();
        assert!(matches!(
            scanner.state(),
            ScannerState::Error(ScannerError::Cancelled)
        ));
    }

    /// Baull-aware wrapper COMPOSING the existing mock (no re-implemented
    /// protocol): `dead` never responds (module absent at this baud),
    /// `live` carries the response sequences. The module speaks
    /// `module_baud` until the 2-byte baud register write flips it to
    /// 115200.
    struct BaudAwareMock {
        dead: MockAsyncUart,
        live: MockAsyncUart,
        baud: Rc<Cell<u32>>,
        module_baud: u32,
        module_at_115200: Rc<Cell<bool>>,
    }

    impl BaudAwareMock {
        fn active(&mut self) -> &mut MockAsyncUart {
            let responds = (self.baud.get() == self.module_baud && !self.module_at_115200.get())
                || (self.baud.get() == 115200 && self.module_at_115200.get());
            if responds {
                &mut self.live
            } else {
                &mut self.dead
            }
        }
    }

    impl crate::driver::BaudSwitch for BaudAwareMock {
        fn set_baud(&mut self, baud: u32) -> bool {
            self.baud.set(baud);
            true
        }
    }

    impl Clone for BaudAwareMock {
        fn clone(&self) -> Self {
            Self {
                dead: self.dead.clone(),
                live: self.live.clone(),
                baud: Rc::clone(&self.baud),
                module_baud: self.module_baud,
                module_at_115200: Rc::clone(&self.module_at_115200),
            }
        }
    }

    impl embedded_io_async::ErrorType for BaudAwareMock {
        type Error = embedded_io_async::ErrorKind;
    }

    impl embedded_io_async::Read for BaudAwareMock {
        async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
            self.active().read(buf).await
        }
    }

    impl embedded_io_async::Write for BaudAwareMock {
        async fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
            // 2-byte set command for the baud register (7E 00 08 02 00 2A
            // 1A 00 AB CD): the module switches to 115200 immediately.
            if buf.len() >= 10
                && buf[2] == 0x08
                && buf[3] == 0x02
                && buf[4] == 0x00
                && buf[5] == 0x2A
                && buf[6] == 0x1A
            {
                self.module_at_115200.set(true);
            }
            self.active().write(buf).await
        }

        async fn flush(&mut self) -> Result<(), Self::Error> {
            self.active().flush().await
        }

        async fn write_all(&mut self, buf: &[u8]) -> Result<(), Self::Error> {
            if buf.len() >= 10
                && buf[2] == 0x08
                && buf[3] == 0x02
                && buf[4] == 0x00
                && buf[5] == 0x2A
                && buf[6] == 0x1A
            {
                self.module_at_115200.set(true);
            }
            self.active().write_all(buf).await
        }
    }

    struct RecordingSwitch {
        baud: Rc<Cell<u32>>,
        calls: Rc<RefCell<Vec<u32>>>,
    }

    impl crate::driver::BaudSwitch for RecordingSwitch {
        fn set_baud(&mut self, baud: u32) -> bool {
            self.calls.borrow_mut().push(baud);
            self.baud.set(baud);
            true
        }
    }

    #[test]
    fn test_init_multi_baud_ladder() {
        futures_executor::block_on(async {
            let baud = Rc::new(Cell::new(115200u32));
            let module_at_115200 = Rc::new(Cell::new(false));
            let (b1, l1) = init_response_sequence();
            let (b2, l2) = init_response_sequence();
            let mut chunks: Vec<&[u8]> = Vec::new();
            for buf in [&b1[..l1], &b2[..l2]] {
                chunks.extend(buf.chunks(7));
            }
            let mock = BaudAwareMock {
                dead: MockAsyncUart::new(),
                live: MockAsyncUart::with_response_sequence(&chunks),
                baud: Rc::clone(&baud),
                module_baud: 9600,
                module_at_115200: Rc::clone(&module_at_115200),
            };
            let mock_clone = mock.clone();
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            let calls = Rc::new(RefCell::new(Vec::new()));
            let mut switch = RecordingSwitch {
                baud: Rc::clone(&baud),
                calls: Rc::clone(&calls),
            };
            // phase 1: init at 115200 against a dead module
            let first = scanner.init().await;
            assert_eq!(first, Err(ScannerError::NotDetected), "phase1 dead@115200");
            // phase 2: host down to 9600, init against the live module
            assert!(switch.set_baud(9600), "phase2 switch");
            use crate::driver::ScannerDriver as _;
            let ping_ok = scanner.ping().await;
            if !ping_ok {
                let liveq = mock_clone.live.inner.borrow();
                let deadq = mock_clone.dead.inner.borrow();
                let msg = format!(
                    "ping failed: baud={} m115200={} live(pending={} queue={} written={}) dead(written={})",
                    baud.get(), module_at_115200.get(),
                    liveq.pending_responses.len(), liveq.read_queue.len(), liveq.written.len(),
                    deadq.written.len());
                assert!(ping_ok, "{msg}");
            }
            let second = scanner.init().await;
            assert!(second.is_ok(), "phase2 init@9600 after ping: {second:?}");
            // phase 3: module to 115200, host follows, verify. The write's
            // ack is ADVISORY (it can arrive at the new rate the host
            // cannot hear yet) — assert the effect, not the ack.
            let _ = scanner.set_baud_115200().await;
            assert!(module_at_115200.get(), "phase3 flag");
            assert!(switch.set_baud(115200), "phase3 host baud");
            let third = scanner.init().await;
            assert!(third.is_ok(), "phase3 init@115200: {third:?}");
            assert_eq!(*calls.borrow(), vec![9600, 115200]);
        });
    }

    #[test]
    fn test_init_multi_baud_dead_module_restores_baud() {
        futures_executor::block_on(async {
            let baud = Rc::new(Cell::new(115200u32));
            let mock = BaudAwareMock {
                dead: MockAsyncUart::new(),
                live: MockAsyncUart::new(),
                baud: Rc::clone(&baud),
                module_baud: 9600,
                module_at_115200: Rc::new(Cell::new(false)),
            };
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            let calls = Rc::new(RefCell::new(Vec::new()));
            let mut switch = RecordingSwitch {
                baud: Rc::clone(&baud),
                calls: Rc::clone(&calls),
            };
            let result = scanner.init_multi_baud(&mut switch).await;
            assert_eq!(result, Err(ScannerError::NotDetected));
            // probed 9600 then 57600, restored 115200 (#107)
            assert_eq!(*calls.borrow(), vec![9600, 57600, 115200]);
            assert_eq!(baud.get(), 115200);
        });
    }

    #[test]
    fn test_find_baud_rate_pins_every_zone_code() {
        // Manual Appendix A/B zone-bit codes, NOT the set-register values:
        // 9600 answers 0x0139 while Bps9600.value() is 0x00 (#107).
        let cases: [(u16, BaudRate); 5] = [
            (0x0139, BaudRate::Bps9600),
            (0x009C, BaudRate::Bps19200),
            (0x004E, BaudRate::Bps38400),
            (0x0034, BaudRate::Bps57600),
            (0x001A, BaudRate::Bps115200),
        ];
        futures_executor::block_on(async {
            for (code, expected) in cases {
                let resp = [
                    0x02,
                    0x00,
                    0x00,
                    0x02,
                    (code & 0xFF) as u8,
                    (code >> 8) as u8,
                    0x00,
                    0x00,
                ];
                let mock = MockAsyncUart::with_responses(&resp);
                let mut scanner = Gm65ScannerAsync::with_default_config(mock);
                assert_eq!(
                    scanner.find_baud_rate().await,
                    Some(expected),
                    "zone code {code:#06x}"
                );
            }
            // Unknown code (1200) and garbage map to None.
            for code in [0x09C4u16, 0xDEAD] {
                let resp = [
                    0x02,
                    0x00,
                    0x00,
                    0x02,
                    (code & 0xFF) as u8,
                    (code >> 8) as u8,
                    0x00,
                    0x00,
                ];
                let mock = MockAsyncUart::with_responses(&resp);
                let mut scanner = Gm65ScannerAsync::with_default_config(mock);
                assert_eq!(scanner.find_baud_rate().await, None, "code {code:#06x}");
            }
        });
    }

    #[test]
    fn test_init_multi_baud_gm65_retained_at_57600() {
        futures_executor::block_on(async {
            let baud = Rc::new(Cell::new(115200u32));
            let module_at_115200 = Rc::new(Cell::new(false));
            let (b1, l1) = init_response_sequence();
            let (b2, l2) = init_response_sequence();
            let mut chunks: Vec<&[u8]> = Vec::new();
            for buf in [&b1[..l1], &b2[..l2]] {
                chunks.extend(buf.chunks(7));
            }
            let mock = BaudAwareMock {
                dead: MockAsyncUart::new(),
                live: MockAsyncUart::with_response_sequence(&chunks),
                baud: Rc::clone(&baud),
                module_baud: 57600,
                module_at_115200: Rc::clone(&module_at_115200),
            };
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            let calls = Rc::new(RefCell::new(Vec::new()));
            let mut switch = RecordingSwitch {
                baud: Rc::clone(&baud),
                calls: Rc::clone(&calls),
            };
            let result = scanner.init_multi_baud(&mut switch).await;
            assert_eq!(result, Ok(ScannerModel::Gm65));
            // 115200 dead -> 9600 dead -> 57600 answers -> land at 115200
            assert_eq!(*calls.borrow(), vec![9600, 57600, 115200]);
            assert!(module_at_115200.get());
            assert_eq!(baud.get(), 115200);
        });
    }

    #[test]
    fn test_init_scanner_multi_baud_gm65_retained_at_57600() {
        futures_executor::block_on(async {
            let baud = Rc::new(Cell::new(115200u32));
            let module_at_115200 = Rc::new(Cell::new(false));
            let (b1, l1) = init_response_sequence();
            let (b2, l2) = init_response_sequence();
            let mut chunks: Vec<&[u8]> = Vec::new();
            for buf in [&b1[..l1], &b2[..l2]] {
                chunks.extend(buf.chunks(7));
            }
            let mock = BaudAwareMock {
                dead: MockAsyncUart::new(),
                live: MockAsyncUart::with_response_sequence(&chunks),
                baud: Rc::clone(&baud),
                module_baud: 57600,
                module_at_115200: Rc::clone(&module_at_115200),
            };
            let (_, model) = crate::driver::baud::init_scanner_multi_baud(mock)
                .await
                .expect("ladder recovers the module left at 57600");
            assert_eq!(model, ScannerModel::Gm65);
            assert!(module_at_115200.get());
            assert_eq!(baud.get(), 115200);
        });
    }

    #[test]
    fn test_init_scanner_multi_baud_mid_ladder_fault_restores_baud() {
        // Codex P2 on #115: whichever way the probe-baud init fails —
        // a truncated response sequence or a corrupt frame at any
        // position — the returned error must leave the host at
        // operating baud. Sweeping every truncation and corruption
        // point pins the postcondition without hand-tuning a fixture
        // to the driver's internal command sequence.
        let (buf, len) = init_response_sequence();
        let frames: Vec<&[u8]> = (0..len).step_by(7).map(|i| &buf[i..i + 7]).collect();

        let mut scenarios: Vec<Vec<u8>> = Vec::new();
        for truncate_at in 0..=frames.len() {
            scenarios.push(
                frames[..truncate_at]
                    .iter()
                    .flat_map(|f| f.iter().copied())
                    .collect(),
            );
        }
        for pos in 0..frames.len() {
            let mut stream: Vec<u8> = frames.iter().flat_map(|f| f.iter().copied()).collect();
            stream[pos * 7 + 6] ^= 0xFF;
            scenarios.push(stream);
        }

        futures_executor::block_on(async {
            for (i, stream) in scenarios.iter().enumerate() {
                let baud = Rc::new(Cell::new(115200u32));
                let scripted: Vec<&[u8]> = stream.chunks(7).collect();
                let mock = BaudAwareMock {
                    dead: MockAsyncUart::new(),
                    live: MockAsyncUart::with_response_sequence(&scripted),
                    baud: Rc::clone(&baud),
                    module_baud: 9600,
                    module_at_115200: Rc::new(Cell::new(false)),
                };
                let _ = crate::driver::baud::init_scanner_multi_baud(mock).await;
                assert_eq!(
                    baud.get(),
                    115200,
                    "postcondition violated at scenario #{i}"
                );
            }
        });
    }

    #[test]
    fn test_crate_root_reexports_multi_baud_surface() {
        fn assert_baud_switch<T: crate::BaudSwitch>() {}
        assert_baud_switch::<crate::NoBaudSwitch>();
        assert_baud_switch::<BaudAwareMock>();
        // The advertised free functions resolve at the crate root (#108).
        let _ = &crate::init_scanner_multi_baud::<BaudAwareMock>;
    }

    #[test]
    fn test_init_scanner_multi_baud_error_returns_live_scanner_for_retry() {
        futures_executor::block_on(async {
            let baud = Rc::new(Cell::new(115200u32));
            let mock = BaudAwareMock {
                dead: MockAsyncUart::new(),
                live: MockAsyncUart::new(),
                baud: Rc::clone(&baud),
                module_baud: 9600,
                module_at_115200: Rc::new(Cell::new(false)),
            };
            let mut err = match crate::driver::baud::init_scanner_multi_baud(mock).await {
                Ok(_) => panic!("dead module must not init"),
                Err(e) => e,
            };
            assert_eq!(err.error, ScannerError::NotDetected);
            assert_eq!(baud.get(), 115200, "host restored to operating baud");

            // The scanner comes back with the error and can run the
            // ladder again (#108: callers keep a live handle to retry).
            let calls2 = Rc::new(RefCell::new(Vec::new()));
            let mut switch2 = RecordingSwitch {
                baud: Rc::clone(&baud),
                calls: Rc::clone(&calls2),
            };
            assert_eq!(
                err.scanner.init_multi_baud(&mut switch2).await,
                Err(ScannerError::NotDetected)
            );
            assert_eq!(*calls2.borrow(), vec![9600, 57600, 115200]);

            let (_uart, state, _data, _model) = err.scanner.into_parts();
            assert!(matches!(
                state,
                ScannerState::Error(ScannerError::NotDetected)
            ));
        });
    }

    #[test]
    fn test_init_success() {
        futures_executor::block_on(async {
            let (buf, len) = init_response_sequence();
            let chunks: Vec<&[u8]> = (0..len).step_by(7).map(|i| &buf[i..i + 7]).collect();
            let mock = MockAsyncUart::with_response_sequence(&chunks);
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            let result = scanner.init().await;
            assert!(result.is_ok());
            assert_eq!(result.unwrap(), ScannerModel::Gm65);
            assert_eq!(scanner.state(), ScannerState::Ready);
        });
    }

    #[test]
    fn test_init_not_detected() {
        futures_executor::block_on(async {
            let mock = MockAsyncUart::new();
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            let result = scanner.init().await;
            assert_eq!(result, Err(ScannerError::NotDetected));
            assert!(matches!(
                scanner.state(),
                ScannerState::Error(ScannerError::NotDetected)
            ));
        });
    }

    #[test]
    fn test_reinit_resets_state() {
        futures_executor::block_on(async {
            let (buf1, len1) = init_response_sequence();
            let (buf2, len2) = init_response_sequence();
            let chunks1: Vec<&[u8]> = (0..len1).step_by(7).map(|i| &buf1[i..i + 7]).collect();
            let chunks2: Vec<&[u8]> = (0..len2).step_by(7).map(|i| &buf2[i..i + 7]).collect();
            let mut all_chunks = chunks1;
            all_chunks.extend(chunks2);
            let mock = MockAsyncUart::with_response_sequence(&all_chunks);
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            assert!(scanner.init().await.is_ok());
            assert!(scanner.init().await.is_ok());
            assert_eq!(scanner.state(), ScannerState::Ready);
        });
    }

    #[test]
    fn test_trigger_scan_not_initialized() {
        futures_executor::block_on(async {
            let mock = MockAsyncUart::new();
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            let result = scanner.trigger_scan().await;
            assert_eq!(result, Err(ScannerError::NotInitialized));
        });
    }

    #[test]
    fn test_stop_scan_not_initialized() {
        futures_executor::block_on(async {
            let mock = MockAsyncUart::new();
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            assert!(!scanner.stop_scan().await);
        });
    }

    #[test]
    fn test_read_scan_reads_again_after_a_code_longer_than_the_buffer() {
        futures_executor::block_on(async {
            let (buf, len) = init_response_sequence();
            let chunks: Vec<&[u8]> = (0..len).step_by(7).map(|i| &buf[i..i + 7]).collect();
            let mock = MockAsyncUart::with_response_sequence(&chunks);
            let mut scanner = Gm65ScannerAsync::with_default_config(mock.clone());
            let _ = scanner.init().await.expect("the module answers");
            let mut too_long = vec![b'x'; crate::buffer::MAX_SCAN_SIZE + 10];
            too_long.extend_from_slice(b"\r\n");
            mock.inner
                .borrow_mut()
                .read_queue
                .extend_from_slice(&too_long);
            mock.inner
                .borrow_mut()
                .read_queue
                .extend_from_slice(b"hello\r\n");

            // the code the reader could not hold is said by `None`, once
            assert_eq!(scanner.read_scan().await, None);
            assert_eq!(scanner.overflows(), 1);
            // and the next code is read: the reader is not wedged on the full buffer
            assert_eq!(scanner.read_scan().await, Some(b"hello".to_vec()));
        });
    }

    #[test]
    fn test_read_scan_not_initialized() {
        futures_executor::block_on(async {
            let mock = MockAsyncUart::new();
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            assert_eq!(scanner.read_scan().await, None);
        });
    }

    #[test]
    fn test_trigger_and_stop_after_init() {
        futures_executor::block_on(async {
            let (buf, len) = init_response_sequence();
            let chunks: Vec<&[u8]> = (0..len).step_by(7).map(|i| &buf[i..i + 7]).collect();

            let trigger_resp = success_response(0x01);
            let stop_resp = success_response(0x00);

            let mut all_chunks = chunks;
            all_chunks.push(&trigger_resp);
            all_chunks.push(&stop_resp);

            let mock = MockAsyncUart::with_response_sequence(&all_chunks);
            let mut scanner = Gm65ScannerAsync::with_default_config(mock);
            assert!(scanner.init().await.is_ok());
            assert!(scanner.trigger_scan().await.is_ok());
            assert_eq!(scanner.state(), ScannerState::Scanning);
            assert!(scanner.stop_scan().await);
        });
    }
}
