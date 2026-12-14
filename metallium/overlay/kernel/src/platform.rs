// SPDX-License-Identifier: GPL-2.0-only
//! Platform parameters for the ROCK 3C (RK3566). The QEMU build read these from `fw_cfg`; here
//! they are fixed for now. (Later: the RAM map comes from the device tree U-Boot passes in x0,
//! which sits at 0x0830_0000 on the board today and is not touched by the kernel.)
// The board's drivers are modules of this file (kernel/src/platform/*.rs): the general kernel never names them, it calls the hooks below.
pub mod display;
pub mod dwhdmi_regs;
pub mod fdt;
pub mod kloader;
pub mod kloader_proto;
pub mod net;
pub mod sd;
pub mod trng;
pub mod usb;
pub mod vop2_regs;

use crate::cap::{Kind, Rights, R_MAP, R_RECV, R_SEND, R_WRITE, R_INFO};
use crate::obj::*;
use crate::kprintln;
use crate::{irq, mem};
use core::sync::atomic::{AtomicU64, Ordering};

/// What the board manages as RAM, from the memory banks U-Boot put in the device tree (the ROCK 3C has 1, 2, 4 or 8 GB: the first bank is below the 4 GiB line, the rest above it, with
/// the peripherals between). The kernel's RAM span starts at `RAM_BASE` (what lies below is U-Boot's: its load buffers and the device tree) and the peripherals' window starts at
/// `DEVICE_START`: a bank is used only below it, so the top of the first bank (U-Boot itself lives there) is left alone, and the gap between the banks is a hole in the span.
const DEVICE_START: u64 = 0xC000_0000;

/// The `i`-th usable range: a bank cut to `RAM_BASE..DEVICE_START` (for a bank that starts below the window) or whole (above it).
fn usable_bank(i: usize) -> Option<(u64, u64)> {
    let mut seen = 0;
    for b in 0.. {
        let (start, end) = fdt::memory_bank(b)?;
        let (start, end) = (start.max(RAM_BASE as u64), if start < DEVICE_START { end.min(DEVICE_START) } else { end });
        if end > start && end - start >= 2 << 20 {
            if seen == i {
                return Some((start, end & !((2 << 20) - 1)));
            }
            seen += 1;
        }
    }
    None
}

/// The span of RAM from `RAM_BASE` to the end of the last usable bank; 256 MiB if the tree names no memory (the old behaviour).
pub fn ram_size() -> Option<u64> {
    let last = (0..).map_while(usable_bank).last();
    Some(last.map_or(256 << 20, |(_, end)| end - RAM_BASE as u64))
}

/// The gap between two usable banks is not RAM (it holds the peripherals' window and the rest of the first bank's address range).
pub fn ram_hole(i: usize) -> Option<(usize, usize)> {
    let a = usable_bank(i)?;
    let b = usable_bank(i + 1)?;
    Some((a.1 as usize, b.0 as usize))
}

/// The board's devices that do DMA use 32-bit addresses: their buffers come from below 4 GiB.
pub const DMA_LIMIT: usize = 0x1_0000_0000;

// ---- the machine's description (the general platform.rs documents each) ---------------------------------------------------------------
/// The device tree U-Boot passed in x0 is kept by `boot.S` (`dtb_ptr`, read by `fdt.rs`); it lies below the RAM the kernel manages, so nothing has to avoid it.
pub fn set_dtb(_addr: usize) {}

pub fn init_machine() {}

/// Where the tree is (0: none).
pub fn dtb_addr() -> usize {
    fdt::blob().unwrap_or(0)
}

/// The memory the tree occupies that the kernel could place itself over: none (it is below the managed RAM).
pub fn dtb_span() -> Option<(usize, usize)> {
    None
}

/// The RK3566 has four Cortex-A55 cores (MPIDR affinity level 1 = the core number).
pub fn cpu_count() -> Option<usize> {
    Some(4)
}

pub fn cpu_mpidr(core: usize) -> u64 {
    (core as u64) << 8
}

/// All four cores are the same kind: efficiency cores (the energy model then has no performance cores to spill to).
pub fn core_is_little(_core: usize) -> Option<bool> {
    Some(true)
}

pub fn intc_name() -> &'static str {
    "GICv3"
}

