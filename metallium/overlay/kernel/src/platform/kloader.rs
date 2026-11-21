// SPDX-License-Identifier: GPL-2.0-only
//! Development hand-over: for a few hundred milliseconds after it starts, the kernel listens on the debug UART for a new
//! kernel image: protocol 2 (`kloader_proto.rs`: numbered, checksummed chunks, resends, zero runs; what `scripts/metallium-load.py` speaks to a kernel that prints "(v2)"), or the
//! old protocol 1 of `loader/loader.S` ("MLDR", size, checksum, payload, an acknowledgement 'K' per 512 bytes), which a kernel without v2 on the card still needs.
//! If one arrives it is loaded to a free RAM area and entered with the MMU off, exactly as the bootloader would; otherwise
//! boot continues. The same SD card image is therefore both the standalone system and the development target.
use super::kloader_proto::{Event, Receiver, Sink, KIND_DISK, KIND_KERNEL};
use crate::kprintln;
use core::arch::{asm, global_asm};

const LOAD: usize = 0x0400_0000; // 64 MiB: below the kernel's RAM (0x2000_0000+), above U-Boot's early data, below the DTB (0x0830_0000)
const MAX_SIZE: usize = 32 << 20; // 64 MiB .. 96 MiB: well clear of the DTB at 0x0830_0000 (131 MiB)
const WINDOW_MS: u64 = 400;

fn counter() -> u64 {
    let c: u64;
    unsafe { asm!("mrs {}, cntpct_el0", out(reg) c, options(nomem, nostack)) };
    c
}
fn freq() -> u64 {
    let f: u64;
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) f, options(nomem, nostack)) };
    f
}

/// A byte from the UART within `ms` milliseconds.
fn getc(ms: u64) -> Option<u8> {
    let end = counter() + freq() / 1000 * ms;
    loop {
        if let Some(b) = crate::uart::try_getc() {
            return Some(b);
        }
        if counter() >= end {
            return None;
        }
    }
}

fn get_u32() -> Option<u32> {
    let mut v = 0u32;
    for i in 0..4 {
        v |= (getc(1000)? as u32) << (8 * i);
    }
    Some(v)
}

global_asm!(
    ".global kloader_enter",
    "kloader_enter:",          // x0 = entry address, x1 = device tree pointer
    "mov x9, x0",
    "mov x0, x1",
    "mrs x2, sctlr_el1",
    "bic x2, x2, #(1 << 0)",   // MMU off
    "bic x2, x2, #(1 << 2)",   // data cache off
    "bic x2, x2, #(1 << 12)",  // instruction cache off
    "msr sctlr_el1, x2",
    "isb",
    "ic iallu",
    "dsb sy",
    "isb",
    "mov x1, xzr",
    "mov x2, xzr",
    "mov x3, xzr",
    "br x9",
);

extern "C" {
    fn kloader_enter(entry: usize, dtb: usize) -> !;
}

/// Receive `size` bytes to `dst`, acknowledging every 512 ('K'); whether it arrived whole and with the right sum.
fn receive(dst: usize, size: usize, sum: u32) -> bool {
    let mut got = 0usize;
    let mut csum = 0u32;
    while got < size {
        let Some(b) = getc(1000) else {
            kprintln!("[kloader] transfer stalled at {got} of {size} bytes: continuing to boot");
            return false;
        };
        unsafe { core::ptr::write_volatile((dst + got) as *mut u8, b) };
        csum = csum.wrapping_add(b as u32);
        got += 1;
        if got % 512 == 0 || got == size {
            crate::uart::putc_raw(b'K');
        }
    }
    if csum != sum {
        kprintln!("[kloader] BAD checksum");
        return false;
    }
    true
}

/// A disk image sent first ("MDSK", size, checksum, payload) is kept for the kernel that follows.
const MAX_DISK: usize = 24 << 20; // 0x0600_1000 + 24 MiB stays below the device tree at 0x0830_0000

/// Where protocol 2 puts what it receives: a disk image at the serial-disk area, a kernel at `LOAD`.
struct Memory {
    dst: usize,
}

impl Sink for Memory {
    fn begin(&mut self, kind: u8, size: usize) -> bool {
        self.dst = match kind {
            KIND_DISK if size <= MAX_DISK => crate::platform::fdt::SERIAL_DISK_REC + 0x1000,
            KIND_KERNEL if size <= MAX_SIZE => LOAD,
            _ => return false,
        };
        true
    }
    fn data(&mut self, offset: usize, bytes: &[u8]) {
        // SAFETY: `begin` accepted a transfer of at most `MAX_DISK` / `MAX_SIZE` bytes to `dst`, an area below the kernel's RAM that nothing else uses at this point of the boot;
        // the receiver only stores chunks that lie inside the size it was told.
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), (self.dst + offset) as *mut u8, bytes.len()) };
    }
    fn zero(&mut self, offset: usize, len: usize) {
        // SAFETY: as above.
        unsafe { core::ptr::write_bytes((self.dst + offset) as *mut u8, 0, len) };
    }
    fn reply(&mut self, bytes: &[u8]) {
        for &b in bytes {
            crate::uart::putc_raw(b);
        }
    }
}

