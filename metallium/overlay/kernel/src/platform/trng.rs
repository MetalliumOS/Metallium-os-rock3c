// SPDX-License-Identifier: GPL-2.0-only
//! The RK3566's true random number generator (`rng@fe388000`, Linux drivers/char/hw_random/rockchip-rng.c, RK3568 TRM part 2
//! section 5.4.1): a ring-oscillator sampler that fills 256 bits at a time. Its raw bits are only about 87 % FIPS-clean, so
//! callers condition them (see `platform::bytes`). No locks, no atomics: this runs with the MMU off (KASLR) as well as on.
use core::ptr::{read_volatile, write_volatile};

const TRNG: usize = 0xFE38_8000;
const CRU: usize = 0xFDD2_0000;

fn rd(a: usize) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}
fn wr(a: usize, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}
fn now() -> u64 {
    let c: u64;
    unsafe { core::arch::asm!("mrs {}, cntpct_el0", out(reg) c, options(nomem, nostack)) };
    c
}

/// Clocks on, resets released, oscillator enabled (idempotent: safe to call before every read).
fn enable() {
    wr(CRU + 0x300 + 4 * 9, 0xc00 << 16); // CLKGATE_CON(9) bits 10, 11 (hclk_trng_ns, clk_trng_ns) = 0: running
    wr(CRU + 0x400 + 4 * 6, 0x3000 << 16); // SOFTRST_CON(6) bits 12, 13 (SRST_H_TRNG_NS, SRST_TRNG_NS) = 0: out of reset
    wr(TRNG + 0x404, 1000); // RNG_SAMPLE_CNT: one ring-oscillator bit every 1000 clocks (Linux's quality/speed trade-off)
    wr(TRNG + 0x400, 0xffff_0000 | 0x30 | 0x02); // RNG_CTL (high half = write mask): 256-bit output, oscillator speed 0, enable
}

/// 32 raw random bytes, or None if the generator does not answer within 10 ms.
pub fn read(out: &mut [u8; 32]) -> bool {
    enable();
    wr(TRNG + 0x400, 0x0001_0001); // START (bit 0), with its write-mask bit
    let end = now() + 240_000; // 10 ms at 24 MHz
    while rd(TRNG + 0x400) & 1 != 0 {
        if now() > end {
            return false;
        }
    }
    for i in 0..8 {
        out[4 * i..4 * i + 4].copy_from_slice(&rd(TRNG + 0x410 + 4 * i).to_le_bytes());
    }
    true
}

/// Health check on raw output: 8 reads must not repeat and their 2048 bits must be roughly balanced (expected 1024 ones, standard
/// deviation 22.6; the window is +-7 sigma, wide enough that only a stuck or badly biased source fails). Returns
/// (ones, distinct blocks, ok), or None if the generator does not answer.
pub fn health() -> Option<(u32, usize, bool)> {
    let mut blocks = [[0u8; 32]; 8];
    for b in blocks.iter_mut() {
        if !read(b) {
            return None;
        }
    }
    let ones: u32 = blocks.iter().flatten().map(|b| b.count_ones()).sum();
    let distinct = (0..8).filter(|&i| (0..i).all(|j| blocks[j] != blocks[i])).count();
    Some((ones, distinct, distinct == 8 && (866..=1182).contains(&ones)))
}
