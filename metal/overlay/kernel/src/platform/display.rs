// SPDX-License-Identifier: GPL-2.0-only
//! RK3566 display (VOP2 + DesignWare HDMI) bring-up. Stage A: read-only probe of the power domain, the clocks and
//! the controllers' identity registers.
//!
//! Register addresses are from the RK3566 device tree; power-domain bits from Linux's
//! `drivers/pmdomain/rockchip/pm-domains.c` (RK3568: PD_VO = status bit 7, bus-idle request bit 4); clock gates
//! from `drivers/clk/rockchip/clk-rk3568.c` (CRU 0xFDD2_0000, gate registers at 0x300 + 4n, a set bit means gated).
use crate::kprintln;
use core::ptr::read_volatile;

const PMU: usize = 0xFDD9_0000;
const CRU: usize = 0xFDD2_0000;
const PMUCRU: usize = 0xFDD0_0000;
const VOP: usize = 0xFE04_0000;
const HDMI: usize = 0xFE0A_0000;

fn rd(a: usize) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}

fn gate(n: usize) -> u32 {
    rd(CRU + 0x300 + 4 * n)
}

/// Read-only report; the controllers' registers are touched only when power and clocks are demonstrably on.
pub fn probe() {
    let (status, req, idle, ack, pwr) = (rd(PMU + 0x98), rd(PMU + 0x50), rd(PMU + 0x68), rd(PMU + 0x60), rd(PMU + 0xa0));
    kprintln!("[display] PMU: pwr_con={pwr:#x} status={status:#x} (PD_VO is {}) bus-idle req={req:#x} idle={idle:#x} ack={ack:#x}",
        if status & (1 << 7) == 0 { "ON" } else { "OFF" });
    let (g20, g21) = (gate(20), gate(21));
    kprintln!("[display] CRU: CLKGATE_CON(20)={g20:#x} CLKGATE_CON(21)={g21:#x}  CLKSEL_CON(37)={:#x} (38)={:#x} (39)={:#x}",
        rd(CRU + 0x100 + 4 * 37), rd(CRU + 0x100 + 4 * 38), rd(CRU + 0x100 + 4 * 39));
    kprintln!("[display] CRU: MODE_CON0={:#x}  VPLL_CON0..3 = {:#x} {:#x} {:#x} {:#x}   HPLL_CON0..3 = {:#x} {:#x} {:#x} {:#x}",
        rd(CRU + 0xc0), rd(CRU + 4 * 40), rd(CRU + 4 * 41), rd(CRU + 4 * 42), rd(CRU + 4 * 43),
        rd(CRU + 4 * 8), rd(CRU + 4 * 9), rd(CRU + 4 * 10), rd(CRU + 4 * 11));
    kprintln!("[display] PMUCRU: CLKSEL_CON(8)={:#x} (bit 7 = HDMI reference clock source)", rd(PMUCRU + 0x100 + 4 * 8));

    let vo_on = status & (1 << 7) == 0 && idle & (1 << 4) == 0;
    let hdmi_clk_on = g20 & 0b111 == 0 && g21 & (1 << 3) == 0 && g21 & (1 << 4) == 0; // aclk/hclk/pclk_vo, pclk_hdmi_host, clk_hdmi_sfr
    let vop_clk_on = g20 & 0b111 == 0 && g20 & (1 << 8) == 0 && g20 & (1 << 9) == 0; // + aclk_vop, hclk_vop
    if vo_on && hdmi_clk_on {
        // DW-HDMI: registers are 4 bytes apart (reg-io-width = 4); 0x0002/0x0003 = product ID, 0x3004 = PHY status (bit 1 = hot plug)
        kprintln!(
            "[display] HDMI TX: design={:#x} revision={:#x} product={:#x}{:02x} phy_stat0={:#x} (hpd={})",
            rd(HDMI) & 0xff, rd(HDMI + 4) & 0xff, rd(HDMI + 3 * 4) & 0xff, rd(HDMI + 2 * 4) & 0xff,
            rd(HDMI + 0x3004 * 4) & 0xff, (rd(HDMI + 0x3004 * 4) >> 1) & 1
        );
    } else {
        kprintln!("[display] HDMI TX not read: power domain on = {vo_on}, clocks on = {hdmi_clk_on}");
    }
    if vo_on && vop_clk_on {
        kprintln!("[display] VOP2: version={:#x} cfg_done={:#x}", rd(VOP + 4), rd(VOP));
    } else {
        kprintln!("[display] VOP2 not read: power domain on = {vo_on}, clocks on = {vop_clk_on}");
    }
}

// ======================================================================================================
// Stage B: 1080p60 out of HDMI0, solid background colour first (no window, no framebuffer yet).
//
// Sources (all read for this file): Linux rockchip_drm_vop2.c / rockchip_vop2_reg.c (VOP2 sequence), dw-hdmi.c and
// dw_hdmi-rockchip.c (controller + PHY sequence and the PHY tables for 148.5 MHz), clk-pll.c / clk-rk3568.c (PLL).
// The register/bit constants come from `dwhdmi_regs.rs` and `vop2_regs.rs`, generated from Linux's headers.
// ======================================================================================================
use crate::platform::dwhdmi_regs::*;
use crate::platform::vop2_regs::*;
use core::arch::asm;
use core::ptr::write_volatile;

// CEA-861 VIC 16: 1920x1080 @ 60 Hz, 148.5 MHz, both syncs positive
const HDISPLAY: u32 = 1920;
const HSYNC_START: u32 = 2008;
const HSYNC_END: u32 = 2052;
const HTOTAL: u32 = 2200;
const VDISPLAY: u32 = 1080;
const VSYNC_START: u32 = 1084;
const VSYNC_END: u32 = 1089;
const VTOTAL: u32 = 1125;

fn w32(a: usize, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) };
}

