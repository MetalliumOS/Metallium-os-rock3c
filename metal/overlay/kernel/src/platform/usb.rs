// SPDX-License-Identifier: GPL-2.0-only
//! RK3566 USB: stage A, a read-only probe of the four USB 2.0 host controllers U-Boot enumerated (two EHCI with an OHCI
//! companion each; low- and full-speed devices such as keyboards and mice are handled by the OHCI side). Addresses from
//! the device tree (`usb_host0_ehci` fd800000, `usb_host0_ohci` fd840000, `usb_host1_ehci` fd880000, `usb_host1_ohci`
//! fd8c0000); register layouts from the EHCI 1.0 and OpenHCI 1.0a specifications.
use crate::kprintln;
use core::ptr::read_volatile;

fn rd(a: usize) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}

fn ehci(name: &str, base: usize) {
    kprintln!("[usb] {name}: reading EHCI capability registers at {base:#x} ...");
    let cap = rd(base);
    let (caplen, hciver) = ((cap & 0xff) as usize, cap >> 16);
    let hcs = rd(base + 4);
    let nports = (hcs & 0xf) as usize;
    let op = base + caplen;
    kprintln!("[usb] {name}: EHCI version {hciver:#x}, {nports} ports, USBCMD={:#x} USBSTS={:#x} CONFIGFLAG={:#x}", rd(op), rd(op + 4), rd(op + 0x40));
    for p in 0..nports.min(4) {
        let s = rd(op + 0x44 + 4 * p);
        kprintln!("[usb] {name}:   port {p}: PORTSC={s:#x} connected={} enabled={} owner(companion)={} power={}", s & 1, (s >> 2) & 1, (s >> 13) & 1, (s >> 12) & 1);
    }
}

fn ohci(name: &str, base: usize) {
    kprintln!("[usb] {name}: reading OHCI registers at {base:#x} ...");
    let rev = rd(base);
    let desc_a = rd(base + 0x48);
    let nports = (desc_a & 0xff) as usize;
    kprintln!("[usb] {name}: OHCI revision {rev:#x}, HcControl={:#x} HcCommandStatus={:#x}, {nports} ports, RhDescriptorA={desc_a:#x}", rd(base + 4), rd(base + 8));
    for p in 0..nports.min(4) {
        let s = rd(base + 0x54 + 4 * p);
        kprintln!("[usb] {name}:   port {p}: HcRhPortStatus={s:#x} connected={} enabled={} power={} lowspeed={}", s & 1, (s >> 1) & 1, (s >> 8) & 1, (s >> 9) & 1);
    }
}

/// Switch on the 5 V supplies of the USB ports: GPIO0_PC5 (vcc5v0_usb30_host: the USB 2.0 host ports and the USB 3.0 port) and
/// GPIO0_PC6 (vcc5v0_usb_otg), both active high (rk3566-rock-3c.dts). GPIO0 is at 0xFDD60000; pins 16..31 are in the *_H
/// registers, whose upper half-word is a write mask (U-Boot's rk_gpio.c).
fn vbus_on() {
    const GPIO0: usize = 0xFDD6_0000;
    let (dr_h, ddr_h) = (GPIO0 + 0x04, GPIO0 + 0x0c);
    let pins = (1u32 << 5) | (1 << 6); // PC5, PC6
    kprintln!("[usb] GPIO0 before: DR_H={:#x} DDR_H={:#x}", rd(dr_h), rd(ddr_h));
    unsafe {
        core::ptr::write_volatile(ddr_h as *mut u32, pins << 16 | pins); // outputs
        core::ptr::write_volatile(dr_h as *mut u32, pins << 16 | pins); // high
    }
    kprintln!("[usb] GPIO0 after:  DR_H={:#x} DDR_H={:#x} (VBUS on)", rd(dr_h), rd(ddr_h));
}

fn delay_ms(ms: u64) {
    let (f, t0): (u64, u64);
    unsafe { core::arch::asm!("mrs {}, cntfrq_el0", "mrs {}, cntpct_el0", out(reg) f, out(reg) t0) };
    loop {
        let t: u64;
        unsafe { core::arch::asm!("mrs {}, cntpct_el0", out(reg) t) };
        if (t - t0) * 1000 >= ms * f {
            return;
        }
    }
}

