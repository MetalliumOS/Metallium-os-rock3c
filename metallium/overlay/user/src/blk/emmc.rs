// SPDX-License-Identifier: GPL-2.0-only
//! eMMC access through the RK3566's SDHCI-compatible DesignWare controller (`sdhci@fe310000`), programmed-I/O transfers. U-Boot
//! boots from the eMMC and leaves the controller initialised (HS200, 8-bit bus) with the card selected, so, like the SD driver,
//! this one does not initialise anything: it issues READ/WRITE_MULTIPLE_BLOCK with the standard SDHCI registers (SD Host
//! Controller Simplified Specification: command register 0x0C/0x0E, buffer data port 0x20, interrupt status 0x30).
use core::ptr::{read_volatile, write_volatile};

const BLOCK_SIZE: usize = 0x04; // 16 bits; BLOCK_COUNT at 0x06
const ARGUMENT: usize = 0x08;
const TRANSFER_MODE: usize = 0x0c; // 16 bits; COMMAND at 0x0e
const BUFFER: usize = 0x20;
const PRESENT_STATE: usize = 0x24;
const INT_STATUS: usize = 0x30;

pub struct Emmc {
    b: usize,
}

fn counter() -> u64 {
    let c: u64;
    unsafe { core::arch::asm!("mrs {}, cntvct_el0", out(reg) c, options(nomem, nostack)) };
    c
}

impl Emmc {
    fn r32(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.b + off) as *const u32) }
    }
    fn w32(&self, off: usize, v: u32) {
        unsafe { write_volatile((self.b + off) as *mut u32, v) }
    }
    fn w16(&self, off: usize, v: u16) {
        unsafe { write_volatile((self.b + off) as *mut u16, v) }
    }

    /// `base` = where the controller's registers are mapped. Returns None if the first sector cannot be read as a GPT-protective
    /// MBR (no eMMC, or the controller is not in the state U-Boot leaves it in).
    pub fn new(base: usize) -> Option<Emmc> {
        let e = Emmc { b: base };
        let mut s = [0u8; 512];
        e.read(0, &mut s).ok()?;
        (s[510] == 0x55 && s[511] == 0xaa).then_some(e)
    }

    fn wait(&self, mask: u32, timeout_ticks: u64) -> Result<u32, u32> {
        let end = counter() + timeout_ticks;
        loop {
            let s = self.r32(INT_STATUS);
            if s & 0xffff_0000 != 0 && s & (1 << 15) != 0 {
                return Err(s); // error interrupt: the high half says which
            }
            if s & mask != 0 {
                return Ok(s);
            }
            if counter() > end {
                return Err(0xdead_0000);
            }
        }
    }

    /// Issue a command with a block transfer. `write`: data goes to the card. `data`: the buffer (length = blocks * 512).
    fn transfer(&self, lba: u32, buf: *mut u8, blocks: usize, write: bool) -> Result<(), u32> {
        // wait for the command and data lines to be free (the card may still be busy programming)
        let end = counter() + 48_000_000;
        while self.r32(PRESENT_STATE) & 0b11 != 0 {
            if counter() > end {
                return Err(0xdead_0010);
            }
        }
        self.w32(INT_STATUS, 0xffff_ffff);
        self.w32(BLOCK_SIZE, 512 | (blocks as u32) << 16); // block size, block count
        self.w32(ARGUMENT, lba);
        let multi = blocks > 1;
        // transfer mode: block count enable (bit 1), auto CMD12 for multiple blocks (bit 2), direction (bit 4: read), multi (bit 5)
        let mode: u32 = 1 << 1 | if multi { 1 << 5 | 1 << 2 } else { 0 } | if write { 0 } else { 1 << 4 };
        let index: u32 = match (write, multi) {
            (false, false) => 17,
            (false, true) => 18,
            (true, false) => 24,
            (true, true) => 25,
        };
        // command: index, data present (bit 5), CRC check (bit 3), index check (bit 4), 48-bit response (2)
        let cmd: u32 = index << 8 | 1 << 5 | 1 << 4 | 1 << 3 | 2;
        self.w32(TRANSFER_MODE, cmd << 16 | mode);
        self.wait(1, 12_000_000)?; // command complete
        self.w32(INT_STATUS, 1);
        for blk in 0..blocks {
            // buffer read ready (bit 5) / buffer write ready (bit 4)
            self.wait(if write { 1 << 4 } else { 1 << 5 }, 96_000_000)?;
            self.w32(INT_STATUS, if write { 1 << 4 } else { 1 << 5 });
            for w in 0..128 {
                let p = unsafe { buf.add(blk * 512 + w * 4) };
                if write {
                    let v = u32::from_le_bytes(unsafe { [*p, *p.add(1), *p.add(2), *p.add(3)] });
                    self.w32(BUFFER, v);
                } else {
                    let v = self.r32(BUFFER).to_le_bytes();
                    unsafe {
                        *p = v[0];
                        *p.add(1) = v[1];
                        *p.add(2) = v[2];
                        *p.add(3) = v[3];
                    }
                }
            }
        }
        self.wait(1 << 1, 96_000_000)?; // transfer complete
        self.w32(INT_STATUS, 1 << 1);
        Ok(())
    }

    fn recover(&self) {
        // software reset of the command and data lines (SOFT_RESET register at 0x2F: bits 1 and 2)
        unsafe { write_volatile((self.b + 0x2f) as *mut u8, 0b110) };
        for _ in 0..100_000 {
            if unsafe { read_volatile((self.b + 0x2f) as *const u8) } & 0b110 == 0 {
                break;
            }
        }
        self.w32(INT_STATUS, 0xffff_ffff);
    }

    pub fn read(&self, lba: u32, out: &mut [u8]) -> Result<(), u32> {
        let r = self.transfer(lba, out.as_mut_ptr(), out.len() / 512, false);
        if r.is_err() {
            self.recover();
        }
        r
    }

    pub fn write(&self, lba: u32, data: &[u8]) -> Result<(), u32> {
        let r = self.transfer(lba, data.as_ptr() as *mut u8, data.len() / 512, true);
        if r.is_err() {
            self.recover();
        }
        r
    }
}
