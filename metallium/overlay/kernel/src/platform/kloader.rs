// SPDX-License-Identifier: GPL-2.0-only
//! Development hand-over: for a few hundred milliseconds after it starts, the kernel listens on the debug UART for a new
//! kernel image (same protocol as `loader/loader.S`: "MLDR", size, checksum, payload, an acknowledgement 'K' per 512 bytes).
//! If one arrives it is loaded to a free RAM area and entered with the MMU off, exactly as the bootloader would; otherwise
//! boot continues. The same SD card image is therefore both the standalone system and the development target.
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

/// Listen for a kernel on the serial line (optionally after a disk image); returns if none comes.
pub fn wait() {
    kprintln!("[kloader] listening for a serial kernel for {WINDOW_MS} ms");
    let mut end = counter() + freq() / 1000 * WINDOW_MS;
    let mut shift = 0u32;
    loop {
        if counter() >= end {
            return;
        }
        let Some(b) = getc(10) else { continue };
        shift = shift << 8 | b as u32;
        if shift == 0x4d44_534b {
            // "MDSK": a disk image, then wait (a little longer) for the kernel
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
            break; // "MLDR"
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