fn delay_us(us: u64) {
    let (f, t0): (u64, u64);
    unsafe { asm!("mrs {}, cntfrq_el0", "mrs {}, cntpct_el0", out(reg) f, out(reg) t0) };
    loop {
        let t: u64;
        unsafe { asm!("mrs {}, cntpct_el0", out(reg) t) };
        if (t - t0) * 1_000_000 >= us * f {
            return;
        }
    }
}

// ---- DesignWare HDMI TX: 8-bit registers, 4 bytes apart -------------------------------------------------
fn hw(reg: u32, v: u32) {
    w32(HDMI + reg as usize * 4, v & 0xff);
}
fn hr(reg: u32) -> u32 {
    rd(HDMI + reg as usize * 4) & 0xff
}
fn hmod(reg: u32, data: u32, mask: u32) {
    hw(reg, (hr(reg) & !mask) | (data & mask));
}

// ---- VOP2 ----------------------------------------------------------------------------------------------
fn vw(off: u32, v: u32) {
    w32(VOP + off as usize, v);
}
fn vr(off: u32) -> u32 {
    rd(VOP + off as usize)
}
const VP0: u32 = RK3568_VP0_CTRL_BASE;
const RK3568_VP_LINE_FLAG_VP0: u32 = 0x70; // RK3568_VP_LINE_FLAG(0)
const RK3568_VP_BG_MIX_CTRL_VP0: u32 = 0x6e0; // RK3568_VP_BG_MIX_CTRL(0)

/// HPLL (in the PMU clock block) to 148.5 MHz: the pixel clock for DCLK_VOP0 (already muxed to HPLL) and the HDMI PHY's
/// reference (CLK_HDMI_REF = HPLL). Rockchip's "rk3036-style" PLL: 24 MHz * fbdiv / refdiv / postdiv1 / postdiv2.
fn hpll_148_5mhz() {
    let (con0, con1, con2, mode) = (PMUCRU + 0x40, PMUCRU + 0x44, PMUCRU + 0x48, PMUCRU + 0x80);
    kprintln!("[display] HPLL before: CON0={:#x} CON1={:#x} CON2={:#x} MODE={:#x}", rd(con0), rd(con1), rd(con2), rd(mode));
    w32(mode, 0x3 << (2 + 16)); // slow mode (24 MHz crystal) while the dividers change
    let (fbdiv, postdiv1, refdiv, postdiv2, dsmpd) = (99u32, 4u32, 1u32, 4u32, 1u32);
    w32(con0, ((0xfff | 0x7 << 12) << 16) | fbdiv | postdiv1 << 12);
    w32(con1, ((0x3f | 0x7 << 6 | 1 << 12) << 16) | refdiv | postdiv2 << 6 | dsmpd << 12);
    w32(con2, rd(con2) & !0x00ff_ffff); // fractional part 0 (this register has no write mask)
    let mut locked = false;
    for _ in 0..2000 {
        if rd(con1) & (1 << 10) != 0 {
            locked = true;
            break;
        }
        delay_us(1);
    }
    w32(mode, (0x3 << (2 + 16)) | (1 << 2)); // normal mode
    kprintln!("[display] HPLL after:  CON0={:#x} CON1={:#x} MODE={:#x} locked={locked} (148.5 MHz)", rd(con0), rd(con1), rd(mode));
}

/// VOP2 video port 0 -> HDMI0, background colour only (10 bits per channel).
fn vop2_start(bg_r: u32, bg_g: u32, bg_b: u32) {
    vw(RK3568_OTP_WIN_EN, 1); // RK3566 needs this (Linux: soc_id == 3566)
    vw(RK3568_REG_CFG_DONE, RK3568_REG_CFG_DONE__GLB_CFG_DONE_EN);
    vw(RK3568_SYS_AUTO_GATING_CTRL, vr(RK3568_SYS_AUTO_GATING_CTRL) & !RK3568_SYS_AUTO_GATING_CTRL__AUTO_GATING_EN);

    // interface mux: HDMI0 is fed by video port 0; sync polarity positive/positive
    let mut die = vr(RK3568_DSP_IF_EN);
    die &= !RK3568_SYS_DSP_INFACE_EN_HDMI_MUX;
    die |= RK3568_SYS_DSP_INFACE_EN_HDMI; // | (0 << 10): video port 0
    let mut dip = vr(RK3568_DSP_IF_POL);
    dip &= !RK3568_DSP_IF_POL__HDMI_PIN_POL;
    dip |= 0x3 << 4; // HSYNC_POSITIVE | VSYNC_POSITIVE
    dip |= RK3568_DSP_IF_POL__CFG_DONE_IMD;
    vw(RK3568_DSP_IF_EN, die);
    vw(RK3568_DSP_IF_POL, dip);

    // display timing
    let hsync_len = HSYNC_END - HSYNC_START;
    let vsync_len = VSYNC_END - VSYNC_START;
    let (hact_st, hact_end) = (HTOTAL - HSYNC_START, HTOTAL - HSYNC_START + HDISPLAY);
    let (vact_st, vact_end) = (VTOTAL - VSYNC_START, VTOTAL - VSYNC_START + VDISPLAY);
    vw(VP0 + RK3568_VP_DSP_HTOTAL_HS_END, HTOTAL << 16 | hsync_len);
    vw(VP0 + RK3568_VP_DSP_HACT_ST_END, hact_st << 16 | hact_end);
    vw(VP0 + RK3568_VP_DSP_VACT_ST_END, vact_st << 16 | vact_end);
    vw(RK3568_VP_LINE_FLAG_VP0, vact_end << 16 | vact_end);
    vw(VP0 + RK3568_VP_DSP_VTOTAL_VS_END, VTOTAL << 16 | vsync_len);
    vw(VP0 + RK3568_VP_MIPI_CTRL, 0);

    // post processing (no scaling: the whole picture) and background delay
    let bg_dly = 42; // pre_scan_max_dly[3] of video port 0
    vw(RK3568_VP_BG_MIX_CTRL_VP0, bg_dly << 24);
    vw(VP0 + RK3568_VP_PRE_SCAN_HTIMING, (bg_dly + (HDISPLAY >> 1) - 1) << 16 | hsync_len);
    vw(VP0 + RK3568_VP_POST_DSP_HACT_INFO, hact_st << 16 | hact_end);
    vw(VP0 + RK3568_VP_POST_DSP_VACT_INFO, vact_st << 16 | vact_end);
    vw(VP0 + RK3568_VP_POST_SCL_FACTOR_YRGB, 0x1000 << 16 | 0x1000);
    vw(VP0 + RK3568_VP_POST_SCL_CTRL, 0);
    vw(VP0 + RK3568_VP_DSP_BG, bg_r << 20 | bg_g << 10 | bg_b);

    // commit, then take the port out of standby with the output mode "AAAA" (RGB straight through to HDMI)
    vw(RK3568_REG_CFG_DONE, vr(RK3568_REG_CFG_DONE) | RK3568_REG_CFG_DONE__GLB_CFG_DONE_EN | 1 | 1 << 16);
    vw(VP0 + RK3568_VP_DSP_CTRL, 15); // OUT_MODE = AAAA, STANDBY clear
    kprintln!("[display] VOP2 port 0 running: DSP_CTRL={:#x} IF_EN={:#x} IF_POL={:#x} CFG_DONE={:#x}",
        vr(VP0 + RK3568_VP_DSP_CTRL), vr(RK3568_DSP_IF_EN), vr(RK3568_DSP_IF_POL), vr(RK3568_REG_CFG_DONE));
}