/// Take the USB 2.0 PHYs out of suspend (Linux phy-rockchip-inno-usb2.c, rk3568_phy_cfgs: `phy_sus` = bits 8:0 of
/// register 0x0000 (otg port) / 0x0004 (host port) in the PHY's GRF, "disable suspend" = 0x1d2, "suspend" = 0x1d1; the
/// upper half-word of the write is the mask).
fn phy_power_on() {
    for (name, grf) in [("usb2phy0", 0xFDCA_0000usize), ("usb2phy1", 0xFDCA_8000)] {
        kprintln!("[usb] {name} GRF: CON0(otg)={:#x} CON1(host)={:#x} CON2={:#x} UTMI status(0xc0)={:#x}", rd(grf), rd(grf + 4), rd(grf + 8), rd(grf + 0xc0));
    }
    let g1 = 0xFDCA_8000usize;
    unsafe {
        core::ptr::write_volatile(g1 as *mut u32, 0x1ff << 16 | 0x1d2); // port "otg" of usb2phy1 -> EHCI0/OHCI0
        core::ptr::write_volatile((g1 + 4) as *mut u32, 0x1ff << 16 | 0x1d2); // port "host" of usb2phy1 -> EHCI1/OHCI1
    }
    kprintln!("[usb] usb2phy1 after power-on: CON0={:#x} CON1={:#x} UTMI status={:#x}", rd(g1), rd(g1 + 4), rd(g1 + 0xc0));
}

fn wr(a: usize, v: u32) {
    unsafe { core::ptr::write_volatile(a as *mut u32, v) };
}

/// Reset an EHCI controller and give every port to its OHCI companion (CONFIGFLAG = 0): low- and full-speed devices
/// (keyboards, mice) are then handled by the OHCI, which a userspace driver runs.
fn release_ehci(name: &str, base: usize) {
    let op = base + (rd(base) & 0xff) as usize;
    wr(op, rd(op) & !1); // stop
    for _ in 0..100 {
        if rd(op + 4) & (1 << 12) != 0 {
            break; // HCHalted
        }
        delay_ms(1);
    }
    wr(op, rd(op) | 2); // HCRESET
    for _ in 0..100 {
        if rd(op) & 2 == 0 {
            break;
        }
        delay_ms(1);
    }
    wr(op + 0x40, 0); // CONFIGFLAG = 0
    kprintln!("[usb] {name}: EHCI reset, ports routed to the OHCI companion (CONFIGFLAG={:#x})", rd(op + 0x40));
}

/// Boot-time USB setup: PHYs out of suspend, 5 V on, EHCIs out of the way. (U-Boot leaves the PHYs suspended and the host
/// controllers stopped, so a plugged-in device is invisible until this has run.)
pub fn init() {
    phy_power_on();
    vbus_on();
    delay_ms(100);
    release_ehci("USB host 0", 0xFD80_0000);
    release_ehci("USB host 1", 0xFD88_0000);
}

// ---- xHCI (DWC3) ---------------------------------------------------------------------------------------------------
// The two USB 3 controllers (usb_host0_xhci at 0xFCC00000, usb_host1_xhci at 0xFD000000) are in the PD_PIPE power domain
// (already on). Clock gates: CRU CLKGATE_CON(10) bits 8..10 (controller 0: aclk, ref, suspend) and 12..14 (controller 1);
// resets: SOFTRST_CON(9) bits 4 and 5 (SRST_USB3OTG0/1 = ids 148/149). Both registers have a write mask in the upper half.

/// Clocks on, resets released for both xHCI controllers; usb2phy0's "otg" port out of suspend.
pub fn xhci_prepare() {
    const CRU: usize = 0xFDD2_0000;
    let (gate, rst) = (CRU + 0x300 + 4 * 10, CRU + 0x400 + 4 * 9);
    kprintln!("[xhci] before: CLKGATE_CON(10)={:#x} SOFTRST_CON(9)={:#x}", rd(gate), rd(rst));
    let gates = 0x7700u32; // bits 8,9,10 and 12,13,14
    wr(gate, gates << 16); // 0 = clock running
    wr(rst, 0x30 << 16); // bits 4,5 = 0: out of reset
    delay_ms(2);
    kprintln!("[xhci] after:  CLKGATE_CON(10)={:#x} SOFTRST_CON(9)={:#x}", rd(gate), rd(rst));
    // usb2phy0 (GRF 0xFDCA0000): "otg" port -> usb_host0_xhci, "host" port -> usb_host1_xhci; for this PHY "disable suspend" is 0
    // on the otg port and the host port's suspend is controlled by the xHCI itself (phy-rockchip-inno-usb2.c, rk3568_phy_cfgs[0])
    let g0 = 0xFDCA_0000usize;
    wr(g0, 0x1ff << 16);
    wr(g0 + 4, 0x1ff << 16 | 0x1d2); // the host port (blue USB 3.0 port, usb_host1_xhci) is suspended (0x1d1) until told otherwise
    kprintln!("[xhci] usb2phy0 after: CON0(otg)={:#x} CON1(host)={:#x}", rd(g0), rd(g0 + 4));
}

