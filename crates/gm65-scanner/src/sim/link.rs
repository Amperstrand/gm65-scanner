//! The host end of the wire to a [`VirtualGm65`](super::VirtualGm65).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::poll_fn;
use std::rc::Rc;
use std::task::{Poll, Waker};

use embedded_io_async::ErrorKind;

use crate::driver::BaudSwitch;

use super::module::Module;

/// What the two ends of one wire share.
#[derive(Debug)]
pub(crate) struct Wire {
    /// The module end.
    pub(crate) module: Module,
    /// The rate the host's UART runs at.
    pub(crate) host_baud: u32,
    /// Bytes on their way to the host, not yet read.
    to_host: VecDeque<u8>,
    /// The reader waiting for those bytes.
    read_waker: Option<Waker>,
    /// The error the host's next read reports.
    pub(crate) read_error: Option<ErrorKind>,
    /// Every baud the host asked for, in order.
    pub(crate) host_bauds: Vec<u32>,
    /// Bytes the host sent while the module could not hear them.
    pub(crate) unheard_bytes: usize,
    /// Codes the module decoded while the host listened at another rate.
    pub(crate) lost_codes: u32,
    /// A code to send once the host has found the wire empty this many more
    /// times (`VirtualGm65::scan_after_empty_polls`).
    pub(crate) late_code: Option<(u32, Vec<u8>)>,
    /// How many times the host read its UART and found nothing.
    pub(crate) empty_polls: u64,
}

impl Wire {
    pub(crate) fn new(module: Module) -> Self {
        Self {
            module,
            host_baud: super::module::OPERATING_BAUD,
            to_host: VecDeque::new(),
            read_waker: None,
            read_error: None,
            host_bauds: Vec::new(),
            unheard_bytes: 0,
            lost_codes: 0,
            late_code: None,
            empty_polls: 0,
        }
    }

    /// Whether the module hears the host and the host hears the module.
    fn line_open(&self) -> bool {
        self.module.present && self.host_baud == self.module.baud
    }

    pub(crate) fn unread_bytes(&self) -> usize {
        self.to_host.len()
    }

    /// The host sent these bytes.
    pub(crate) fn hear(&mut self, bytes: &[u8]) {
        if !self.line_open() {
            // Nothing answers a host at the wrong rate; the module forgets
            // whatever of a frame it had.
            self.module.forget_frame();
            self.unheard_bytes += bytes.len();
            return;
        }
        let mut reply = Vec::new();
        for &byte in bytes {
            self.module.hear(byte, &mut reply);
        }
        if !reply.is_empty() {
            self.to_host.extend(reply);
            self.wake_reader();
        }
    }

    /// The host moved its UART to `baud`.
    fn set_host_baud(&mut self, baud: u32) {
        self.host_baud = baud;
        self.host_bauds.push(baud);
        if !self.line_open() {
            self.module.forget_frame();
        }
    }

    /// The module decoded a code and sent these bytes. `false` when the host
    /// is listening at another rate and loses them.
    pub(crate) fn send_code(&mut self, bytes: &[u8]) -> bool {
        if !self.line_open() {
            self.lost_codes += 1;
            return false;
        }
        self.to_host.extend(bytes);
        self.wake_reader();
        true
    }

    fn wake_reader(&mut self) {
        if let Some(waker) = self.read_waker.take() {
            waker.wake();
        }
    }

    /// The module decodes `bytes` now and sends them, with an end of line
    /// when `with_eol`: what `VirtualGm65::scan` and its kin come to. `false`
    /// only when the decode engine is off; a host at another rate loses the
    /// bytes ([`Wire::lost_codes`]), and `true` is returned all the same.
    pub(crate) fn deliver(&mut self, bytes: &[u8], with_eol: bool) -> bool {
        if !self.module.engine_on() {
            self.module.missed_scans += 1;
            return false;
        }
        let mut sent = std::mem::take(&mut self.module.leak);
        sent.extend_from_slice(bytes);
        if with_eol {
            sent.extend_from_slice(b"\r\n");
        }
        self.send_code(&sent);
        true
    }

    /// Send the late code, if the host has found the wire empty as many times
    /// as was asked for: this read is the last of them.
    fn send_late_code(&mut self) {
        let Some((polls, code)) = self.late_code.take() else {
            return;
        };
        if polls > 1 {
            self.late_code = Some((polls - 1, code));
            return;
        }
        self.deliver(&code, true);
    }

    fn fill(&mut self, buf: &mut [u8]) -> usize {
        let mut n = 0;
        while n < buf.len() {
            let Some(byte) = self.to_host.pop_front() else {
                break;
            };
            buf[n] = byte;
            n += 1;
        }
        n
    }
}

/// The host end of the wire: what the async driver is given.
///
/// It implements `embedded_io_async::ErrorType`, `Read` and `Write`, and
/// [`BaudSwitch`]. A read with nothing on the wire stays pending until the
/// module answers, the module decodes a code, or a read error is injected
/// ([`VirtualGm65::inject_read_error`](super::VirtualGm65::inject_read_error)).
#[derive(Debug)]
pub struct HostUart(Rc<RefCell<Wire>>);

impl HostUart {
    pub(crate) fn new(wire: Rc<RefCell<Wire>>) -> Self {
        Self(wire)
    }

    /// The same wire, for the blocking driver: `embedded-hal` 0.2 `Read` and
    /// `Write`, plus [`BaudSwitch`].
    pub fn blocking(self) -> BlockingHostUart {
        BlockingHostUart(self)
    }
}