fn phy_i2c_write(data: u32, addr: u32) {
    hw(HDMI_IH_I2CMPHY_STAT0, 0xff);
    hw(HDMI_PHY_I2CM_ADDRESS_ADDR, addr);
    hw(HDMI_PHY_I2CM_DATAO_1_ADDR, data >> 8);
    hw(HDMI_PHY_I2CM_DATAO_0_ADDR, data);
    hw(HDMI_PHY_I2CM_OPERATION_ADDR, HDMI_PHY_I2CM_OPERATION_ADDR_WRITE);
    for _ in 0..1000 {
        let v = hr(HDMI_IH_I2CMPHY_STAT0) & 0x3;
        if v != 0 {
            hw(HDMI_IH_I2CMPHY_STAT0, v);
            return;
        }
        delay_us(1000);
    }
    kprintln!("[display] PHY i2c write {addr:#x} timed out");
}

fn phy_test_clear(bit: u32) {
    hmod(HDMI_PHY_TST0, bit << HDMI_PHY_TST0_TSTCLR_OFFSET, HDMI_PHY_TST0_TSTCLR_MASK);
}

fn phy_conf0(data: u32, shift: u32, mask: u32) {
    hmod(HDMI_PHY_CONF0, data << shift, mask);
}

fn phy_power_off() {
    phy_conf0(0, HDMI_PHY_CONF0_GEN2_TXPWRON_OFFSET, HDMI_PHY_CONF0_GEN2_TXPWRON_MASK);
    for _ in 0..5 {
        if hr(HDMI_PHY_STAT0) & HDMI_PHY_TX_PHY_LOCK == 0 {
            break;
        }
        delay_us(1500);
    }
    phy_conf0(1, HDMI_PHY_CONF0_GEN2_PDDQ_OFFSET, HDMI_PHY_CONF0_GEN2_PDDQ_MASK);
}

fn phy_configure(has_svsret: bool) -> bool {
    phy_power_off();
    if has_svsret {
        phy_conf0(1, HDMI_PHY_CONF0_SVSRET_OFFSET, HDMI_PHY_CONF0_SVSRET_MASK);
    }
    // gen2 reset: active high
    hw(HDMI_MC_PHYRSTZ, HDMI_MC_PHYRSTZ_PHYRSTZ);
    hw(HDMI_MC_PHYRSTZ, 0);
    hw(HDMI_MC_HEACPHY_RST, HDMI_MC_HEACPHY_RST_ASSERT);
    phy_test_clear(1);
    hw(HDMI_PHY_I2CM_SLAVE_ADDR, HDMI_PHY_I2CM_SLAVE_ADDR_PHY_GEN2);
    phy_test_clear(0);
    // table rows for a 148.5 MHz pixel clock (Linux rockchip_mpll_cfg / rockchip_cur_ctr / rockchip_phy_config)
    phy_i2c_write(0x0051, HDMI_3D_TX_PHY_CPCE_CTRL);
    phy_i2c_write(0x0002, HDMI_3D_TX_PHY_GMPCTRL);
    phy_i2c_write(0x0000, HDMI_3D_TX_PHY_CURRCTRL);
    phy_i2c_write(0, HDMI_3D_TX_PHY_PLLPHBYCTRL);
    phy_i2c_write(HDMI_3D_TX_PHY_MSM_CTRL_CKO_SEL_FB_CLK, HDMI_3D_TX_PHY_MSM_CTRL);
    phy_i2c_write(0x0004, HDMI_3D_TX_PHY_TXTERM);
    phy_i2c_write(0x802b, HDMI_3D_TX_PHY_CKSYMTXCTRL);
    phy_i2c_write(0x0209, HDMI_3D_TX_PHY_VLEVCTRL);
    phy_i2c_write(HDMI_3D_TX_PHY_CKCALCTRL_OVERRIDE, HDMI_3D_TX_PHY_CKCALCTRL);
    // power on and wait for the PLL to lock
    phy_conf0(1, HDMI_PHY_CONF0_GEN2_TXPWRON_OFFSET, HDMI_PHY_CONF0_GEN2_TXPWRON_MASK);
    phy_conf0(0, HDMI_PHY_CONF0_GEN2_PDDQ_OFFSET, HDMI_PHY_CONF0_GEN2_PDDQ_MASK);
    for _ in 0..5 {
        if hr(HDMI_PHY_STAT0) & HDMI_PHY_TX_PHY_LOCK != 0 {
            return true;
        }
        delay_us(1500);
    }
    false
}

