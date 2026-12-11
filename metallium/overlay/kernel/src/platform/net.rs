// SPDX-License-Identifier: GPL-2.0-only
//! Ethernet: RK3566 GMAC1 (DesignWare Ethernet QoS 4.20a at 0xFE010000) with a Realtek RTL8211F PHY on its MDIO bus (address 1,
//! reset by GPIO3_PC0), RGMII with the 125 MHz clock supplied by the PHY (rk3566-rock-3c.dts: gmac1, phy-mode "rgmii-id"). Stage A: a
//! look at the state U-Boot left, then PHY access over MDIO. References: U-Boot dwc_eth_qos.c / dwc_eth_qos_rockchip.c, Linux
//! clk-rk3568.c (CRU: CLKGATE_CON(17), CLKSEL_CON(33)), the DesignWare EQoS databook register map.
use crate::kprintln;
use core::ptr::{read_volatile, write_volatile};

const GMAC: usize = 0xFE01_0000;
const CRU: usize = 0xFDD2_0000;
const GRF: usize = 0xFDC6_0000;
const GPIO3: usize = 0xFE76_0000;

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
fn delay_ms(ms: u64) {
    let end = now() + 24_000 * ms;
    while now() < end {}
}

/// Read a PHY register through the MAC's MDIO interface (clause 22).
fn mdio_read(phy: u32, reg: u32) -> Option<u16> {
    let end = now() + 2_400_000;
    while rd(GMAC + 0x200) & 1 != 0 {
        if now() > end {
            return None;
        }
    }
    // CR (clock range) = 4 selects MDC = csr_clk/102 .. /124 (the AHB clock here is 100-150 MHz): bits 11:8; GOC read = 3 (bits 3:2); GB = 1
    wr(GMAC + 0x200, phy << 21 | reg << 16 | 4 << 8 | 3 << 2 | 1);
    let end = now() + 2_400_000;
    while rd(GMAC + 0x200) & 1 != 0 {
        if now() > end {
            return None;
        }
    }
    Some(rd(GMAC + 0x204) as u16)
}

pub fn probe() {
    let (g, sel, rst) = (rd(CRU + 0x300 + 4 * 17), rd(CRU + 0x100 + 4 * 33), rd(CRU + 0x400 + 4 * 14));
    kprintln!("[net] CRU: CLKGATE_CON(17)={g:#x} (aclk bit 3, pclk bit 4, 2top bit 5, refout bit 10; 0 = running)  CLKSEL_CON(33)={sel:#x}  SOFTRST_CON(14)={rst:#x} (bit 12 = GMAC1 aclk reset)");
    kprintln!("[net] GRF: GMAC1_CON0={:#x} GMAC1_CON1={:#x}   GPIO3 DR_H={:#x} DDR_H={:#x} (PHY reset = bit 0)", rd(GRF + 0x388), rd(GRF + 0x38c), rd(GPIO3 + 4), rd(GPIO3 + 0xc));
    if g & (1 << 3 | 1 << 4) != 0 || rst & (1 << 12) != 0 || rd(GRF + 0x38c) & 0x70 != 0x10 {
        // U-Boot leaves the MAC running only if it used the network (a boot from a card does not; its `dhcp` stops the MAC again): bring it up as it would
        // (the clocks that matter are ungated at reset, RGMII mode with the delays left to the PHY, as the board's device tree says)
        kprintln!("[net] MAC clocks gated or in reset: releasing the reset, RGMII mode and delays");
        wr(GRF + 0x388, 0xffff << 16 | 0x0); // GMAC1_CON0: no delay lines in the MAC (the PHY adds both: the device tree says rgmii-id and U-Boot sets the PHY so)
        wr(GRF + 0x38c, 0xffff << 16 | 0x10); // GMAC1_CON1: RGMII, MAC clock delays off
        wr(CRU + 0x300 + 4 * 17, (1 << 3 | 1 << 4 | 1 << 5 | 1 << 10) << 16); // ungate the MAC's clocks (a set mask bit with a 0 value)
        wr(CRU + 0x400 + 4 * 14, 1 << (12 + 16)); // release the GMAC1 aclk reset
        delay_ms(20);
        kprintln!("[net] now: CLKGATE_CON(17)={:#x} SOFTRST_CON(14)={:#x} GRF CON0={:#x} CON1={:#x}", rd(CRU + 0x300 + 4 * 17), rd(CRU + 0x400 + 4 * 14), rd(GRF + 0x388), rd(GRF + 0x38c));
    }
    kprintln!("[net] MAC: VERSION={:#x} HW_FEATURE0={:#x} 1={:#x} 2={:#x} CONFIG={:#x} PACKET_FILTER={:#x}", rd(GMAC + 0x110), rd(GMAC + 0x11c), rd(GMAC + 0x120), rd(GMAC + 0x124), rd(GMAC), rd(GMAC + 8));
    for phy in [1u32, 0, 2, 3] {
        let (a, b) = (mdio_read(phy, 2), mdio_read(phy, 3));
        kprintln!("[net] MDIO address {phy}: PHYID1={:?} PHYID2={:?} BMSR={:?}", a, b, mdio_read(phy, 1));
    }
}