/// A secret that belongs to this chip, for the data volume's encryption. Not read yet (the RK3566's one-time-programmable memory holds a chip id: the OTP controller
/// needs a driver), so the board makes plain data volumes until it is.
pub fn device_secret() -> Option<[u8; 32]> {
    None
}

/// What `fetch` calls the display and the storage.
pub fn gpu_name() -> &'static str {
    "VOP2 + DW-HDMI"
}

pub fn storage_name() -> &'static str {
    "initrd + eMMC/SD"
}

/// Why no device is confined (the RK3566 has no Arm SMMU, and the board's drivers use no Rockchip IOMMU).
pub fn iommu_note() -> &'static str {
    "no Arm SMMU; DMA unconfined"
}

pub fn set_cpu_count_if_unknown(_n: usize) {}

/// Harness switches do not exist on hardware: all off.
pub fn flag(_name: &[u8]) -> bool {
    false
}

/// No real-time clock is read yet (the RK809 PMIC has one on I2C).
pub fn rtc_seconds() -> Option<u64> {
    None
}

pub fn init_flags() {}

pub fn map_log() -> bool {
    false
}

/// An interactive session: the client starts the console instead of the self-test suite. (Needs the display and a disk;
/// both exist now. Set this to false to run the self-tests on the board.)
pub fn interactive() -> bool {
    true
}

/// No harness files (seed etc.): 0 bytes read.
pub fn bytes(name: &[u8], out: &mut [u8]) -> usize {
    // The one thing the QEMU build took from the harness that matters: the entropy seed. Here it comes from the SoC's true
    // random number generator, conditioned: 256 raw bytes are absorbed by the kernel's ChaCha20 generator and 32 bytes
    // drawn out. (Called with the MMU off by KASLR: no locks, no atomics.)
    if name != b"opt/metallium/seed" || out.len() < 32 {
        return 0;
    }
    let mut rng = metallium_rand::Rng::from_seed([0u8; 32]);
    let mut raw = [[0u8; 32]; 8];
    for b in raw.iter_mut() {
        if !trng::read(b) {
            return 0;
        }
    }
    // a stuck or constant source must not pass as entropy: the blocks must differ and the bits be roughly balanced
    let ones: u32 = raw.iter().flatten().map(|b| b.count_ones()).sum();
    if !(0..8).all(|i| (0..i).all(|j| raw[j] != raw[i])) || !(866..=1182).contains(&ones) {
        return 0;
    }
    for b in &raw {
        rng.mix(b);
    }
    rng.mix(b"metallium-os rk3566 trng");
    for c in out[..32].chunks_mut(8) {
        c.copy_from_slice(&rng.next_u64().to_le_bytes());
    }
    32
}

pub fn number(_name: &[u8]) -> Option<u64> {
    None
}

static ZERO: AtomicU64 = AtomicU64::new(0);

pub fn only() -> u64 {
    ZERO.load(Ordering::Relaxed)
}

pub fn fuzz_seed() -> u64 {
    ZERO.load(Ordering::Relaxed)
}

pub fn chaos_seed() -> u64 {
    ZERO.load(Ordering::Relaxed)
}

// ---- the board's parameters (the general platform.rs documents each) ------------------------------------------------------------------
/// The 256 MiB the allocator tracks start at 512 MiB: U-Boot's load buffers and the DTB lie below it, U-Boot itself above. The first 2 MiB belong to firmware.
pub const RAM_BASE: usize = 0x2000_0000;
pub const LINK_BASE: usize = 0x2008_0000;
pub const RAM_UNMAPPED_BELOW: usize = 0x20_0000;
pub const BANNER_SUFFIX: &str = " on ROCK 3C (RK3566)";
pub const SEED_SOURCE: &str = "hardware-TRNG ";
/// (no SMMUv3 on the RK3566)
pub const HAS_SMMU: bool = false;
/// The board has memory to spare for a bigger compressed store (up to 8192 pages).
pub const SWAP_POOL_BYTES: usize = 8 * 1024 * 1024;
pub const SWAP_SLOTS: usize = 8192;
pub const CONSOLE_HEAP_PAGES: usize = 16000;

/// RK3566: peripherals (UART 0xFE66_0000, GIC 0xFD40_0000, USB, VOP2, HDMI ...) sit in 0xC000_0000..0x1_0000_0000.
pub fn map_devices(l1: &mut [u64; 512]) {
    l1[3] = 0xC000_0000 | crate::mmu::DEVICE_BLOCK;
}

