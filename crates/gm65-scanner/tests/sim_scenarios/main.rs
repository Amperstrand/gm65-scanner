//! The real drivers against the virtual module.
//!
//! Run from `crates/gm65-scanner`: `cargo test --features sim`. The module
//! is `gm65_scanner::sim`; every driver future runs on the virtual clock
//! through `sim::run`, so nothing here waits in real time.
//!
//! - `async_scenarios`: `Gm65ScannerAsync` through `embedded_io_async`.
//! - `sync_scenarios`: `Gm65Scanner` through `embedded-hal` 0.2.
//! - `parity`: one script through both.

mod async_scenarios;
mod parity;
mod support;
mod sync_scenarios;
