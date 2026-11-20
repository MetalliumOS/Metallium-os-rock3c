// SPDX-License-Identifier: GPL-2.0-only
//! The ROCK 3C's audio service (role 20): the RK3566's I2S0_8CH controller feeding the HDMI transmitter's audio input (the kernel set up the transmitter,
//! the clocks and the 12.288 MHz master clock at boot, see `display::audio_clocks`). The controller is the clock master: 48 kHz, 16 bit, two channels,
//! I2S format, one 32-bit FIFO word per stereo frame (left in the low half, right in the high half). The ring protocol and the client side are `audio.rs`.
use crate::audio::*;
use crate::*;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

const MMIO_VA: usize = 0x8020_0000;
const SVC_EP: u64 = 0;
const SVC_MMIO: u64 = 1;
const SVC_RING: u64 = 2;
const SVC_IRQ: u64 = 3;

// I2S0_8CH registers (rockchip_i2s_tdm.h)
const TXCR: usize = 0x00;
const CKR: usize = 0x08;
const TXFIFOLR: usize = 0x0c;
const DMACR: usize = 0x10;
const INTCR: usize = 0x14;
const XFER: usize = 0x1c;
const CLR: usize = 0x20;
const TXDR: usize = 0x24;
const CLKDIV: usize = 0x38;
const FIFO_FILL: u32 = 28; // fill the FIFO up to this many frames
const FIFO_THRESHOLD: u32 = 16; // interrupt when it holds this many or fewer

struct Regs(usize);
impl Regs {
    fn r(&self, o: usize) -> u32 {
        unsafe { read_volatile((self.0 + o) as *const u32) }
    }
    fn w(&self, o: usize, v: u32) {
        unsafe { write_volatile((self.0 + o) as *mut u32, v) }
    }
    fn level(&self) -> u32 {
        self.r(TXFIFOLR) & 0x3f
    }
    /// Master, I2S, 16 bit, two channels; LRCK = 64 BCLK, BCLK = MCLK / 4 (Linux rockchip_i2s_tdm_hw_params with mclk-fs 256).
    fn setup(&self) {
        self.w(XFER, 0);
        self.w(CLR, 1);
        for _ in 0..100 {
            if self.r(CLR) & 1 == 0 {
                break;
            }
            sleep_us(10);
        }
        self.w(CLKDIV, (self.r(CLKDIV) & !0xff) | 3);
        self.w(CKR, (self.r(CKR) & !(1 << 27 | 0xff)) | 63);
        self.w(TXCR, 15);
        self.w(DMACR, 0);
        self.w(INTCR, 0);
    }
    fn stop(&self) {
        self.w(INTCR, 0);
        self.w(XFER, 0);
        self.w(CLR, 1);
    }
}

pub fn audiod() -> ! {
    println!("[audio] service starting (I2S0 -> HDMI, {RATE} Hz stereo 16 bit)");
    if mem_map(SVC_MMIO, MMIO_VA, true) != 0 || mem_map(SVC_RING, RING_VA, true) != 0 {
        println!("[audio] mapping failed");
        exit(1)
    }
    let (regs, ring) = (Regs(va(MMIO_VA)), va(RING_VA));
    // a restarted service must not trust what a crashed predecessor left
    regs.stop();
    cset(ring, C_STATE, 0);
    cset(ring, C_READ, cget(ring, C_WRITE));
    cset(ring, C_FLUSH, 0);
    loop {
        // idle: wait for a kick (or for data that arrived while we were deciding to sleep)
        if cget(ring, C_READ) == cget(ring, C_WRITE) {
            let m = recv(SVC_EP);
            if m.is_call {
                reply([0, 0, 0]);
            }
        }
        play(&regs, ring);
    }
}

/// Play until the ring has been empty for a while, then go idle.
fn play(regs: &Regs, ring: usize) {
    regs.setup();
    cset(ring, C_STATE, 1);
    let mut started = false;
    let mut empty_since: Option<u64> = None;
    loop {
        if cget(ring, C_FLUSH) != 0 {
            cset(ring, C_READ, cget(ring, C_WRITE));
            cset(ring, C_FLUSH, 0);
            regs.w(CLR, 1);
        }
        // fill the FIFO from the ring
        let (mut r, w) = (cget(ring, C_READ), cget(ring, C_WRITE));
        fence(Ordering::SeqCst);
        let mut level = regs.level();
        while r != w && level < FIFO_FILL {
            regs.w(TXDR, unsafe { read_volatile(slot_ptr(ring, r)) });
            r = r.wrapping_add(1);
            level += 1;
        }
        cset(ring, C_READ, r);
        if !started && (level >= FIFO_THRESHOLD || (r == w && level > 0)) {
            regs.w(XFER, 1);
            started = true;
        }
        if r == w {
            // nothing queued: let the FIFO run dry, then go idle after a quiet moment
            if level == 0 {
                let now = ticks();
                if now.wrapping_sub(*empty_since.get_or_insert(now)) >= 20 {
                    break;
                }
            } else {
                empty_since = None;
            }
            sleep_us(1000);
            continue;
        }
        empty_since = None;
        // wait until the FIFO has room again
        regs.w(INTCR, 1 | (FIFO_THRESHOLD - 1) << 4);
        if irq_wait_timeout(SVC_IRQ, 2) != 0 {
            sleep_us(200);
        }
        if started && regs.level() == 0 {
            cset(ring, C_UNDERRUNS, cget(ring, C_UNDERRUNS).wrapping_add(1));
        }
    }
    regs.stop();
    cset(ring, C_STATE, 0);
    fence(Ordering::SeqCst);
}