/// Mute every interrupt source and reset the PHY's and the DDC's i2c masters (Linux dw_hdmi_init_hw).
fn hdmi_init_hw() {
    let m = hr(HDMI_IH_MUTE) | HDMI_IH_MUTE_MUTE_WAKEUP_INTERRUPT | HDMI_IH_MUTE_MUTE_ALL_INTERRUPT;
    hw(HDMI_IH_MUTE, m);
    for r in [HDMI_VP_MASK, HDMI_FC_MASK0, HDMI_FC_MASK1, HDMI_FC_MASK2, HDMI_PHY_MASK0, HDMI_PHY_I2CM_INT_ADDR,
        HDMI_PHY_I2CM_CTLINT_ADDR, HDMI_AUD_INT, HDMI_AUD_SPDIFINT, HDMI_AUD_HBR_MASK, HDMI_GP_MASK, HDMI_A_APIINTMSK,
        HDMI_I2CM_INT, HDMI_I2CM_CTLINT, HDMI_IH_MUTE_FC_STAT0, HDMI_IH_MUTE_FC_STAT1, HDMI_IH_MUTE_FC_STAT2,
        HDMI_IH_MUTE_AS_STAT0, HDMI_IH_MUTE_PHY_STAT0, HDMI_IH_MUTE_I2CM_STAT0, HDMI_IH_MUTE_CEC_STAT0,
        HDMI_IH_MUTE_VP_STAT0, HDMI_IH_MUTE_I2CMPHY_STAT0, HDMI_IH_MUTE_AHBDMAAUD_STAT0]
    {
        hw(r, 0xff);
    }
    hw(HDMI_IH_MUTE, m & !(HDMI_IH_MUTE_MUTE_WAKEUP_INTERRUPT | HDMI_IH_MUTE_MUTE_ALL_INTERRUPT));
    // dw_hdmi_i2c_init
    hw(HDMI_PHY_I2CM_INT_ADDR, HDMI_PHY_I2CM_INT_ADDR_DONE_POL);
    hw(HDMI_PHY_I2CM_CTLINT_ADDR, HDMI_PHY_I2CM_CTLINT_ADDR_NAC_POL | HDMI_PHY_I2CM_CTLINT_ADDR_ARBITRATION_POL);
    hw(HDMI_I2CM_SOFTRSTZ, 0);
    hw(HDMI_I2CM_DIV, 0);
    hw(HDMI_I2CM_INT, HDMI_I2CM_INT_DONE_POL);
    hw(HDMI_I2CM_CTLINT, HDMI_I2CM_CTLINT_NAC_POL | HDMI_I2CM_CTLINT_ARB_POL);
    hw(HDMI_IH_I2CM_STAT0, HDMI_IH_I2CM_STAT0_ERROR | HDMI_IH_I2CM_STAT0_DONE);
}

/// HDMI audio path, 2 channels, 48 kHz, 16 bit, I2S with 64 fs bit clock (Linux dw-hdmi-i2s-audio.c hw_params + dw-hdmi.c
/// clock regenerator): the audio clock stays enabled; CTS is generated by the hardware (no AHB/GPA audio block here).
fn audio_prepare(clkdis: &mut u32) {
    hw(HDMI_AUD_CONF0, HDMI_AUD_CONF0_SW_RESET);
    hw(HDMI_MC_SWRSTZ, !HDMI_MC_SWRSTZ_I2SSWRST_REQ);
    hw(HDMI_FC_AUDSCONF, HDMI_FC_AUDSCONF_AUD_PACKET_LAYOUT_LAYOUT0);
    hw(HDMI_FC_AUDICONF0, 1 << HDMI_FC_AUDICONF0_CC_OFFSET); // 2 channels
    hw(HDMI_FC_AUDICONF2, 0); // channel allocation: front left/right
    hw(HDMI_FC_AUDSCHNLS7, 0x02); // IEC 60958 byte 3: 48 kHz
    hw(HDMI_FC_AUDSCHNLS8, 0x02); // byte 4: 16 bit words
    hw(HDMI_AUD_INPUTCLKFS, HDMI_AUD_INPUTCLKFS_64FS);
    hw(HDMI_AUD_CONF0, HDMI_AUD_CONF0_I2S_SELECT | HDMI_AUD_CONF0_I2S_EN0);
    hw(HDMI_AUD_CONF1, HDMI_AUD_CONF1_WIDTH_16 | HDMI_AUD_CONF1_MODE_I2S);
    // N for 48 kHz at a 148.5 MHz TMDS clock is 6144 (HDMI 1.4 table), CTS automatic
    let n = 6144u32;
    hw(HDMI_AUD_CTS3, 0);
    hw(HDMI_AUD_CTS2, 0);
    hw(HDMI_AUD_CTS1, 0);
    hw(HDMI_AUD_N3, (n >> 16) & 0x0f);
    hw(HDMI_AUD_N2, n >> 8);
    hw(HDMI_AUD_N1, n);
    *clkdis &= !HDMI_MC_CLKDIS_AUDCLK_DISABLE;
    hw(HDMI_MC_CLKDIS, *clkdis);
}

// ---- RK3568 I2S0_8CH (rockchip,rk3568-i2s-tdm at 0xFE40_0000) feeding the HDMI audio input ------------------
const I2S0: usize = 0xFE40_0000;
fn cru_hw(off: usize, mask: u32, val: u32) {
    w32(CRU + off, mask << 16 | (val & mask));
}