/// PSCI through the secure-monitor-call conduit (ARM Trusted Firmware BL31 at EL3 on the RK3566).
pub fn psci_power(reset: bool) {
    let func: u64 = if reset { 0x8400_0009 } else { 0x8400_0008 }; // SYSTEM_RESET / SYSTEM_OFF
    // SMCCC: the callee may change x0..x17 (results and scratch); x18 and up are kept. No `nomem`: firmware touches memory.
    unsafe { core::arch::asm!("smc #0", inout("x0") func => _, inout("x1") 0u64 => _, inout("x2") 0u64 => _, inout("x3") 0u64 => _, lateout("x4") _, lateout("x5") _, lateout("x6") _, lateout("x7") _, lateout("x8") _, lateout("x9") _, lateout("x10") _, lateout("x11") _, lateout("x12") _, lateout("x13") _, lateout("x14") _, lateout("x15") _, lateout("x16") _, lateout("x17") _, options(nostack)) };
}

/// Restart into the boot loader's own menu: this board has none the kernel can reach, so a plain restart (as on QEMU).
pub fn reboot_bootloader() {
    psci_power(true);
}

/// This board has no coprocessor to start (`COPROC_START`).
pub fn coproc_start(_role: u8, _id: u64) -> i64 {
    crate::syscall::E_NOSYS
}

/// No secure side to hand memory to either.
pub fn mem_assign(_pa: u64, _len: u64, _srcs: [u32; 2], _dests: [(u32, u32); 2]) -> i64 {
    crate::syscall::E_NOSYS
}

/// No IOMMU a driver needs set up either.
pub fn iommu_setup(_device: u64, _op: u64) -> i64 {
    crate::syscall::E_NOSYS
}

/// Whether the firmware knows a core `core` (PSCI AFFINITY_INFO answers INVALID_PARAMETERS for one that does not exist).
pub fn psci_core_exists(core: usize) -> bool {
    let r: i64;
    // SAFETY: PSCI AFFINITY_INFO through the secure monitor: a query, no memory of ours is touched.
    unsafe { core::arch::asm!("smc #0", inout("x0") 0xC400_0004u64 => r, inout("x1") cpu_mpidr(core) => _, inout("x2") 0u64 => _, inout("x3") 0u64 => _, lateout("x4") _, lateout("x5") _, lateout("x6") _, lateout("x7") _, lateout("x8") _, lateout("x9") _, lateout("x10") _, lateout("x11") _, lateout("x12") _, lateout("x13") _, lateout("x14") _, lateout("x15") _, lateout("x16") _, lateout("x17") _, options(nostack)) };
    r >= 0
}

/// # Safety
/// `entry` must be the secondary core's entry point; `context` arrives in its x0.
pub unsafe fn psci_cpu_on(core: usize, entry: u64, context: u64) -> i64 {
    let r: i64;
    let target = cpu_mpidr(core); // RK3566: Aff1 = core number (MPIDR 0x000, 0x100, 0x200, 0x300)
    // SAFETY: PSCI CPU_ON through the secure monitor; the caller guarantees `entry` is the secondary core's entry point, and the call touches no memory of ours.
    unsafe { core::arch::asm!("smc #0", inout("x0") 0xC400_0003u64 => r, inout("x1") target => _, inout("x2") entry => _, inout("x3") context => _, lateout("x4") _, lateout("x5") _, lateout("x6") _, lateout("x7") _, lateout("x8") _, lateout("x9") _, lateout("x10") _, lateout("x11") _, lateout("x12") _, lateout("x13") _, lateout("x14") _, lateout("x15") _, lateout("x16") _, lateout("x17") _, options(nostack)); }
    r
}

/// No semihosting on real hardware: `hlt` would be an undefined instruction. Callers park the core afterwards.
pub fn exit_machine(_code: u32) {}

/// Development: a kernel sent over the serial line replaces this one.
pub fn early_boot() {
    kloader::wait();
}

pub fn entropy_report() {
    match trng::health() {
        Some((ones, distinct, ok)) => crate::kprintln!("[trng] health check on 2048 raw bits: {ones} ones (expect ~1024), {distinct}/8 distinct blocks: {}", if ok { "OK" } else { "FAILED: the hardware RNG is not used" }),
        None => crate::kprintln!("[trng] the hardware RNG did not answer"),
    }
}