pub fn xhci_probe() {
    for (name, base) in [("xHCI0 (OTG, fcc00000)", 0xFCC0_0000usize), ("xHCI1 (host, fd000000)", 0xFD00_0000)] {
        kprintln!("[xhci] {name}: reading capability registers ...");
        let cap = rd(base);
        let (caplen, ver) = ((cap & 0xff) as usize, cap >> 16);
        let (hcs1, hcs2, hcc1) = (rd(base + 4), rd(base + 8), rd(base + 0x10));
        let ports = (hcs1 >> 24) as usize;
        kprintln!("[xhci] {name}: version {ver:#x}, caplen {caplen}, slots {}, ports {ports}, HCSPARAMS2={hcs2:#x} HCCPARAMS1={hcc1:#x}", hcs1 & 0xff);
        let op = base + caplen;
        kprintln!("[xhci] {name}: USBCMD={:#x} USBSTS={:#x}", rd(op), rd(op + 4));
        for p in 0..ports.min(4) {
            let s = rd(op + 0x400 + 0x10 * p);
            kprintln!("[xhci] {name}:   port {}: PORTSC={s:#x} connected={} enabled={} power={} speed={}", p + 1, s & 1, (s >> 1) & 1, (s >> 9) & 1, (s >> 10) & 0xf);
        }
        // DWC3 global registers: GSNPSID at +0xC120 (core id), GCTL at +0xC110 (PRTCAPDIR in bits 13:12: 1 host, 2 device, 3 otg)
        kprintln!("[xhci] {name}: DWC3 GSNPSID={:#x} GCTL={:#x} GUSB2PHYCFG={:#x} GUSB3PIPECTL={:#x}", rd(base + 0xC120), rd(base + 0xC110), rd(base + 0xC200), rd(base + 0xC2C0));
    }
}

/// DesignWare USB3 core bring-up into host mode (Linux drivers/usb/dwc3/core.c: dwc3_core_init, dwc3_core_soft_reset,
/// dwc3_phy_setup; rk3568: `phy_type = "utmi_wide"`, `snps,dis_u2_susphy_quirk`). Offsets are from the controller base.
fn dwc3_host_init(name: &str, base: usize) -> bool {
    const GCTL: usize = 0xC110;
    const GUSB2PHYCFG: usize = 0xC200;
    const GUSB3PIPECTL: usize = 0xC2C0;
    const DCTL: usize = 0xC704;
    const PHYSOFTRST: u32 = 1 << 31;
    // soft reset: core in reset, both PHYs in reset, then release them and the core
    wr(base + GCTL, rd(base + GCTL) | 1 << 11); // CORESOFTRESET
    wr(base + GUSB3PIPECTL, rd(base + GUSB3PIPECTL) | PHYSOFTRST);
    wr(base + GUSB2PHYCFG, rd(base + GUSB2PHYCFG) | PHYSOFTRST);
    delay_ms(10);
    wr(base + GUSB3PIPECTL, rd(base + GUSB3PIPECTL) & !PHYSOFTRST);
    wr(base + GUSB2PHYCFG, rd(base + GUSB2PHYCFG) & !PHYSOFTRST);
    delay_ms(100);
    wr(base + GCTL, rd(base + GCTL) & !(1 << 11));
    // device controller soft reset (DCTL.CSFTRST self-clears)
    wr(base + DCTL, rd(base + DCTL) | 1 << 30);
    let mut ok = false;
    for _ in 0..200 {
        if rd(base + DCTL) & (1 << 30) == 0 {
            ok = true;
            break;
        }
        delay_ms(1);
    }
    // 16-bit UTMI interface, turnaround time 5, no PHY suspend ("utmi_wide", dis_u2_susphy_quirk)
    let mut p = rd(base + GUSB2PHYCFG);
    p |= 1 << 3; // PHYIF
    p = (p & !(0xf << 10)) | 5 << 10; // USBTRDTIM
    p &= !(1 << 6); // SUSPHY off
    wr(base + GUSB2PHYCFG, p);
    // host mode
    wr(base + GCTL, (rd(base + GCTL) & !(3 << 12)) | 1 << 12);
    delay_ms(20);
    kprintln!("[xhci] {name}: DWC3 core reset {}, GCTL={:#x} (host mode = bits 13:12 == 1) GUSB2PHYCFG={:#x}", if ok { "done" } else { "TIMED OUT" }, rd(base + GCTL), rd(base + GUSB2PHYCFG));
    ok
}

pub fn xhci_start() {
    for (name, base) in [("xHCI0", 0xFCC0_0000usize), ("xHCI1", 0xFD00_0000)] {
        dwc3_host_init(name, base);
        let op = base + (rd(base) & 0xff) as usize;
        kprintln!("[xhci] {name}: USBCMD={:#x} USBSTS={:#x} (CNR bit 11)", rd(op), rd(op + 4));
        for p in 0..2 {
            let s = rd(op + 0x400 + 0x10 * p);
            kprintln!("[xhci] {name}:   port {}: PORTSC={s:#x} connected={} enabled={} power={} pls={} speed={}", p + 1, s & 1, (s >> 1) & 1, (s >> 9) & 1, (s >> 5) & 0xf, (s >> 10) & 0xf);
        }
    }
}