/// Kernel test tone: I2S0 as clock master (MCLK 12.288 MHz = 256 fs, BCLK 3.072 MHz, LRCK 48 kHz), polled TX FIFO.
pub fn audio_clocks() {
    // clocks: clk_i2s0_8ch_tx_src = GPLL / 1, fractional divider 128/12375 -> 12.288 MHz, TX mux = fractional output
    kprintln!("[audio] CRU before: SEL11={:#x} SEL12={:#x} GATE5={:#x} GATE6={:#x}", rd(CRU + 0x12c), rd(CRU + 0x130), rd(CRU + 0x314), rd(CRU + 0x318));
    cru_hw(0x12c, 0x3 << 8 | 0x7f | 0x3 << 10, 0 << 8 | 0 | 1 << 10);
    w32(CRU + 0x130, 128 << 16 | 12375);
    cru_hw(0x318, 0x7, 0); // clk_i2s0_8ch_tx_src, _frac, mclk_i2s0_8ch_tx ungated
    cru_hw(0x314, 1 << 10, 0); // hclk_i2s0_8ch ungated
    delay_us(100);
    kprintln!("[audio] CRU after: SEL11={:#x} SEL12={:#x} GATE5={:#x} GATE6={:#x}; I2S0 TXCR={:#x} CKR={:#x} XFER={:#x}",
        rd(CRU + 0x12c), rd(CRU + 0x130), rd(CRU + 0x314), rd(CRU + 0x318), rd(I2S0), rd(I2S0 + 8), rd(I2S0 + 0x1c));
}

/// Kernel test tone (see `audio_clocks`).
#[allow(dead_code)]
pub fn audio_test(ms: u64) {
    audio_clocks();
    // controller: master, I2S format, 16 bit, 2 channels, LRCK = 64 BCLK, BCLK = MCLK / 4
    w32(I2S0 + 0x1c, 0); // stop transfers
    w32(I2S0 + 0x20, 1); // clear the TX logic
    for _ in 0..100 {
        if rd(I2S0 + 0x20) & 1 == 0 {
            break;
        }
        delay_us(1);
    }
    w32(I2S0 + 0x38, (rd(I2S0 + 0x38) & !0xff) | 3); // CLKDIV TXM = 4 - 1
    w32(I2S0 + 0x08, (rd(I2S0 + 0x08) & !(1 << 27 | 0xff)) | 63); // CKR: master, TSD = 64 - 1
    w32(I2S0, 15); // TXCR: VDW 16, 2 channels, normal I2S, SDO0 path
    w32(I2S0 + 0x10, 0); // no DMA
    w32(I2S0 + 0x1c, 1); // TX start
    // tone: 440 Hz, parabola-approximated sine, quiet
    let mut ph = 0u32;
    let period = 109u32;
    let t0 = crate::timer::freq();
    let _ = t0;
    let end = {
        let c: u64;
        unsafe { asm!("mrs {}, cntpct_el0", out(reg) c) };
        c + ms * crate::timer::freq() / 1000
    };
    let mut fed = 0u32;
    loop {
        let c: u64;
        unsafe { asm!("mrs {}, cntpct_el0", out(reg) c) };
        if c >= end {
            break;
        }
        while rd(I2S0 + 0x0c) & 0x3f < 24 {
            // sin(pi x) ~ 16 x (1-x) / (5 - 4 x (1-x)), x = phase within the half period, Q15
            let half = period as i64;
            let p = (ph as i64 * 2) % (2 * half);
            let (neg, q) = if p >= half { (true, p - half) } else { (false, p) };
            let x = (q << 15) / half;
            let xx = (x * (32768 - x)) >> 15;
            let sine = (16 * xx * 32768) / (5 * 32768 - 4 * xx); // Q15
            let v = (sine * 4000 / 32768) as i32 * if neg { -1 } else { 1 };
            let s = (v as i16 as u16) as u32;
            w32(I2S0 + 0x24, s | s << 16);
            ph = (ph + 1) % period;
            fed += 1;
        }
    }
    kprintln!("[audio] test tone done: {fed} frames fed, FIFOLR={:#x} INTSR={:#x}", rd(I2S0 + 0x0c), rd(I2S0 + 0x18));
}