impl embedded_io_async::ErrorType for HostUart {
    type Error = ErrorKind;
}

impl embedded_io_async::Write for HostUart {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, ErrorKind> {
        self.0.borrow_mut().hear(buf);
        Ok(buf.len())
    }

    async fn flush(&mut self) -> Result<(), ErrorKind> {
        Ok(())
    }
}

impl embedded_io_async::Read for HostUart {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, ErrorKind> {
        if buf.is_empty() {
            return Ok(0);
        }
        poll_fn(|cx| {
            let mut wire = self.0.borrow_mut();
            if let Some(error) = wire.read_error.take() {
                return Poll::Ready(Err(error));
            }
            if wire.to_host.is_empty() {
                wire.read_waker = Some(cx.waker().clone());
                return Poll::Pending;
            }
            Poll::Ready(Ok(wire.fill(buf)))
        })
        .await
    }
}

impl BaudSwitch for HostUart {
    fn set_baud(&mut self, baud: u32) -> bool {
        self.0.borrow_mut().set_host_baud(baud);
        true
    }
}

/// The host end of the wire for [`crate::Gm65Scanner`]: `embedded-hal` 0.2
/// blocking `Read` and `Write`, plus [`BaudSwitch`].
///
/// Made by [`HostUart::blocking`]. A read with nothing waiting answers
/// `WouldBlock`; the blocking driver's own polling does the waiting. Each
/// such read is one of the module's
/// [`empty_polls`](super::VirtualGm65::empty_polls), its clock for a code
/// that arrives [`later`](super::VirtualGm65::scan_after_empty_polls).
#[derive(Debug)]
pub struct BlockingHostUart(HostUart);

impl embedded_hal_02::serial::Write<u8> for BlockingHostUart {
    type Error = ();

    fn write(&mut self, byte: u8) -> nb::Result<(), ()> {
        self.0 .0.borrow_mut().hear(&[byte]);
        Ok(())
    }

    fn flush(&mut self) -> nb::Result<(), ()> {
        Ok(())
    }
}

impl embedded_hal_02::serial::Read<u8> for BlockingHostUart {
    type Error = ();

    fn read(&mut self) -> nb::Result<u8, ()> {
        let mut wire = self.0 .0.borrow_mut();
        if wire.read_error.take().is_some() {
            return Err(nb::Error::Other(()));
        }
        if wire.to_host.is_empty() {
            wire.empty_polls += 1;
            wire.send_late_code();
        }
        wire.to_host.pop_front().ok_or(nb::Error::WouldBlock)
    }
}

impl BaudSwitch for BlockingHostUart {
    fn set_baud(&mut self, baud: u32) -> bool {
        self.0.set_baud(baud)
    }
}

#[cfg(test)]
mod tests {
    use std::task::Waker;

    use super::*;
    use crate::protocol::Register;
    use crate::sim::{run, VirtualGm65};
    use embedded_io_async::Read;
    use futures_executor::block_on;
    use std::future::Future;
    use std::pin::pin;
    use std::task::Context;

    fn scanning_module() -> VirtualGm65 {
        let module = VirtualGm65::at_baud(115200);
        module.set_register(Register::Settings, 0x92);
        module.set_register(Register::ScanEnable, 0x01);
        module
    }

    #[test]
    fn a_read_takes_what_the_module_sent_and_no_more() {
        let module = scanning_module();
        let mut uart = module.host_uart();
        assert!(module.scan(b"one"));
        let mut buf = [0u8; 16];
        let n = block_on(uart.read(&mut buf)).unwrap();
        assert_eq!(&buf[..n], b"one\r\n");
        // An empty buffer is not a read.
        assert_eq!(block_on(uart.read(&mut [])).unwrap(), 0);
    }

    #[test]
    fn a_read_stays_pending_until_the_module_sends() {
        let module = scanning_module();
        let mut uart = module.host_uart();
        let mut buf = [0u8; 16];
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let read = {
            let mut read = pin!(uart.read(&mut buf));
            assert!(read.as_mut().poll(&mut cx).is_pending());
            assert!(module.scan(b"late"));
            match read.as_mut().poll(&mut cx) {
                Poll::Ready(Ok(n)) => Some(n),
                _ => None,
            }
        };
        // The code is on the wire: the read is ready.
        let n = read.expect("the pending read completed");
        assert_eq!(&buf[..n], b"late\r\n");
    }

    #[test]
    fn an_injected_read_error_is_reported_once() {
        let module = scanning_module();
        let mut uart = module.host_uart();
        module.inject_read_error(ErrorKind::Other);
        assert!(matches!(
            block_on(uart.read(&mut [0u8; 4])),
            Err(ErrorKind::Other)
        ));
        assert!(module.scan(b"after"));
        let mut buf = [0u8; 8];
        assert_eq!(block_on(uart.read(&mut buf)).unwrap(), b"after\r\n".len());
        assert_eq!(&buf[..b"after\r\n".len()], b"after\r\n");
    }

    #[test]
    fn a_host_at_another_baud_is_not_heard_and_hears_nothing() {
        let module = VirtualGm65::at_baud(9600);
        let mut scanner = crate::Gm65ScannerAsync::with_default_config(module.host_uart());
        assert!(run(scanner.get_setting(Register::Timeout)).is_none());
        assert_eq!(module.unheard_bytes(), 9);
        assert_eq!(module.rejected_frames(), 0);
    }
}
