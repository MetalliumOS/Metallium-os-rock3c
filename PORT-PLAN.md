# ROCK 3C port plan

Goal: boot Metallium-OS on a ROCK 3C, see its display on a TV over HDMI, measure performance vs QEMU.

## Boot chain
BootROM -> `idbloader.img` (DDR blob + U-Boot SPL) -> `u-boot.itb` (U-Boot proper + BL31) -> `booti`
of the Metallium `Image`, DTB pointer in `x0`. Media: microSD.

## Milestones
1. Folder, licence, provenance (this commit).
2. Build U-Boot for `rock-3c-rk3566`; boot to U-Boot shell on UART2 (1.5 Mbaud, 3.3V USB-serial).
3. "Hello" `Image` from U-Boot over UART2.
4. DTB parser, RAM map from DTB, MMU, GICv3, generic timer, one core.
5. Secondary cores via PSCI (`smc`).
6. **HDMI, phase A (first sight on the TV):** have U-Boot bring up VOP2 + HDMI and a framebuffer
   (U-Boot video console), then hand the framebuffer address/size/stride/format to Metallium (from the
   DTB `simple-framebuffer` node U-Boot fixes up, or `bdinfo`). Metallium maps it as its existing
   framebuffer object and draws; the display hardware keeps scanning out after the jump, provided
   Metallium does not touch the display clocks, power domains or that memory. Replaces `gpu.rs`
   (virtio-gpu) with a "linear framebuffer" backend. Fixed mode (e.g. 1080p60 or the TV's EDID mode).
7. SD card driver (DWCMSHC/SDHCI), mount EROFS/LFS image.
8. **HDMI, phase B (native):** own VOP2 + DW-HDMI + Innosilicon HDMI PHY + CRU clock + EDID driver,
   mode setting, vsync/page flip. Large (Linux `rockchip_drm_vop2`, `dw_hdmi`, `inno_hdmi_phy` are
   the references here). Only if phase A shows it is worth it.
9. Ethernet (GMAC + RTL8211F), USB keyboard (xHCI/EHCI) for input on the TV.
10. Benchmarks (scheduler, memory, swap/zram, storage) on hardware vs QEMU.

## Notes
- Input: no virtio-input on hardware, so a keyboard needs USB host (milestone 9) or UART input
  meanwhile.
- Cache coherency differs from QEMU: the framebuffer needs cache maintenance or a non-cacheable
  mapping (`kernel/src/cache.rs` helps).
- RAM is not discovered through `fw_cfg` here; it comes from the DTB.

---
## Revision (2026-11-14): HDMI and USB are required, and U-Boot cannot give us a screen

Mainline U-Boot has **no VOP2/HDMI driver for RK3566/RK3568** (only clock code), so there is no
"U-Boot sets up the framebuffer" shortcut. Metallium needs its own drivers. Goal: TV + USB mouse + USB
keyboard. Order of work:

1. [done] U-Boot builds (`scripts/build-uboot.sh` -> `boot/`).
2. [DONE, verified on hardware 2026-11-14] `hello/` boots on the ROCK 3C via Armbian's bootloader and
   prints over UART2 (EL2, DTB at 0x08300000, 8 GB RAM); see `HARDWARE-NOTES.md`.
3. Fork the kernel/user into `metal/` here and re-lay out memory for RK3566: RAM from 0x0 (first
   2 MiB reserved for firmware), devices at 0xFD000000-0xFEFFFFFF, user window moved off RAM;
   GICv3 (GICD 0xFD400000, GICR 0xFD460000), UART2 (16550, reg shift 2), RAM map from the DTB.
4. USB: xHCI (DWC3, USB3 port) + EHCI/OHCI (USB2 ports), USB2 PHYs, hub, HID boot keyboard + mouse.
   Replaces `user/src/kbd.rs` (virtio-input).
5. HDMI: CRU clocks, power domain, VOP2, DW-HDMI TX, Innosilicon HDMI PHY, EDID over DDC, 1080p60,
   framebuffer in RAM. Replaces `user/src/gpu.rs` (virtio-gpu). Sources: RK3568 TRM + Linux
   `rockchip_drm_vop2.c`, `dw_hdmi*.c`, `phy-rockchip-inno-hdmi.c` (allowed here).
6. SD card (DWCMSHC/SDHCI) for storage, then Ethernet.

None of 3-6 can be tested in QEMU; each needs the board and a serial console.
