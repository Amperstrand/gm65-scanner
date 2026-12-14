//! A virtual GM65 module for host tests: the real drivers, no hardware, no
//! real time.
//!
//! Enable the `sim` feature (never in `default`; it turns on `std`):
//!
//! ```toml
//! [dev-dependencies]
//! gm65-scanner = { features = ["sim"] }
//! ```
//!
//! Then, in a test:
//!
//! - make a module with [`VirtualGm65::at_baud`] (or [`VirtualGm65::absent`]);
//! - give a driver its [`host_uart`](VirtualGm65::host_uart), which is an
//!   `embedded_io_async` `Read` + `Write` with the [`BaudSwitch`](crate::BaudSwitch)
//!   hook, or the same wire [blocking](HostUart::blocking) for
//!   [`Gm65Scanner`](crate::Gm65Scanner);
//! - run driver futures with [`run`], which drives them on a
//!   [`VirtualClock`] and finishes in no real time: a command that nobody
//!   answers costs two virtual seconds and none of ours;
//! - act on the module from the test: [`scan`](VirtualGm65::scan),
//!   [`inject_read_error`](VirtualGm65::inject_read_error), and the rest;
//! - look at what the module saw: [`host_bauds`](VirtualGm65::host_bauds),
//!   [`host_frames`](VirtualGm65::host_frames), [`missed_scans`](VirtualGm65::missed_scans).
//!
//! With `sim` on, this module provides the `embassy-time` driver, so the
//! program that enables it must not also enable `embassy-time/std` or
//! `embassy-time/mock-driver`, and must not define the driver itself: the
//! clock would be defined twice.
//!
//! The module is a model, not a module: what it does and does not do is on
//! [`VirtualGm65`]. It is not `no_std` and not thread-safe: a module and its
//! clock belong to the thread that runs the driver.

mod clock;
mod link;
mod module;

pub use clock::{run, VirtualClock};
pub use link::{BlockingHostUart, HostUart};
pub use module::{HostFrame, ReplyMode, VirtualGm65};
