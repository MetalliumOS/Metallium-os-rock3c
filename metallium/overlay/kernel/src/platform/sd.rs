// SPDX-License-Identifier: GPL-2.0-only
//! SD card (RK3566 SDMMC0 = `dwmmc@fe2b0000`, a DesignWare Mobile Storage Host): stage A, a read-only look at the state
//! U-Boot left it in (it read the kernel from this very card). Register names follow the DesignWare MSHC databook as
//! used in Linux's dw_mmc.h; clock selection from clk-rk3568.c (CLK_SDMMC0: CRU CLKSEL_CON(30) bits 10:8).
use crate::kprintln;
use core::ptr::read_volatile;

const SDMMC0: usize = 0xFE2B_0000;
const CRU: usize = 0xFDD2_0000;

fn rd(a: usize) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}

pub fn probe() {
    let b = SDMMC0;
    kprintln!("[sd] VERID={:#x} HCON={:#x} CTRL={:#x} PWREN={:#x} CLKDIV={:#x} CLKSRC={:#x} CLKENA={:#x}", rd(b + 0x6c), rd(b + 0x70), rd(b), rd(b + 4), rd(b + 8), rd(b + 0xc), rd(b + 0x10));
    kprintln!("[sd] CTYPE={:#x} (bit 0 = 4-bit bus) STATUS={:#x} CDETECT={:#x} (0 = card present) UHS_REG={:#x} FIFOTH={:#x} TMOUT={:#x}", rd(b + 0x18), rd(b + 0x48), rd(b + 0x50), rd(b + 0x74), rd(b + 0x4c), rd(b + 0x14));
    kprintln!("[sd] BMOD={:#x} RINTSTS={:#x} INTMASK={:#x} BLKSIZ={:#x} CARDTHRCTL={:#x}", rd(b + 0x80), rd(b + 0x44), rd(b + 0x24), rd(b + 0x1c), rd(b + 0x100));
    let sel = rd(CRU + 0x100 + 4 * 30) >> 8 & 7;
    kprintln!("[sd] CRU: CLKSEL_CON(30)={:#x} -> clk_sdmmc0 source {} ([xin24m, gpll_400m, gpll_300m, cpll_100m, cpll_50m, 750k]), CLKGATE_CON(15)={:#x}, SDMMC0_CON0={:#x} CON1={:#x}",
        rd(CRU + 0x100 + 4 * 30), sel, rd(CRU + 0x300 + 4 * 15), rd(CRU + 0x580), rd(CRU + 0x584));
}

use core::ptr::write_volatile;

fn wr(a: usize, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) };
}

fn now() -> u64 {
    let c: u64;
    unsafe { core::arch::asm!("mrs {}, cntpct_el0", out(reg) c, options(nomem, nostack)) };
    c
}

/// Send one command and wait for it to be accepted by the card. `flags` = the CMD register's bits above the index.
fn command(b: usize, index: u32, arg: u32, flags: u32) -> Result<(), u32> {
    wr(b + 0x44, 0xffff_ffff); // clear all interrupt status
    wr(b + 0x28, arg);
    wr(b + 0x2c, 1 << 31 | 1 << 29 | flags | index); // START_CMD | USE_HOLD_REG
    let end = now() + 24_000_000 / 2; // 500 ms
    loop {
        let s = rd(b + 0x44);
        if s & (1 << 2) != 0 {
            return if s & (1 << 8 | 1 << 6 | 1 << 1) != 0 { Err(s) } else { Ok(()) }; // CMD_DONE; RTO | RCRC | RE are errors
        }
        if now() > end {
            return Err(0xdead_0001);
        }
    }
}

/// Read one 512-byte sector (SDHC addressing) with the FIFO (no DMA). The card is assumed to be selected and in the
/// transfer state, as U-Boot left it.
pub fn read_sector(lba: u32, out: &mut [u8; 512]) -> Result<(), u32> {
    let b = SDMMC0;
    // the internal DMA engine was in use: switch to FIFO transfers, empty the FIFO
    wr(b, (rd(b) & !(1 << 25 | 1 << 5)) | 1 << 1 | 1 << 2); // no IDMAC / DMA, FIFO reset, DMA reset
    for _ in 0..10_000 {
        if rd(b) & (1 << 1) == 0 {
            break;
        }
    }
    wr(b + 0x1c, 512); // BLKSIZ
    wr(b + 0x20, 512); // BYTCNT
    // CMD17: READ_SINGLE_BLOCK, R1 response with CRC, data expected, wait for the previous transfer
    command(b, 17, lba, 1 << 6 | 1 << 8 | 1 << 9 | 1 << 13)?;
    let end = now() + 24_000_000; // 1 s
    let mut got = 0usize;
    loop {
        let s = rd(b + 0x44);
        if s & (1 << 7 | 1 << 9 | 1 << 13 | 1 << 15 | 1 << 12) != 0 {
            return Err(s); // data CRC, data read timeout, start-bit, end-bit or hardware-locked error
        }
        // words waiting in the FIFO (STATUS bits 29:17)
        let n = (rd(b + 0x48) >> 17 & 0x1fff) as usize;
        for _ in 0..n {
            if got < 512 {
                out[got..got + 4].copy_from_slice(&rd(b + 0x200).to_le_bytes());
                got += 4;
            } else {
                let _ = rd(b + 0x200);
            }
        }
        if s & (1 << 3) != 0 && got >= 512 {
            break; // DATA_OVER and everything read
        }
        if now() > end {
            return Err(0xdead_0002 | (got as u32) << 8);
        }
    }
    Ok(())
}

pub fn selftest() {
    let mut s = [0u8; 512];
    for lba in [0u32, 1] {
        match read_sector(lba, &mut s) {
            Ok(()) => {
                let sig = u16::from_le_bytes([s[510], s[511]]);
                kprintln!("[sd] sector {lba}: first bytes {:02x?} ... signature {sig:#x}, text {:?}", &s[..16], core::str::from_utf8(&s[..8]).unwrap_or("?"));
            }
            Err(e) => kprintln!("[sd] sector {lba}: read failed (status {e:#x}), RINTSTS={:#x} STATUS={:#x}", rd(SDMMC0 + 0x44), rd(SDMMC0 + 0x48)),
        }
    }
}