/// DVI-style signalling (no infoframes, no audio): RGB 8 bits per channel, 1080p60. Linux dw_hdmi_setup().
fn hdmi_setup() -> bool {
    hw(HDMI_IH_MUTE_FC_STAT2, HDMI_IH_MUTE_FC_STAT2_OVERFLOW_MASK);

    // B.1 frame composer: video timing
    hw(HDMI_FC_INVIDCONF,
        HDMI_FC_INVIDCONF_HDCP_KEEPOUT_INACTIVE | HDMI_FC_INVIDCONF_VSYNC_IN_POLARITY_ACTIVE_HIGH
            | HDMI_FC_INVIDCONF_HSYNC_IN_POLARITY_ACTIVE_HIGH | HDMI_FC_INVIDCONF_DE_IN_POLARITY_ACTIVE_HIGH
            | HDMI_FC_INVIDCONF_R_V_BLANK_IN_OSC_ACTIVE_LOW | HDMI_FC_INVIDCONF_IN_I_P_PROGRESSIVE
            | HDMI_FC_INVIDCONF_DVI_MODEZ_HDMI_MODE);
    let (hblank, h_de_hs, hsync_len) = (HTOTAL - HDISPLAY, HSYNC_START - HDISPLAY, HSYNC_END - HSYNC_START);
    let (vblank, v_de_vs, vsync_len) = (VTOTAL - VDISPLAY, VSYNC_START - VDISPLAY, VSYNC_END - VSYNC_START);
    hw(HDMI_FC_INHACTV1, HDISPLAY >> 8);
    hw(HDMI_FC_INHACTV0, HDISPLAY);
    hw(HDMI_FC_INVACTV1, VDISPLAY >> 8);
    hw(HDMI_FC_INVACTV0, VDISPLAY);
    hw(HDMI_FC_INHBLANK1, hblank >> 8);
    hw(HDMI_FC_INHBLANK0, hblank);
    hw(HDMI_FC_INVBLANK, vblank);
    hw(HDMI_FC_HSYNCINDELAY1, h_de_hs >> 8);
    hw(HDMI_FC_HSYNCINDELAY0, h_de_hs);
    hw(HDMI_FC_VSYNCINDELAY, v_de_vs);
    hw(HDMI_FC_HSYNCINWIDTH1, hsync_len >> 8);
    hw(HDMI_FC_HSYNCINWIDTH0, hsync_len);
    hw(HDMI_FC_VSYNCINWIDTH, vsync_len);

    // B.2 PHY, initialised twice as the PHY spec says
    let cfg2 = hr(HDMI_CONFIG2_ID);
    let has_svsret = matches!(cfg2, 0xb2 | 0xc2 | 0xf3); // PHY types with SVSRET (Linux dw_hdmi_phys[])
    kprintln!("[display] HDMI PHY type id {cfg2:#x} (svsret {has_svsret})");
    let mut locked = false;
    for _ in 0..2 {
        phy_conf0(1, HDMI_PHY_CONF0_SELDATAENPOL_OFFSET, HDMI_PHY_CONF0_SELDATAENPOL_MASK);
        phy_conf0(0, HDMI_PHY_CONF0_SELDIPIF_OFFSET, HDMI_PHY_CONF0_SELDIPIF_MASK);
        locked = phy_configure(has_svsret);
    }
    kprintln!("[display] HDMI PHY PLL locked: {locked}  PHY_STAT0={:#x}", hr(HDMI_PHY_STAT0));

    // B.3 enable the video path (pixel clock + TMDS), CSC bypassed
    hw(HDMI_FC_CTRLDUR, 12);
    hw(HDMI_FC_EXCTRLDUR, 32);
    hw(HDMI_FC_EXCTRLSPAC, 1);
    hw(HDMI_FC_CH0PREAM, 0x0b);
    hw(HDMI_FC_CH1PREAM, 0x16);
    hw(HDMI_FC_CH2PREAM, 0x21);
    let mut clkdis = HDMI_MC_CLKDIS_HDCPCLK_DISABLE | HDMI_MC_CLKDIS_CSCCLK_DISABLE | HDMI_MC_CLKDIS_AUDCLK_DISABLE
        | HDMI_MC_CLKDIS_PREPCLK_DISABLE | HDMI_MC_CLKDIS_TMDSCLK_DISABLE;
    clkdis &= !HDMI_MC_CLKDIS_PIXELCLK_DISABLE;
    hw(HDMI_MC_CLKDIS, clkdis);
    clkdis &= !HDMI_MC_CLKDIS_TMDSCLK_DISABLE;
    hw(HDMI_MC_CLKDIS, clkdis);
    clkdis |= HDMI_MC_CLKDIS_CSCCLK_DISABLE;
    hw(HDMI_MC_CLKDIS, clkdis);
    hw(HDMI_MC_FLOWCTRL, HDMI_MC_FLOWCTRL_FEED_THROUGH_OFF_CSC_BYPASS);

    // video packetizer: RGB 8 bits per component, bypass
    hw(HDMI_VP_PR_CD, 4 << HDMI_VP_PR_CD_COLOR_DEPTH_OFFSET);
    hw(HDMI_FC_DATAUTO3, hr(HDMI_FC_DATAUTO3) & !HDMI_FC_DATAUTO3_GCP_AUTO);
    hmod(HDMI_VP_STUFF, HDMI_VP_STUFF_PR_STUFFING_STUFFING_MODE, HDMI_VP_STUFF_PR_STUFFING_MASK);
    hmod(HDMI_VP_CONF, HDMI_VP_CONF_PR_EN_DISABLE | HDMI_VP_CONF_BYPASS_SELECT_VID_PACKETIZER,
        HDMI_VP_CONF_PR_EN_MASK | HDMI_VP_CONF_BYPASS_SELECT_MASK);
    hmod(HDMI_VP_STUFF, 1 << HDMI_VP_STUFF_IDEFAULT_PHASE_OFFSET, HDMI_VP_STUFF_IDEFAULT_PHASE_MASK);
    hw(HDMI_VP_REMAP, HDMI_VP_REMAP_YCC422_16bit);
    hmod(HDMI_VP_CONF, HDMI_VP_CONF_BYPASS_EN_ENABLE | HDMI_VP_CONF_PP_EN_DISABLE | HDMI_VP_CONF_YCC422_EN_DISABLE,
        HDMI_VP_CONF_BYPASS_EN_MASK | HDMI_VP_CONF_PP_EN_ENMASK | HDMI_VP_CONF_YCC422_EN_MASK);
    hmod(HDMI_VP_STUFF, HDMI_VP_STUFF_PP_STUFFING_STUFFING_MODE | HDMI_VP_STUFF_YCC422_STUFFING_STUFFING_MODE,
        HDMI_VP_STUFF_PP_STUFFING_MASK | HDMI_VP_STUFF_YCC422_STUFFING_MASK);
    hmod(HDMI_VP_CONF, HDMI_VP_CONF_OUTPUT_SELECTOR_BYPASS, HDMI_VP_CONF_OUTPUT_SELECTOR_MASK);

    // colour space converter: 24 bits, nothing to convert
    hw(HDMI_CSC_CFG, 0);
    hmod(HDMI_CSC_SCALE, HDMI_CSC_SCALE_CSC_COLORDE_PTH_24BPP, HDMI_CSC_SCALE_CSC_COLORDE_PTH_MASK);

    // video sample: RGB 8 bits per component in (mapping 0x01), stuffing when DE is inactive
    hw(HDMI_TX_INVID0, HDMI_TX_INVID0_INTERNAL_DE_GENERATOR_DISABLE | (0x01 << HDMI_TX_INVID0_VIDEO_MAPPING_OFFSET));
    hw(HDMI_TX_INSTUFFING, HDMI_TX_INSTUFFING_BDBDATA_STUFFING_ENABLE | HDMI_TX_INSTUFFING_RCRDATA_STUFFING_ENABLE
        | HDMI_TX_INSTUFFING_GYDATA_STUFFING_ENABLE);
    for r in [HDMI_TX_GYDATA0, HDMI_TX_GYDATA1, HDMI_TX_RCRDATA0, HDMI_TX_RCRDATA1, HDMI_TX_BCBDATA0, HDMI_TX_BCBDATA1] {
        hw(r, 0);
    }

    // hdcp block: only the data-enable polarity matters here
    hmod(HDMI_A_HDCPCFG0, HDMI_A_HDCPCFG0_RXDETECT_DISABLE, HDMI_A_HDCPCFG0_RXDETECT_MASK);
    hmod(HDMI_A_VIDPOLCFG, HDMI_A_VIDPOLCFG_DATAENPOL_ACTIVE_HIGH, HDMI_A_VIDPOLCFG_DATAENPOL_MASK);
    hmod(HDMI_A_HDCPCFG1, HDMI_A_HDCPCFG1_ENCRYPTIONDISABLE_DISABLE, HDMI_A_HDCPCFG1_ENCRYPTIONDISABLE_MASK);

    // HDMI mode (needed to carry audio): AVI infoframe = RGB, 16:9, full range (the desktop is drawn 0..255), VIC 16
    hw(HDMI_FC_AVICONF0, 0);
    hw(HDMI_FC_AVICONF1, 2 << 4 | 8);
    hw(HDMI_FC_AVICONF2, 2 << 2);
    hw(HDMI_FC_AVIVID, 16);
    hw(HDMI_FC_PRCONF, 1 << 4);
    hw(HDMI_FC_AVICONF3, 0);
    for r in [HDMI_FC_AVIETB0, HDMI_FC_AVIETB1, HDMI_FC_AVISBB0, HDMI_FC_AVISBB1, HDMI_FC_AVIELB0, HDMI_FC_AVIELB1,
        HDMI_FC_AVISRB0, HDMI_FC_AVISRB1] {
        hw(r, 0);
    }
    audio_prepare(&mut clkdis);

    // frame-composer overflow workaround: TMDS soft reset, then rewrite an FC register once
    hw(HDMI_MC_SWRSTZ, !HDMI_MC_SWRSTZ_TMDSSWRST_REQ);
    let v = hr(HDMI_FC_INVIDCONF);
    hw(HDMI_FC_INVIDCONF, v);
    locked
}