pub fn init_devices() {
    crate::uart::enable_rx_reset();
    display::probe();
    display::start(0, 0, 0); // black background around the console
    display::audio_clocks();
    usb::init();
    usb::xhci_prepare();
    usb::xhci_start();
    net::probe();
}

/// UART2's receive interrupt (the serial hand-over and the reset sequence).
pub fn irq(id: u32) -> bool {
    if id == crate::uart::IRQ {
        crate::uart::on_rx_irq();
        true
    } else {
        false
    }
}

pub fn spawn_extra_tasks() {
    if audio_present() {
        crate::task::spawn(20, "audiod", metallium_sched::Class::Interactive, true); // (the last boot-time slot)
    }
}

// ---- the board's own kernel objects (numbers 52..=63 are the platform's) ---------------------------------------------------------------
/// The two xHCI (DWC3) controllers handed to the input driver: register window (16 pages) and DMA memory (16 pages, uncached).
pub const OBJ_XHCI0_MMIO: u16 = 52;
pub const OBJ_XHCI0_DMA: u16 = 53;
pub const OBJ_XHCI1_MMIO: u16 = 54;
pub const OBJ_XHCI1_DMA: u16 = 55;
/// The SD card controller (SDMMC0) registers, handed to the block driver.
pub const OBJ_SDMMC_MMIO: u16 = 56;
/// The eMMC controller (a DesignWare SDHCI at 0xFE310000), also handed to the block driver.
pub const OBJ_EMMC_MMIO: u16 = 57;
/// One page of the clock controller, so the Ethernet driver can switch the RGMII clock divider with the link speed.
pub const OBJ_NET_CRU: u16 = 58;
/// I2S0_8CH registers (one page) and the audio ring: page 0 = control block, the rest sample data (shared by audiod and the shell).
pub const OBJ_AUDIO_MMIO: u16 = 59;
pub const OBJ_AUDIO_RING: u16 = 60;
pub const AUDIO_RING_PAGES: usize = 65;
/// The audio controller's interrupt (the fourth device interrupt slot).
pub const IRQ_AUDIO: u16 = 3;

fn audio_present() -> bool {
    crate::obj::get(OBJ_AUDIO_MMIO).is_some()
}

/// What the board adds to the capabilities of the boot-time roles that use its devices.
pub fn boot_caps(role: u8, grant: &mut dyn FnMut(usize, Kind, u16, Rights)) {
    match role {
        4 => {
            grant(8, Kind::Memory, OBJ_SDMMC_MMIO, R_MAP | R_WRITE | R_INFO); // the SD card controller
            grant(9, Kind::Memory, OBJ_EMMC_MMIO, R_MAP | R_WRITE | R_INFO); // the eMMC controller
        }
        13 if audio_present() => {
            grant(10, Kind::Endpoint, crate::ipc::EP_AUDIO, R_SEND); // `play`
            grant(11, Kind::Memory, OBJ_AUDIO_RING, R_MAP | R_WRITE);
        }
        18 => grant(7, Kind::Memory, OBJ_NET_CRU, R_MAP | R_WRITE), // the RGMII clock divider follows the link speed
        20 => {
            // the audio service: its endpoint, the I2S0 registers, the sample ring, the controller's interrupt
            grant(0, Kind::Endpoint, crate::ipc::EP_AUDIO, R_RECV);
            grant(1, Kind::Memory, OBJ_AUDIO_MMIO, R_MAP | R_WRITE | R_INFO);
            grant(2, Kind::Memory, OBJ_AUDIO_RING, R_MAP | R_WRITE | R_INFO);
            grant(3, Kind::Irq, IRQ_AUDIO, R_RECV);
        }
        14 => {
            // the two xHCI (USB 3) controllers: registers and DMA memory of each
            grant(7, Kind::Memory, OBJ_XHCI0_MMIO, R_MAP | R_WRITE | R_INFO);
            grant(8, Kind::Memory, OBJ_XHCI0_DMA, R_MAP | R_WRITE | R_INFO);
            grant(9, Kind::Memory, OBJ_XHCI1_MMIO, R_MAP | R_WRITE | R_INFO);
            grant(10, Kind::Memory, OBJ_XHCI1_DMA, R_MAP | R_WRITE | R_INFO);
        }
        _ => {}
    }
}

