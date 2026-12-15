//! Driver traits for GM65 scanner.
//!
//! Provides both sync (blocking) and async driver traits.

use super::types::{ScannerError, ScannerModel, ScannerState, ScannerStatus};

/// Blocking (synchronous) scanner driver trait.
///
/// Implement this trait for polling-based main loops that don't use
/// an async executor. All methods are blocking.
pub trait ScannerDriverSync {
    /// Initialize the scanner and detect model.
    /// Returns the detected model on success, or an error.
    #[must_use = "scanner must be initialized before use"]
    fn init(&mut self) -> Result<ScannerModel, ScannerError>;

    /// Ping the scanner to check communication.
    /// Returns true if the scanner responds.
    fn ping(&mut self) -> bool;

    /// Trigger a scan.
    /// Returns Ok(()) if the trigger command was sent successfully.
    #[must_use = "ignoring trigger result may leave scanner in wrong state"]
    fn trigger_scan(&mut self) -> Result<(), ScannerError>;

    /// Stop an ongoing scan.
    /// Returns true if the stop command was successful.
    fn stop_scan(&mut self) -> bool;

    /// Read scanned data (blocking).
    /// Leading leaked register-response frames are stripped before returning.
    /// Returns Some(data) if a complete scan was read, None on timeout.
    fn read_scan(&mut self) -> Option<alloc::vec::Vec<u8>>;

    /// Non-blocking incremental scan read.
    /// Drains all available bytes from the UART FIFO.
    /// Leading leaked register-response frames are stripped, matching `read_scan`.
    /// Returns Some(data) when a complete scan is received, None if UART is empty.
    /// As `Gm65Scanner` implements it, a UART error met during the poll is not
    /// reported either: it reads as an empty wire. `None` comes back, the error
    /// leaves the scanner's state as it was, and the bytes of that error are
    /// lost. `read_scan` does report it (`Error(UartError)`), and
    /// `a_uart_error_is_reported_by_read_scan_alone` in
    /// `tests/sim_scenarios/sync_scenarios.rs` pins this (2026-12-15).
    #[must_use]
    fn try_read_scan(&mut self) -> Option<alloc::vec::Vec<u8>>;

    /// Get the current scanner state.
    #[must_use]
    fn state(&self) -> ScannerState;

    /// Get the scanner status.
    fn status(&self) -> ScannerStatus;

    /// Check if scanned data is ready.
    #[must_use]
    fn data_ready(&self) -> bool;
}

/// Async scanner driver trait for executor-based firmware (embassy, etc.).
/// Futures are `?Send` for single-threaded embedded executors.
pub trait ScannerDriver {
    /// Initialize the scanner and detect model.
    /// Returns the detected model on success, or an error.
    #[must_use = "scanner must be initialized before use"]
    fn init(&mut self) -> impl core::future::Future<Output = Result<ScannerModel, ScannerError>>;

    /// Ping the scanner to check communication.
    /// Returns true if the scanner responds.
    fn ping(&mut self) -> impl core::future::Future<Output = bool>;

    /// Trigger a scan.
    /// Returns Ok(()) if the trigger command was sent successfully.
    #[must_use = "ignoring trigger result may leave scanner in wrong state"]
    fn trigger_scan(&mut self) -> impl core::future::Future<Output = Result<(), ScannerError>>;

    /// Stop an ongoing scan.
    /// Returns true if the stop command was successful.
    fn stop_scan(&mut self) -> impl core::future::Future<Output = bool>;

    /// Read scanned data (async).
    /// Leading leaked register-response frames are stripped before returning.
    /// Returns Some(data) if a complete scan was read, None on timeout.
    fn read_scan(&mut self) -> impl core::future::Future<Output = Option<alloc::vec::Vec<u8>>>;

    /// Get the current scanner state.
    #[must_use]
    fn state(&self) -> ScannerState;

    /// Get the scanner status.
    fn status(&self) -> ScannerStatus;

    /// Check if scanned data is ready.
    #[must_use]
    fn data_ready(&self) -> bool;
}