/// Bring up 1080p60 on HDMI0 with a solid background colour (10 bits per channel).
pub fn start(bg_r: u32, bg_g: u32, bg_b: u32) {
    // which audio inputs does this HDMI block have? CONFIG0: bit 4 = I2S, bit 1 = CEC; CONFIG1: bit 0 = AHB; CONFIG3: bit 1 = AHB audio DMA, bit 0 = general-purpose audio
    kprintln!("[display] HDMI TX config: CONFIG0={:#x} (I2S {}) CONFIG1={:#x} CONFIG2={:#x} CONFIG3={:#x} (AHB audio DMA {}, GPA {})", hr(HDMI_CONFIG0_ID), hr(HDMI_CONFIG0_ID) >> 4 & 1, hr(HDMI_CONFIG1_ID), hr(HDMI_CONFIG2_ID), hr(HDMI_CONFIG3_ID), hr(HDMI_CONFIG3_ID) >> 1 & 1, hr(HDMI_CONFIG3_ID) & 1);
    kprintln!("[display] starting 1080p60 on HDMI0 (background {bg_r},{bg_g},{bg_b})");
    hpll_148_5mhz();
    hdmi_init_hw();
    vop2_start(bg_r, bg_g, bg_b);
    let ok = hdmi_setup();
    kprintln!("[display] HDMI TX configured, PHY lock {ok}; PHY_STAT0={:#x} (hpd bit 1)", hr(HDMI_PHY_STAT0));
}

// ======================================================================================================
// Stage C: a framebuffer in RAM shown through the Esmart0 window on video port 0 (Linux vop2_plane_atomic_update,
// rk3568_vop2_setup_layer_mixer, vop2_setup_alpha, rk3568_vop2_setup_dly_for_windows).
// ======================================================================================================
pub const FB_W: usize = 1920;
pub const FB_H: usize = 1080;
pub const FB_PITCH: usize = FB_W * 4;
const FB_PAGES: usize = (FB_PITCH * FB_H).div_ceil(crate::mem::PAGE);
const ESMART0: u32 = 0x1800;

/// Show the XRGB8888 framebuffer at physical address `pa` (FB_W x FB_H, pitch FB_PITCH) on port 0.
/// The VOP2 scale factor register value (Linux vop2_scale_factor): 0 when the sizes match, else fixed point with a 12-bit
/// fraction when scaling down and a 16-bit fraction when scaling up.
fn scale_factor(src: usize, dst: usize) -> u32 {
    if src == dst {
        return 0;
    }
    let shift = if src > dst { 12 } else { 16 };
    let (s, d) = ((src - 1) as u64, (dst - 1) as u64);
    (((s << shift) + d - 1) / d).saturating_sub(1).min(0xffff) as u32
}

