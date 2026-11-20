// SPDX-License-Identifier: GPL-2.0-only
//! SD card access through the RK3566's SDMMC0 (a DesignWare Mobile Storage Host), FIFO ("PIO") transfers. U-Boot read the
//! kernel from this card and leaves the card selected and in the transfer state with a 4-bit bus, so no card initialisation
//! is repeated here: the driver only lowers the bus clock to 25 MHz (default-speed rate, with time to spare for the FIFO)
//! and issues READ_MULTIPLE_BLOCK / WRITE_MULTIPLE_BLOCK. Register layout: the DesignWare MSHC databook as in Linux's dw_mmc.h.
use core::ptr::{read_volatile, write_volatile};

const CTRL: usize = 0x00;
const CLKDIV: usize = 0x08;
const CLKENA: usize = 0x10;
const BLKSIZ: usize = 0x1c;
const BYTCNT: usize = 0x20;
const CMDARG: usize = 0x28;
const CMD: usize = 0x2c;
const RINTSTS: usize = 0x44;
const STATUS: usize = 0x48;
const FIFO: usize = 0x200;

pub struct Sd {
    b: usize,
}

fn counter() -> u64 {
    let c: u64;
    unsafe { core::arch::asm!("mrs {}, cntvct_el0", out(reg) c, options(nomem, nostack)) };
    c
}

impl Sd {
    fn r(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.b + off) as *const u32) }
    }
    fn w(&self, off: usize, v: u32) {
        unsafe { write_volatile((self.b + off) as *mut u32, v) }
    }

    /// `base` = where the controller's registers are mapped.
    pub fn new(base: usize) -> Option<Sd> {
        let sd = Sd { b: base };
        if sd.r(0x50) & 1 != 0 {
            return None; // CDETECT: no card
        }
        // clock: 50 MHz source / (2 * 1) = 25 MHz. Stop the card clock, change the divider, restart (each step latched by an
        // "update clock" command)
        sd.update_clock();
        sd.w(CLKENA, 0);
        sd.update_clock();
        sd.w(CLKDIV, 1);
        sd.update_clock();
        sd.w(CLKENA, 0x10001);
        sd.update_clock();
        Some(sd)
    }

    fn update_clock(&self) {
        self.w(CMD, 1 << 31 | 1 << 29 | 1 << 21 | 1 << 13); // START | USE_HOLD_REG | UPDATE_CLOCK_ONLY | WAIT_PRVDATA_COMPLETE
        let end = counter() + 240_000; // 10 ms
        while self.r(CMD) & (1 << 31) != 0 && counter() < end {}
    }

    fn command(&self, index: u32, arg: u32, flags: u32) -> Result<(), u32> {
        self.w(RINTSTS, 0xffff_ffff);
        self.w(CMDARG, arg);
        self.w(CMD, 1 << 31 | 1 << 29 | flags | index);
        let end = counter() + 12_000_000; // 500 ms
        loop {
            let s = self.r(RINTSTS);
            if s & (1 << 2) != 0 {
                return if s & (1 << 8 | 1 << 6 | 1 << 1) != 0 { Err(s) } else { Ok(()) };
            }
            if counter() > end {
                return Err(0xdead_0001);
            }
        }
    }

    fn prepare(&self, bytes: usize) {
        // FIFO transfers: the internal DMA engine (U-Boot's) off, FIFO emptied
        self.w(CTRL, (self.r(CTRL) & !(1 << 25 | 1 << 5)) | 1 << 1 | 1 << 2);
        for _ in 0..100_000 {
            if self.r(CTRL) & (1 << 1) == 0 {
                break;
            }
        }
        self.w(BLKSIZ, 512);
        self.w(BYTCNT, bytes as u32);
    }

    fn abort(&self) {
        self.w(CTRL, self.r(CTRL) | 1 << 1); // FIFO reset
    }

    /// Read `out.len() / 512` sectors starting at `lba` (SDHC block addressing).
    pub fn read(&self, lba: u32, out: &mut [u8]) -> Result<(), u32> {
        let sectors = out.len() / 512;
        self.prepare(out.len());
        let multi = sectors > 1;
        // CMD17 / CMD18: R1 response with CRC, data expected, wait for the previous transfer; multi-block sends CMD12 itself
        let flags = 1 << 6 | 1 << 8 | 1 << 9 | 1 << 13 | if multi { 1 << 12 } else { 0 };
        self.command(if multi { 18 } else { 17 }, lba, flags)?;
        let end = counter() + 48_000_000; // 2 s
        let mut got = 0usize;
        loop {
            let s = self.r(RINTSTS);
            if s & (1 << 7 | 1 << 9 | 1 << 11 | 1 << 12 | 1 << 13 | 1 << 15) != 0 {
                self.abort();
                return Err(s);
            }
            let n = (self.r(STATUS) >> 17 & 0x1fff) as usize;
            for _ in 0..n {
                if got < out.len() {
                    out[got..got + 4].copy_from_slice(&self.r(FIFO).to_le_bytes());
                    got += 4;
                } else {
                    let _ = self.r(FIFO);
                }
            }
            if got >= out.len() && s & (1 << 3) != 0 {
                return Ok(());
            }
            if counter() > end {
                self.abort();
                return Err(0xdead_0002);
            }
        }
    }

    /// Write `data.len() / 512` sectors starting at `lba`; returns when the card has finished programming.
    pub fn write(&self, lba: u32, data: &[u8]) -> Result<(), u32> {
        let sectors = data.len() / 512;
        self.prepare(data.len());
        let multi = sectors > 1;
        // CMD24 / CMD25 (the WRITE bit, 10, is set)
        let flags = 1 << 6 | 1 << 8 | 1 << 9 | 1 << 10 | 1 << 13 | if multi { 1 << 12 } else { 0 };
        self.command(if multi { 25 } else { 24 }, lba, flags)?;
        let end = counter() + 96_000_000; // 4 s
        let mut put = 0usize;
        loop {
            let s = self.r(RINTSTS);
            if s & (1 << 7 | 1 << 9 | 1 << 11 | 1 << 12 | 1 << 13 | 1 << 15) != 0 {
                self.abort();
                return Err(s);
            }
            // room in the FIFO (256 words deep)
            let used = (self.r(STATUS) >> 17 & 0x1fff) as usize;
            for _ in 0..256usize.saturating_sub(used).min((data.len() - put) / 4) {
                self.w(FIFO, u32::from_le_bytes([data[put], data[put + 1], data[put + 2], data[put + 3]]));
                put += 4;
            }
            if put >= data.len() && s & (1 << 3) != 0 {
                break; // data over
            }
            if counter() > end {
                self.abort();
                return Err(0xdead_0003);
            }
        }
        // the card holds DAT0 low while it programs the block(s)
        let end = counter() + 48_000_000;
        while self.r(STATUS) & (1 << 9) != 0 {
            if counter() > end {
                return Err(0xdead_0004);
            }
        }
        Ok(())
    }
}
