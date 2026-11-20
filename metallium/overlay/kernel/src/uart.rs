// SPDX-License-Identifier: GPL-2.0-only
//! Polled serial output: the RK3566 debug UART (UART2 at 0xFE66_0000: a 16550-compatible DesignWare
//! UART, 32-bit registers 4 bytes apart; U-Boot has already set it to 1.5 Mbaud). Output goes through
//! the console lock, one whole line at a time, so concurrent printing cores never interleave
//! characters within a line.
use crate::sync::{SpinLock, R_CONSOLE};
use core::fmt::{self, Write};
use core::ptr::{read_volatile, write_volatile};

const UART0: *mut u32 = 0xFE66_0000 as *mut u32;
const THR: usize = 0; // transmit holding register
const LSR: usize = 5; // line status register (offset 0x14)
const LSR_THRE: u32 = 1 << 5;

static CONSOLE: SpinLock<()> = SpinLock::new(());

fn putc(c: u8) {
    unsafe {
        while read_volatile(UART0.add(LSR)) & LSR_THRE == 0 {}
        write_volatile(UART0.add(THR), c as u32);
    }
}

struct Raw;

impl fmt::Write for Raw {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                putc(b'\r');
            }
            putc(b);
        }
        Ok(())
    }
}

/// Print one line (a newline is appended) under the console lock.
pub fn print(args: fmt::Arguments<'_>) {
    let _g = CONSOLE.lock(R_CONSOLE);
    let _ = Raw.write_fmt(args);
    let _ = Raw.write_str("\n");
}

/// Write raw user-supplied bytes (the LOG syscall) as one unit.
pub fn write_bytes(bytes: &[u8]) {
    let _g = CONSOLE.lock(R_CONSOLE);
    for &b in bytes {
        if b == b'\n' {
            putc(b'\r');
        }
        putc(b);
    }
}

/// For panics and fatal errors: no lock (the panicking core may hold any lock).
pub fn panic_print(args: fmt::Arguments<'_>) {
    let _ = Raw.write_fmt(args);
    let _ = Raw.write_str("\n");
}

/// One raw byte out, without the console lock (used by the serial hand-over).
pub fn putc_raw(c: u8) {
    putc(c);
}

/// Wait until everything written has left the transmitter (line status: transmitter empty, bit 6).
pub fn flush() {
    unsafe { while read_volatile(UART0.add(LSR)) & (1 << 6) == 0 {} }
}

/// A received byte, if one is waiting (the line status register's data-ready bit).
#[allow(dead_code)]
pub fn try_getc() -> Option<u8> {
    unsafe { (read_volatile(UART0.add(LSR)) & 1 != 0).then(|| read_volatile(UART0) as u8) }
}

/// UART2's interrupt: SPI 118 = INTID 150 (RK3566 device tree).
pub const IRQ: u32 = 32 + 118;
static CTRL_R: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Development aid: three Ctrl-R (0x12) bytes in a row on the serial line reset the board through PSCI, so
/// `scripts/metallium-load.py --reset` can restart a running kernel without anyone touching the power.
pub fn enable_rx_reset() {
    crate::gic::configure_spi(IRQ);
    unsafe { write_volatile(UART0.add(1), 1) }; // IER: received-data-available interrupt
    crate::gic::enable(IRQ);
}

/// The receive interrupt: drain the FIFO and look for the reset sequence.
pub fn on_rx_irq() {
    use core::sync::atomic::Ordering;
    while let Some(b) = try_getc() {
        let n = if b == 0x12 { CTRL_R.fetch_add(1, Ordering::Relaxed) + 1 } else { CTRL_R.store(0, Ordering::Relaxed); 0 };
        if n >= 3 {
            panic_print(format_args!("[kernel] reset requested on the serial line"));
            crate::frame::cpu::psci_power(true);
        }
    }
}

#[macro_export]
macro_rules! kprintln {
    ($($a:tt)*) => {
        $crate::uart::print(format_args!($($a)*))
    };
}