/// Show the framebuffer at `pa` (win_w x win_h pixels) in a rectangle of dst_w x dst_h pixels at (x, y) of the picture; the
/// VOP2's scaler enlarges (or shrinks) it: bicubic horizontally and bilinear vertically when scaling up, as Linux does.
pub fn show_window(pa: usize, win_w: usize, win_h: usize, dst_w: usize, dst_h: usize, x: usize, y: usize) {
    // overlay: one layer (Esmart0, layer-select id 2) on video port 0; the other ports get no layers (mux value 8)
    vw(RK3568_OVL_CTRL, 0);
    vw(RK3568_OVL_PORT_SEL, 8 << 8 | 8 << 4); // PORT0_MUX = 0 (one layer), PORT1/PORT2 none; every window -> port 0
    vw(RK3568_REG_CFG_DONE, vr(RK3568_REG_CFG_DONE) | RK3568_REG_CFG_DONE__GLB_CFG_DONE_EN | 1 | 1 << 16);
    delay_us(40_000); // the port mux takes effect at the next vsync
    vw(RK3568_OVL_LAYER_SEL, 2 | 0 << 4 | 1 << 8 | 3 << 12 | 6 << 16 | 7 << 20); // layer 0 = Esmart0, the rest a permutation of the others
    vw(RK3568_HDR0_SRC_COLOR_CTRL, 0); // single layer: no alpha mixing

    // the window
    let w = |off: u32, v: u32| vw(ESMART0 + off, v);
    w(RK3568_SMART_CTRL0, 0); // no colour space conversion
    w(RK3568_SMART_REGION0_VIR, win_w as u32); // stride in 32-bit words (XRGB8888)
    w(RK3568_SMART_REGION0_YRGB_MST, pa as u32);
    let mode = |src: usize, dst: usize| if src == dst { 0u32 } else if src < dst { 1 } else { 2 }; // none / up / down
    let (hm, vm) = (mode(win_w, dst_w), mode(win_h, dst_h));
    let hfilter = if hm == 1 { 2u32 } else { 1 }; // up: bicubic, down: bilinear
    let vfilter = 1u32; // bilinear
    w(RK3568_SMART_REGION0_SCL_CTRL, hm | hfilter << 2 | vm << 4 | vfilter << 6);
    w(RK3568_SMART_REGION0_SCL_FACTOR_YRGB, scale_factor(win_h, dst_h) << 16 | scale_factor(win_w, dst_w));
    w(RK3568_SMART_COLOR_KEY_CTRL, 0);
    w(RK3568_SMART_REGION0_ACT_INFO, ((win_h - 1) as u32) << 16 | (win_w - 1) as u32);
    w(RK3568_SMART_REGION0_DSP_INFO, ((dst_h - 1) as u32) << 16 | (dst_w - 1) as u32);
    w(RK3568_SMART_REGION0_DSP_ST, (y as u32) << 16 | x as u32);
    // delay of this window through the layer mixer (win data "dly" = 20 for Esmart)
    vw(RK3568_CLUSTER_DLY_NUM, 0);
    vw(RK3568_SMART_DLY_NUM, 20);
    // enable: format 0 = ARGB8888/XRGB8888 (memory order B,G,R,X), no R/B swap
    w(RK3568_SMART_REGION0_CTRL, 1);
    vw(RK3568_REG_CFG_DONE, vr(RK3568_REG_CFG_DONE) | RK3568_REG_CFG_DONE__GLB_CFG_DONE_EN | 1 | 1 << 16);
    kprintln!("[display] Esmart0 window on: addr={:#x} CTRL={:#x} OVL_PORT_SEL={:#x} OVL_LAYER_SEL={:#x} CFG_DONE={:#x}",
        pa, vr(ESMART0 + RK3568_SMART_REGION0_CTRL), vr(RK3568_OVL_PORT_SEL), vr(RK3568_OVL_LAYER_SEL), vr(RK3568_REG_CFG_DONE));
}

fn pixel(x: usize, y: usize) -> u32 {
    let edge = x < 4 || y < 4 || x >= FB_W - 4 || y >= FB_H - 4;
    if edge {
        return 0x00ff_ffff; // white border: shows overscan / cropped edges
    }
    // 64x64 corner markers: red top-left, green top-right, blue bottom-left, white bottom-right
    if y < 68 && x < 68 { return 0x00ff_0000; }
    if y < 68 && x >= FB_W - 68 { return 0x0000_ff00; }
    if y >= FB_H - 68 && x < 68 { return 0x0000_00ff; }
    if y >= FB_H - 68 && x >= FB_W - 68 { return 0x00ff_ffff; }
    if y < FB_H * 2 / 3 {
        // eight colour bars: white, yellow, cyan, green, magenta, red, blue, black
        const BARS: [u32; 8] = [0xffffff, 0xffff00, 0x00ffff, 0x00ff00, 0xff00ff, 0xff0000, 0x0000ff, 0x000000];
        BARS[x * 8 / FB_W]
    } else {
        // grey ramp
        let g = (x * 255 / (FB_W - 1)) as u32;
        g << 16 | g << 8 | g
    }
}

/// Draw the test pattern into freshly allocated RAM and show it. Returns the framebuffer's physical address.
pub fn show_test_pattern() -> Option<usize> {
    let pa = crate::mem::alloc_contig(FB_PAGES, crate::mem::OWNER_KERNEL)?;
    kprintln!("[display] framebuffer: {} pages at {:#x} ({}x{} XRGB8888)", FB_PAGES, pa, FB_W, FB_H);
    let fb = pa as *mut u32;
    for y in 0..FB_H {
        for x in 0..FB_W {
            unsafe { write_volatile(fb.add(y * FB_W + x), pixel(x, y)) };
        }
    }
    crate::cache::clean(pa, FB_PITCH * FB_H); // the display engine reads RAM, not the CPU caches
    show_window(pa, FB_W, FB_H, FB_W, FB_H, 0, 0);
    Some(pa)
}

/// The desktop's framebuffer: 1024x768 XRGB8888 (what the userspace display protocol assumes), shown 1:1 in the middle of
/// the 1080p picture. Returns its physical address.
pub const DESK_W: usize = 1920;
pub const DESK_H: usize = 1080;
pub const DESK_PAGES: usize = DESK_W * DESK_H * 4 / crate::mem::PAGE;

/// Two buffers: the desktop draws into the *back* buffer; the display scans out the *front* buffer, which the display driver
/// updates from the back buffer at the start of a frame (so the picture never shows a half-painted state). Returns
/// (back, front) physical addresses.
pub fn desktop_framebuffer() -> Option<(usize, usize)> {
    let back = crate::mem::alloc_contig(DESK_PAGES, crate::mem::OWNER_KERNEL)?;
    let front = crate::mem::alloc_contig(DESK_PAGES, crate::mem::OWNER_KERNEL)?;
    for pa in [back, front] {
        unsafe { core::ptr::write_bytes(pa as *mut u8, 0, DESK_PAGES * crate::mem::PAGE) };
        crate::cache::clean(pa, DESK_PAGES * crate::mem::PAGE);
    }
    // the desktop is the picture size: shown 1:1
    let (dw, dh) = (DESK_W * 1080 / DESK_H, 1080);
    show_window(front, DESK_W, DESK_H, dw, dh, (1920 - dw) / 2, 0);
    Some((back, front))
}
