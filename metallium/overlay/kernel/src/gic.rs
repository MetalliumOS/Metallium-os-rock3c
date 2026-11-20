// SPDX-License-Identifier: GPL-2.0-only
//! GICv3 on the RK3566: distributor at 0xFD40_0000, one 128 KiB redistributor frame pair per core
//! from 0xFD46_0000 (core n at + n * 0x20000), CPU interface through system registers (ICC_*).
//! Written from the Arm GICv3/v4 Architecture Specification (IHI 0069); the addresses are from
//! the RK3566 device tree. Only non-secure Group 1 interrupts are used (BL31 owns Group 0).
use core::arch::asm;
use core::ptr::{read_volatile, write_volatile};

const GICD: usize = 0xFD40_0000;
const GICR: usize = 0xFD46_0000;
const RD_STRIDE: usize = 0x2_0000;
const SGI_FRAME: usize = 0x1_0000;

// distributor registers
const GICD_CTLR: usize = 0x0000;
const GICD_IGROUPR: usize = 0x0080;
const GICD_ISENABLER: usize = 0x0100;
const GICD_ICENABLER: usize = 0x0180;
const GICD_IPRIORITYR: usize = 0x0400;
const GICD_ICFGR: usize = 0x0C00;
const GICD_IROUTER: usize = 0x6000;
// redistributor registers
const GICR_WAKER: usize = 0x0014;
const GICR_IGROUPR0: usize = SGI_FRAME + 0x0080;
const GICR_ISENABLER0: usize = SGI_FRAME + 0x0100;
const GICR_ICENABLER0: usize = SGI_FRAME + 0x0180;
const GICR_IPRIORITYR: usize = SGI_FRAME + 0x0400;

fn r32(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}
fn w32(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) };
}
fn w8(addr: usize, v: u8) {
    unsafe { write_volatile(addr as *mut u8, v) };
}
fn w64(addr: usize, v: u64) {
    unsafe { write_volatile(addr as *mut u64, v) };
}

fn rd(core: usize) -> usize {
    GICR + core * RD_STRIDE
}

/// Wait for a register-write-pending bit (GICD_CTLR.RWP, bit 31) to clear.
fn wait_rwp() {
    for _ in 0..1_000_000 {
        if r32(GICD + GICD_CTLR) & (1 << 31) == 0 {
            return;
        }
    }
}

/// Distributor: once, on the boot core. Affinity routing on, Group 1 non-secure enabled.
pub fn init_dist() {
    w32(GICD + GICD_CTLR, (1 << 4) | (1 << 1)); // ARE_NS | EnableGrp1NS
    wait_rwp();
}

/// Redistributor and CPU interface: on every core.
pub fn init_cpu() {
    let core = crate::smp::cpu_id();
    let r = rd(core);
    // wake the redistributor: clear ProcessorSleep, wait for ChildrenAsleep to clear
    w32(r + GICR_WAKER, r32(r + GICR_WAKER) & !(1 << 1));
    for _ in 0..1_000_000 {
        if r32(r + GICR_WAKER) & (1 << 2) == 0 {
            break;
        }
    }
    w32(r + GICR_IGROUPR0, 0xFFFF_FFFF); // SGIs and PPIs: Group 1
    for i in 0..32 {
        w8(r + GICR_IPRIORITYR + i, 0x80);
    }
    w32(r + GICR_ISENABLER0, 0xFFFF | 1 << 30); // SGIs 0..15 + the physical timer PPI (id 30)
    unsafe {
        asm!(
            "msr S3_0_C12_C12_5, {one}", // ICC_SRE_EL1.SRE = 1: system-register interface
            "isb",
            "msr S3_0_C4_C6_0, {ff}",    // ICC_PMR_EL1 = 0xFF: every priority is signalled
            "msr S3_0_C12_C12_3, xzr",   // ICC_BPR1_EL1 = 0
            "msr S3_0_C12_C12_4, xzr",   // ICC_CTLR_EL1: EOImode 0 (EOIR drops priority and deactivates)
            "msr S3_0_C12_C12_7, {one}", // ICC_IGRPEN1_EL1 = 1: enable Group 1
            "isb",
            one = in(reg) 1u64, ff = in(reg) 0xFFu64,
        );
    }
}

/// Inter-processor interrupt: SGI `id` to exactly the cores in `mask` (core n has MPIDR Aff1 = n).
pub fn send_sgi_to(mask: u32, id: u32) {
    for core in 0..8u64 {
        if mask & (1 << core) != 0 {
            let v = (id as u64) << 24 | core << 16 | 1; // INTID | Aff1 | TargetList = Aff0 0
            unsafe { asm!("msr S3_0_C12_C11_5, {v}", "isb", v = in(reg) v) }; // ICC_SGI1R_EL1
        }
    }
}

pub fn enable(id: u32) {
    if id < 32 {
        w32(rd(crate::smp::cpu_id()) + GICR_ISENABLER0, 1 << id);
    } else {
        w32(GICD + GICD_ISENABLER + 4 * (id as usize / 32), 1 << (id % 32));
    }
}

pub fn disable(id: u32) {
    if id < 32 {
        w32(rd(crate::smp::cpu_id()) + GICR_ICENABLER0, 1 << id);
    } else {
        w32(GICD + GICD_ICENABLER + 4 * (id as usize / 32), 1 << (id % 32));
        wait_rwp();
    }
}

/// Route an SPI to core 0 (affinity 0.0.0.0) at a fixed priority, as Group 1; the line stays disabled.
pub fn configure_spi(id: u32) {
    disable(id);
    let g = GICD + GICD_IGROUPR + 4 * (id as usize / 32);
    w32(g, r32(g) | 1 << (id % 32));
    w8(GICD + GICD_IPRIORITYR + id as usize, 0x80);
    w64(GICD + GICD_IROUTER + 8 * id as usize, 0);
}

/// Raise an interrupt above the default device priority (smaller number = more urgent), so when
/// it is pending together with a device's interrupt it is taken first.
pub fn set_urgent(id: u32) {
    if id < 32 {
        w8(rd(crate::smp::cpu_id()) + GICR_IPRIORITYR + id as usize, 0x40);
    } else {
        w8(GICD + GICD_IPRIORITYR + id as usize, 0x40);
    }
}

/// Make an SPI edge-triggered (GICD_ICFGR: two bits per interrupt, the upper one selects edge).
pub fn set_edge(id: u32) {
    let reg = GICD + GICD_ICFGR + 4 * (id as usize / 16);
    w32(reg, r32(reg) | 2 << (2 * (id % 16)));
}

/// Acknowledge the highest-priority pending interrupt (ICC_IAR1_EL1); 1020..1023 mean none/spurious.
pub fn ack() -> u32 {
    let v: u64;
    unsafe { asm!("mrs {}, S3_0_C12_C12_0", out(reg) v, options(nomem, nostack)) };
    v as u32
}

pub fn eoi(iar: u32) {
    unsafe { asm!("msr S3_0_C12_C12_1, {}", "isb", in(reg) iar as u64, options(nomem, nostack)) }; // ICC_EOIR1_EL1
}