pub fn probe_devices() {
    board_devices();
}

/// ROCK 3C devices: the disk is the initrd U-Boot loaded (copied into RAM the kernel manages), the display is the
/// framebuffer the VOP2 scans out. Both appear as the objects the userspace drivers already expect.
fn board_devices() {
    match crate::platform::fdt::initrd() {
        Some((start, len)) => {
            let pages = len.div_ceil(mem::PAGE);
            match mem::alloc_contig(pages, mem::OWNER_KERNEL) {
                Some(pa) => {
                    crate::platform::fdt::copy_phys(start, pa, len);
                    if start == crate::platform::fdt::SERIAL_DISK_REC + 0x1000 {
                        crate::platform::fdt::forget_serial_disk();
                    }
                    set(OBJ_BLK_MMIO, ObjKind::Dma, pa, pages, 0); // (the RAM disk itself, where the virtio-blk BAR was)
                    set(OBJ_BLK_PCICFG, ObjKind::Ram, dummy_page(), 1, 0);
                    set(OBJ_BLK_RING, ObjKind::Dma, dummy_page(), 1, 0);
                    // one object per client: `BLK_BUF_PAGES` pages of data, then the page of the client's request rings (as the general tree's `setup_blk`)
                    for o in [OBJ_BLK_BUF_ROFS, OBJ_BLK_BUF_LFS, OBJ_BLK_BUF_CLIENT] {
                        set(o, ObjKind::Dma, mem::alloc_contig(BLK_BUF_PAGES + 1, mem::OWNER_KERNEL).expect("dma buf"), BLK_BUF_PAGES + 1, 0);
                    }
                    for o in [OBJ_SHM_ROFS, OBJ_SHM_LFS, OBJ_SHM_VFS_CLIENT, OBJ_SHM_VFS_PROGRAM, OBJ_SHM_BENCH, OBJ_SHM_VFS_SHELL, OBJ_SHM_SPIN] {
                        set(o, ObjKind::Ram, mem::alloc(mem::OWNER_KERNEL).expect("shm page"), 1, 0);
                    }
                    set(OBJ_SHM_ROFS_VFS, ObjKind::Ram, mem::alloc_contig(ROFS_VFS_PAGES, mem::OWNER_KERNEL).expect("rofs-vfs shm"), ROFS_VFS_PAGES, 0);
                    set(OBJ_SHM_LFS_VFS, ObjKind::Ram, mem::alloc_contig(LFS_VFS_PAGES, mem::OWNER_KERNEL).expect("lfs-vfs shm"), LFS_VFS_PAGES, 0);
                    crate::obj::make_sessions(OBJ_SHM_VFS_REGION, OBJ_SHM_VFS_PROG0, FS_SESSION_PAGES); // (the pages per program slot: the count follows the task slots)
                    set(OBJ_SDMMC_MMIO, ObjKind::Mmio, 0xFE2B_0000, 1, 0); // the SD card
                    set(OBJ_EMMC_MMIO, ObjKind::Mmio, 0xFE31_0000, 1, 0); // the eMMC (preferred for the persistent data region)
                    kprintln!("[dev] RAM disk: {} KiB from the bootloader's initrd at {start:#x}, copied to {pa:#x}", len / 1024);
                }
                None => kprintln!("[dev] no contiguous memory for the {} KiB RAM disk", len / 1024),
            }
        }
        None => kprintln!("[dev] no initrd from the bootloader (device tree {}): no disk", if crate::platform::fdt::blob().is_some() { "present" } else { "missing" }),
    }
    match crate::platform::display::console_framebuffer() {
        Some((back, front)) => {
            set(OBJ_GPU_MMIO, ObjKind::Mmio, 0xFE04_0000, 1, 0); // the VOP2's registers (the driver reads its frame-start flag)
            set(OBJ_GPU_PCICFG, ObjKind::Ram, dummy_page(), 1, 0);
            set(OBJ_GPU_QUEUE, ObjKind::Dma, front, crate::platform::display::DESK_PAGES, 0); // the buffer the VOP2 scans out
            set(OBJ_GPU_CMD, ObjKind::Dma, dummy_page(), 1, 0);
            set(OBJ_GPU_FB, ObjKind::Dma, back, crate::platform::display::DESK_PAGES, 0); // the one the console draws into
            kprintln!("[dev] display: {}x{}, back buffer {back:#x} (drawn into), front buffer {front:#x} (scanned out by the VOP2)", crate::platform::display::DESK_W, crate::platform::display::DESK_H);
            // Ethernet: GMAC1 (the DesignWare EQoS MAC) as the "network device" the net driver and netd already use
            set(OBJ_NET_MMIO, ObjKind::Mmio, 0xFE01_0000, 2, 0); // MAC, MTL and DMA registers (offsets up to 0x1fff)
            set(OBJ_NET_PCICFG, ObjKind::Ram, dummy_page(), 1, 0);
            match (mem::alloc_contig(2, mem::OWNER_KERNEL), mem::alloc_contig(NET_BUF_PAGES, mem::OWNER_KERNEL)) {
                (Some(desc), Some(bufs)) => {
                    set(OBJ_NET_QUEUES, ObjKind::Mmio, desc, 2, 0); // descriptor rings, uncached (the MAC does not snoop caches)
                    set(OBJ_NET_BUFS, ObjKind::Dma, bufs, NET_BUF_PAGES, 0); // packet buffers shared with netd
                    set(OBJ_NET_RING, ObjKind::Ram, mem::alloc(mem::OWNER_KERNEL).expect("net ring"), 1, 0);
                    set(OBJ_NET_CRU, ObjKind::Mmio, 0xFDD2_0000, 1, 0);
                    crate::obj::make_sessions(OBJ_SHM_NET_REGION, OBJ_SHM_NET_PROG0, 1);
                    irq::register(IRQ_NET as usize, 32 + 32); // GMAC1 "macirq": SPI 32
                }
                _ => {
                    // (nothing registered: the network stack is simply not started)
                    set(OBJ_NET_MMIO, ObjKind::Unused, 0, 0, 0);
                    kprintln!("[dev] no memory for the network driver");
                }
            }
            // audio: the I2S0 controller feeding the HDMI transmitter, and the ring of samples
            match mem::alloc_contig(AUDIO_RING_PAGES, mem::OWNER_KERNEL) {
                Some(ring) => {
                    set(OBJ_AUDIO_MMIO, ObjKind::Mmio, 0xFE40_0000, 1, 0);
                    set(OBJ_AUDIO_RING, ObjKind::Dma, ring, AUDIO_RING_PAGES, 0);
                    irq::register(IRQ_AUDIO as usize, 32 + 52); // i2s0_8ch: SPI 52
                }
                None => kprintln!("[dev] no memory for the audio ring"),
            }
            // the input driver (USB): its two OHCI host controllers (registers, and a page each for the controller's DMA
            // structures, mapped uncached: the controller does not snoop the CPU caches)
            set(OBJ_KBD_MMIO, ObjKind::Mmio, 0xFD84_0000, 1, 0); // usb_host0_ohci
            set(OBJ_KBD_QUEUE, ObjKind::Mmio, dummy_page(), 1, 0);
            set(OBJ_KBD_PCICFG, ObjKind::Ram, dummy_page(), 1, 0);
            set(OBJ_PTR_MMIO, ObjKind::Mmio, 0xFD8C_0000, 1, 0); // usb_host1_ohci
            set(OBJ_PTR_QUEUE, ObjKind::Mmio, dummy_page(), 1, 0);
            set(OBJ_PTR_PCICFG, ObjKind::Ram, dummy_page(), 1, 0);
            for (mmio, dma, base) in [(OBJ_XHCI0_MMIO, OBJ_XHCI0_DMA, 0xFCC0_0000usize), (OBJ_XHCI1_MMIO, OBJ_XHCI1_DMA, 0xFD00_0000)] {
                set(mmio, ObjKind::Mmio, base, 16, 0);
                match mem::alloc_contig(16, mem::OWNER_KERNEL) {
                    Some(pa) => set(dma, ObjKind::Mmio, pa, 16, 0),
                    None => kprintln!("[dev] no memory for an xHCI controller's DMA area"),
                }
            }
        }
        None => kprintln!("[dev] no memory for the display framebuffer"),
    }
}