/// The size of the transfer the receiver just finished.
fn rx_size(rx: &Receiver) -> usize {
    rx.size()
}

/// Listen for a kernel on the serial line (optionally after a disk image); returns if none comes.
pub fn wait() {
    kprintln!("[kloader] listening for a serial kernel (v2) for {WINDOW_MS} ms");
    let mut end = counter() + freq() / 1000 * WINDOW_MS;
    let mut shift = 0u32;
    let mut rx = Receiver::new();
    let mut mem = Memory { dst: 0 };
    loop {
        if counter() >= end {
            return;
        }
        let Some(b) = getc(10) else { continue };
        // protocol 2: bytes go to the receiver; while a transfer is under way (or a frame half read) every byte keeps the listener waiting, a pause of 30 s ends it
        match rx.feed(b, &mut mem) {
            Event::Began => {}
            Event::Finished { kind, ok } => {
                if !ok {
                    kprintln!("[kloader] the checksum of the whole transfer did not match: nothing is used");
                } else if kind == KIND_DISK {
                    let size = crate::platform::fdt::SERIAL_DISK_REC;
                    let len = rx_size(&rx);
                    // SAFETY: the serial-disk record is two words at the start of the area the disk was just stored in (`Memory::begin`).
                    unsafe {
                        core::ptr::write_volatile((size + 8) as *mut u64, len as u64);
                        core::ptr::write_volatile(size as *mut u64, crate::platform::fdt::SERIAL_DISK_MAGIC);
                    }
                    crate::cache::clean(size, len + 0x1000);
                    kprintln!("[kloader] disk image of {len} bytes kept");
                } else {
                    kprintln!("[kloader] OK (v2): entering the new kernel");
                    crate::uart::flush();
                    let len = rx_size(&rx);
                    crate::cache::clean(LOAD, len);
                    let dtb = crate::platform::fdt::blob().unwrap_or(0);
                    // SAFETY: the kernel image was stored at `LOAD` in full and its total checksum matched; `kloader_enter` turns the MMU off and jumps to it with the device tree.
                    unsafe { kloader_enter(LOAD, dtb) }
                }
            }
            Event::Nothing => {}
        }
        if rx.in_transfer() {
            end = counter() + freq() * 30;
            continue;
        }
        shift = shift << 8 | b as u32;
        if shift == 0x4d44_534b {
            // "MDSK" (protocol 1): a disk image, then wait (a little longer) for the kernel
            let (Some(size), Some(sum)) = (get_u32(), get_u32()) else { return };
            let size = size as usize;
            if size == 0 || size > MAX_DISK {
                kprintln!("[kloader] refusing a {size}-byte disk");
                return;
            }
            let data = crate::platform::fdt::SERIAL_DISK_REC + 0x1000;
            if !receive(data, size, sum) {
                return;
            }
            unsafe {
                core::ptr::write_volatile((crate::platform::fdt::SERIAL_DISK_REC + 8) as *mut u64, size as u64);
                core::ptr::write_volatile(crate::platform::fdt::SERIAL_DISK_REC as *mut u64, crate::platform::fdt::SERIAL_DISK_MAGIC);
            }
            crate::cache::clean(crate::platform::fdt::SERIAL_DISK_REC, size + 0x1000);
            kprintln!("[kloader] disk image of {size} bytes kept");
            shift = 0;
            end = counter() + freq() * 10;
            continue;
        }
        if shift == 0x4d4c_4452 {
            break; // "MLDR" (protocol 1)
        }
    }
    let (Some(size), Some(sum)) = (get_u32(), get_u32()) else { return };
    let size = size as usize;
    if size == 0 || size > MAX_SIZE {
        kprintln!("[kloader] refusing a {size}-byte kernel");
        return;
    }
    if !receive(LOAD, size, sum) {
        return;
    }
    kprintln!("[kloader] OK: entering the new kernel");
    crate::uart::flush();
    crate::cache::clean(LOAD, size);
    // the device tree pointer U-Boot handed over (saved by boot.S), so the new kernel finds its initrd
    let dtb = crate::platform::fdt::blob().unwrap_or(0);
    unsafe { kloader_enter(LOAD, dtb) }
}
