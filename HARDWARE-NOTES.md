> **Note:** these notes are the board's measured facts and driver findings. The old GUI that ran on the board during bring-up (a taskbar desktop, later GlieseWM) is gone from the project; its parts were cut from this file. The desktop now is [Metallium-window-service](https://github.com/MetalliumOS/Metallium-window-service) (it replaced the earlier Eclipse-shell, which is retired).

# ROCK 3C: measured facts (first boot, 2026-11-14)

Measured on the real board by `hello/hello.img`, started from Armbian's bootloader (vendor U-Boot
2017.09, SPL + BL31 v1.44), so these are observations, not datasheet values.

| fact | value |
|---|---|
| RAM | 8 GB LPDDR4 (7.7 GiB reported). Banks: 0x0020_0000-0xF000_0000 and 0x1_0000_0000-0x2_0000_0000 |
| Entry state | EL2, MMU off, core 0 only, DTB pointer in x0 (U-Boot placed it at 0x0830_0000, size 0x1e000) |
| Image load address | 0x0040_0000 (it was loaded with `booti`, flag "place anywhere") |
| MPIDR core 0 | 0x8100_0000 |
| CNTFRQ | 24,000,000 Hz |
| Debug UART | UART2 @ 0xFE66_0000, 16550 style, reg shift 2, 1.5 Mbaud, TX and RX both work |
| Serial wiring | adapter RXD -> header pin 8 (board TX), adapter TXD -> pin 10 (board RX), GND pin 6 |
| Firmware reserved | 0x0 - 0x200000 (ATF at 0x40000+), anything below 0x200000 must not be used |
| USB seen by U-Boot | EHCI usb@fd800000, fd880000; OHCI fd840000, fd8c0000; DWC3 fcc00000, fd000000 (PHY missing under vendor U-Boot config) |
| Ethernet | ethernet@fe010000 (GMAC), eth1 |
| SD/eMMC controllers | dwmmc@fe2b0000 (SD), dwmmc@fe2c0000, sdhci@fe310000 (eMMC) |

## Boot setup that works
Armbian's bootloader sectors (64..32767 of its image) + our GPT + ext4 partition with
`/extlinux/extlinux.conf`, `/metal.img`, `/board.dtb`. See `scripts/make-sd-image.sh`
(`BOOTLOADER=<armbian image>`). The mainline U-Boot in `boot/` was never booted on hardware.
Vendor U-Boot cannot boot an Image without a DTB ("FDT and ATAGS support not compiled in").

## Dev notes
- This laptop's SD reader reports no insert events reliably: use `scripts/sd-swap.sh`.
- U-Boot's autoboot delay is 0 s, so stopping it from the serial console is a race.

## Kernel bring-up log
- **boot-01 (2026-11-14):** the ported Metallium kernel booted on the board: MMU on, KASLR moved the image, GICv3 +
  generic timer, zram self-tests PASS, 4 cores online over PSCI(smc), userspace servers started. The client then
  died with a data abort because `platform::interactive()` returned true (desktop mode, which needs GPU/VFS).
  Log: `metallium/logs/boot-01-first-kernel-boot.txt`.
- **boot-02 (2026-11-14):** conductor self-test suite on the board: 16 PASS, 18 FAIL, 1 SKIPPED
  (`metallium/logs/boot-02-selftests.txt`). PASS: shared memory, async IPC, capability revoke/grant limits, driver crash +
  restart, HEAP_GROW bounds, rings (batch, timeouts, polling, backpressure), priority inheritance, EL0 cache
  maintenance. FAIL, device missing (9): virtio-blk, storage, VFS, 6 display/IOMMU tests. FAIL, cause not yet known
  (7 swap tests, "-2" results; suspect the test wants ~64 MiB of RAM, as the skipped compaction test says). FAIL,
  needs a block device (2): lock-scaling benchmark, scheduler tests. The client died at the end writing the VFS page
  (no VFS). Worker heartbeat (40M-iteration loop) is steady at ~29.5 ticks (0.295 s) over 190+ beats, preemption works.

## Development loop (since 2026-11-14): no more card swaps
The SD card holds U-Boot (Armbian's) + `loader/loader.img` as `/metal.img`. The loader waits on the UART; 
`python3 scripts/metallium-load.py [--reset] metallium/out/metal.img` sends a kernel (81 KiB/s, ~13 s for 1 MB) and shows its
output. `--reset` first restarts a running board: three Ctrl-R bytes make the kernel reset through PSCI (UART2 RX
interrupt, `uart.rs`), "MRST" does it in the loader. Whole cycle about 45 s. Build: `scripts/build-metallium.sh`.
Only a hung kernel (before its UART interrupt is enabled, or with interrupts masked) needs the power button.

## Display probe (2026-11-14, `metallium/logs/display-01-probe.txt`)
Armbian's U-Boot leaves the video power domain and all display clocks ON, so no PMU/CRU setup is needed to touch the
controllers:
- PD_VO is ON (PMU status 0x98 bit 7 clear), bus-idle not requested. CLKGATE_CON(20) = CLKGATE_CON(21) = 0 (nothing gated).
- DW-HDMI TX at 0xFE0A0000 (registers 4 bytes apart): design 0x21, revision 0x1a, product 0xc1a0 (as Linux expects),
  PHY_STAT0 = 0x2 -> **hot-plug detect = 1: the TV is seen**.
- VOP2 at 0xFE040000: VERSION_INFO 0x40158023, REG_CFG_DONE 0x8000.
- PLLs: VPLL = 500 MHz (refdiv 2, fbdiv 125, postdiv1 3, postdiv2 1), HPLL = 528 MHz; DCLK_VOP0 currently selects HPLL.
  For 1080p60 (148.5 MHz) VPLL has to become 594 MHz (refdiv 1, fbdiv 99, postdiv1 4) and DCLK_VOP0 = VPLL / 4.

## HDMI works (2026-11-14, `metallium/logs/display-02-hdmi-blue.txt`)
`display::start()` brings up 1080p60 on HDMI0 from the kernel: **the TV showed a solid blue picture** (VOP2 background).
Sequence that worked, in order: HPLL -> 148.5 MHz (PMUCRU 0xFDD00000: CON0 0x40, CON1 0x44, MODE 0x80; refdiv 1,
fbdiv 99, postdiv1 4, postdiv2 4, dsmpd 1; was 594 MHz) -> DW-HDMI interrupt mutes + PHY i2c master init -> VOP2 (OTP_WIN_EN,
auto-gating off, DSP_IF_EN/POL = HDMI from VP0, VP0 timing + post-process, background colour, CFG_DONE, DSP_CTRL = 15)
-> DW-HDMI frame composer / PHY (type id 0xf3 "HDMI 2.0 TX PHY", svsret) / video path in DVI mode (no infoframes).
PHY lock true, PHY_STAT0 = 0xf3 (hpd + all 4 rx-sense bits). The register constants are generated from Linux's headers by
`scripts/gen-regs.py`.
Not done yet: a window with a framebuffer, EDID, HDMI-mode infoframes/audio, other resolutions.

## Framebuffer works (2026-11-14, `metallium/logs/display-03-test-pattern.txt`)
Esmart0 window on video port 0 shows a 1920x1080 XRGB8888 buffer in RAM (2025 contiguous pages from `mem::alloc_contig`,
cleaned from the data cache after drawing): **the TV shows the test pattern** (colour bars, grey ramp, white border, corner
markers; colours and orientation correct, no cropping). Window/overlay registers are double buffered: they read back the old
values until the next vsync after CFG_DONE. Colour order: memory B,G,R,X (little-endian 0x00RRGGBB), RB_SWAP = 0.

## Disk image as initrd, RAM disk (2026-11-14, `metallium/logs/desktop-01-on-tv.txt`)
The OS ran from a RAM disk on the TV at 1024x768. How: U-Boot loads `disk.img` as the extlinux `initrd` (`INITRD=` in make-sd-image.sh);
the kernel finds it through the device tree (`fdt.rs`, `/chosen/linux,initrd-start|end`; boot.S saves x0 in `dtb_ptr`) and copies it
into managed RAM as the "blk" object; userspace `blk_driver` is a RAM-disk driver (copies between the disk and the caller's
buffer). The display is an XRGB8888 buffer on the Esmart0 window; userspace `gpu_driver` only writes the presented rectangle back from the
data cache. A stub input driver answers `INPUT_POLL` with "nothing". Self-test suite (`platform::interactive() == false`): 83 PASS, 9 FAIL
(fault-injection tests that need a real device).
Writes to /data go to the RAM copy only (lost at reset).

## USB works: keyboard and mouse (2026-11-14)
- U-Boot leaves the USB 2.0 PHYs **suspended** (usb2phy1 GRF 0xFDCA8000: CON0/CON1 bits 8:0 = 0x1d1; "disable suspend" = 0x1d2)
  and the EHCI/OHCI controllers **stopped**; nothing is visible until `usb::init()` (kernel, boot time) powers the PHYs,
  sets GPIO0_PC5/PC6 (VBUS, PC5 was already high), resets the EHCIs and sets CONFIGFLAG = 0 (ports go to the OHCI companions).
- Userspace driver (`metallium/user/src/kbd.rs`): OHCI (two controllers, one port each, 0xFD840000 / 0xFD8C0000) for low/full-speed HID
  boot keyboards and mice: HCCA + endpoint/transfer descriptors in one uncached DMA page, port reset, GET_DESCRIPTOR /
  SET_ADDRESS / SET_CONFIGURATION / SET_PROTOCOL(boot), interrupt endpoints through an 8-deep TD ring, pointer acceleration
  (1x up to 3 counts per 10 ms, then up to 4x), software key repeat (500 ms, then 30/s). Both black USB 2.0 ports work.
- xHCI (DWC3) controllers at 0xFCC00000 / 0xFD000000 (blue USB 3.0 port and OTG): the kernel releases their resets, ungates
  their clocks (CRU CLKGATE_CON(10), SOFTRST_CON(9) bits 4/5) and puts the DWC3 core in host mode (GCTL.PRTCAPDIR = 1; it
  comes out of reset in device mode); the userspace xHCI driver starts both (xHCI 1.10, 64-byte contexts, 2 ports each) and has
  enumeration + HID polling written, but no device has been plugged into the blue port yet, so that path is untested.
- Display tearing: the scanned-out buffer was drawn into directly. Now double buffered: the OS draws into a back buffer, the
  gpu driver copies damaged rectangles to the front buffer at the VOP2 frame-start flag (VP0 INT_RAW_STATUS bit 0) and cleans the
  cache. New syscall SLEEP_US (44) for sub-tick sleeps keeps the CPU at ~2% while dragging.

## Standalone boot and the one-card workflow (2026-11-14)
`rock3c-standalone.img` (= `INITRD=<parent>/disk.img BOOTLOADER=third_party/armbian-dl/armbian-head.img scripts/make-sd-image.sh
metallium/out/metal.img rock3c-standalone.img`) boots with nothing connected: Armbian's U-Boot -> extlinux -> `/metal.img` (the Metallium kernel) with
`/board.dtb` and `/disk.img` (initrd). Power-on to a running system: about 15 s. The kernel waits 400 ms at start
(`kloader.rs`, "[kloader] listening") for a kernel on the serial line: `python3 -I scripts/metallium-load.py --reset metallium/out/metal.img`
resets the running board (Ctrl-R x3), catches that window and replaces the kernel (~13 s transfer). So development needs no card
swaps and the same card works standalone. The serial-only loader (`loader/`) is obsolete (kept for reference).
A 1024x768 buffer is scaled by the VOP2 (Esmart0 scaler, bicubic horizontal / bilinear vertical) to 1440x1080, centred (4:3, black bars).

## SD card storage (2026-11-14)
U-Boot leaves SDMMC0 (DesignWare MSHC, `0xFE2B0000`, 4-bit bus, source `cpll_50m`) with the card selected and in the transfer state,
so the driver (`metallium/user/src/sdcard.rs`, FIFO transfers, CMD17/18/24/25, no card re-initialisation) only sets the clock divider to 25 MHz.
Layout: partition 1 = boot (extlinux, kernel, dtb, initrd), **partition 2 = 20480 raw sectors at sector 294912 = Metal's
persistent /data region** (sector 0: marker "METALSD1" + region size; then the 11264 sectors of the disk image's log-structured store).
The block driver restores that region into the RAM disk at boot (5.5 MiB in ~1.2 s, ~4.6 MB/s) -- or initialises it from the initrd's copy
the first time (4.6 s) -- and writes every later /data write through to the card. /system stays read-only in RAM. Re-flashing the
card image resets /data to the factory contents. Sector reads of the GPT worked straight away: sector 0 = 0xaa55, sector 1 = "EFI PART".
Not done: SD hot-plug, errors beyond "write failed" status, using the card for /system.

## eMMC install (2026-11-14)
The ROCK 3C has a 29.1 GiB eMMC (Samsung "BJTD4", MMC 5.1, HS200, 8-bit; DesignWare SDHCI `sdhci@fe310000` at 0xFE310000). It held an
Armbian/Radxa Linux install (bootfs + 28.9 GiB root); **it was wiped on request** and replaced by the Metal SD image: U-Boot's `mmc read` of
sectors 0..315391 from the SD card into RAM, `mmc write` to the eMMC, read back, CRC32 identical (`eda7a5a0`). The boot ROM tries eMMC before SD, so the
board now boots from the eMMC with the SD card removed (SPL: "Trying to boot from MMC2 ... mmc_init: -123" = no SD, then eMMC).
`scripts/uboot-shell.py` catches the U-Boot prompt (autoboot has no delay: it resets and retries) and runs commands;
`scripts/install-emmc.sh [--all]` repeats the copy from an SD card (default keeps the eMMC's /data area).
eMMC driver (`metallium/user/src/emmc.rs`): standard SDHCI registers, PIO, reusing the state U-Boot leaves (it booted from the eMMC). The block
driver prefers the eMMC for the persistent /data region and falls back to the SD card. Restore at boot: 5.5 MiB in 0.65 s.
Verified: live blocks 499 -> 574 across a reset. Workflow now: develop with `metallium-load.py` (no card needed); to update the standalone system, `dd` a new image to
an SD card, insert it, run `scripts/install-emmc.sh`, remove the card.
Recovery: the SD image alone still boots the board if the eMMC is empty or damaged (boot ROM falls back to SD).

## Ethernet works (2026-11-14)
GMAC1 (DesignWare EQoS, 0xFE010000, MAC version 0x3051) + Realtek RTL8211F (PHY id 0x001cc916 at MDIO address 1; reset GPIO3_PC0 released by U-Boot).
U-Boot leaves pins, GRF (GMAC1_CON0 = 0x2747 delays, CON1 = 0x13 RGMII) and the PHY configured; the kernel only hands the driver the MAC/DMA registers (2 pages),
uncached descriptor memory, the packet buffers and one CRU page (RGMII speed divider: CLKSEL_CON(33) bits 5:4 = 0 / 2 / 1 for 1000 / 100 / 10 Mbit/s).
Userspace driver `metallium/user/src/gmac.rs` replaces the virtio one with the same ring interface to `netd` (RX slot i <-> RX descriptor i, frames at offset 12 of a 2 KiB
slot); PHY link via MDIO (BMSR + RTL8211F PHYSR page 0xa43 reg 0x1a), MAC/DMA set up as in U-Boot's eqos_start, interrupt = GIC id 64 (SPI 32).
Verified with the laptop as DHCP server (NetworkManager "shared" profile `metallium-share` on eno1, 10.42.0.1/24): link up 1000 Mbit/s full duplex, DHCP
DISCOVER/OFFER/REQUEST/ACK (10.42.0.221 for MAC 02:4d:65:74:61:6c), ping 4/4, 0.3 ms.
The MAC address is a fixed locally administered one (02:4d:65:74:61:6c): two boards on one LAN would clash.

## Hardware random numbers (2026-11-14)
Cortex-A55 has no RNDR (needs Armv8.5) and the board has no virtio-rng, so the kernel was seeding from the counter alone ("[rand] WARNING ...") and `GETRANDOM`
(used by TLS) refused to answer. Now `metallium/kernel/src/trng.rs` drives the RK3566 TRNG (`rng@fe388000`; clocks CLKGATE_CON(9) bits 10/11,
resets SOFTRST_CON(6) bits 12/13; RNG_CTL 0x400 = 256-bit | ENABLE, START bit 0, DOUT at 0x410, sample count 1000): `platform::bytes("opt/metallium/seed")`
absorbs 8 raw 32-byte reads into the ChaCha20 generator (conditioning: the raw bits are only ~87 % FIPS-clean) and returns 32 bytes -- after a health check
(blocks must differ, 2048 bits within 866..1182 ones; a stuck source is refused and the old weak path is used). KASLR and `rand::init` both use it:
"[rand] layouts seeded from: hardware-TRNG counter", no warning. Boot log shows "[trng] health check ...".
Still missing for HTTPS: the wall clock (no RTC read, no NTP): `timer::wall_ns()` is None so the HTTPS client cannot check certificate dates.

## Network time (2026-11-14)
No battery-backed RTC is read on this board, so `netd` runs an SNTP client (`services/src/netd.rs` in the Metallium-networking repository, `Ntp`): once DHCP has given an address it resolves
pool.ntp.org (then time.cloudflare.com, time.google.com on failure), sends a 48-byte UDP request to port 123 with a random nonce from GETRANDOM (checked
against the answer's originate timestamp, mode/stratum/LI validated), adds half the measured round trip, and calls the new kernel syscall SETTIME (45; only the
network service, role 19, may; value limited to 2024..2100). Repeats hourly. Boot log: "[ntp] clock set from pool.ntp.org (...)": e.g. 2026-11-14 19:11:50 UTC, 204 ms.
The wall clock is lost at power-off (set again at the next boot once the network is up); `timer::wall_ns()` is None until then, so HTTPS needs the network first.

## HDMI audio (verified audible on the TV, 2026-11-14)
- HDMI TX switched from DVI to HDMI mode (AVI infoframe: RGB, 16:9, full range, VIC 16); audio path in `display.rs::audio_prepare`
  (I2S input, 64 fs, N=6144 @148.5 MHz, CTS automatic, audio clock enabled).
- Audio source is the SoC's I2S0_8CH (0xFE400000), master: clk_i2s0_8ch_tx_src = GPLL, fractional 128/12375 -> MCLK 12.288 MHz,
  BCLK = MCLK/4, LRCK = 64 BCLK = 48 kHz, 16 bit stereo, one 32-bit TXDR write = L (low half) | R (high half).
- `display::audio_test(ms)` plays a polled 440 Hz tone (now commented out in main.rs). Next: userspace audio service + play command
  (needs IRQ/DMA-fed FIFO instead of polling).

## Audio service + `play` (2026-11-14, tone verified on the TV)
- Kernel: `display::audio_clocks()` at boot (HDMI audio path + I2S0 clocks); objects OBJ_AUDIO_MMIO (I2S0 page), OBJ_AUDIO_RING
  (65 pages, DMA kind), IRQ_AUDIO (SPI 52), endpoint EP_AUDIO (=21; dynamic endpoints now start at 22, NEP 38); task 26 `audiod`
  (role 20); the shell (role 13) holds EP_AUDIO send in slot 10 and the ring in slot 11.
- Userspace `metallium/user/src/audio.rs`: `audiod` empties the shared ring into the I2S TX FIFO on the "FIFO nearly empty" IRQ
  (threshold 16 of ~28); client `Player` writes frames and kicks the service only when it is idle; WAV parser + converter
  (8/16/24/32-bit PCM, mono/stereo, linear resampling to 48 kHz, volume).
- Shell: `play -t [HZ [SEC]]` (verified audible), `play [-v PERCENT] FILE.wav` (parser/resampler NOT yet tried on hardware:
  there is no way yet to get a WAV onto the board; /system is read-only and built by the clean tree).

## `download` and `play URL` (2026-11-14, streaming WAV over HTTP verified audible)
- The shell (role 13) has its own boot-time network session (`spawn::boot_net_page`; endpoint slot 12, session page slot 13).
- `services/src/httpc.rs` (Metallium-networking): polling HTTP/1.0 client over netd (DNS, TCP, redirects, plain http:// only).
- `download http://host[:port]/path [FILE]` saves into the data store (only ~5 MiB there); `play http://...wav` streams without storing.
- Test server: `python3 -m http.server 8000 --bind 10.42.0.1` in a dir with a WAV (laptop `metallium-share` link).

## Blue USB3 port (xHCI1, fd000000) — 2026-11-14, NOT working yet
- Fixed: usb2phy0 *host* port (GRF 0xFDCA0004) was left suspended (0x1d1); writing 0x1ff<<16|0x1d2 in `usb::xhci_prepare` makes
  devices visible (PORTSC connect, reset, speed detect: LS keyboard speed 2, HS flash drive speed 3).
- Enable Slot works. Address Device (BSR=0) never completes and the output context stays zero; with BSR=1 the command completes
  but the following GET_DESCRIPTOR control transfer at address 0 also never completes => no bus transactions flow, for LS and HS
  devices alike. Command ring, event ring and context DMA are fine. 8-bit vs 16-bit UTMI (GUSB2PHYCFG) makes no difference.
- Untried ideas: combphy1 (USB3 PIPE PHY) init, GUCTL/GFLADJ/GSBUSCFG settings, USB_GRF USB3OTG1_CON1 bits, usb2phy0 reset lines
  (SRST_USB2PHY0_POR/_USB3OTG1), PHY tuning registers of the vendor kernel.
- Diagnostics left in `kbd.rs` (`[xhciN] port PORTSC` change log, dump on command timeout).

## Wrap-up of the session (2026-11-14)
- The display is now 1920x1080 shown 1:1 (kernel `display::DESK_W/H`, user `gpu::W/H`, FRONT_VA moved to 0xBD00_0000, SURFACE_PAGES 8000). NOT yet confirmed on the TV by the user.
- Open: blue USB3 port (see above); debug probes still in the boot log (`net::probe`, `usb`, xHCI dumps).

## Layout 4 and a disk image over the serial line (2026-11-15)
- The fork follows the parent tree's disk layout 4 (system partition 6 MiB, data from sector 13312: `storage.rs` `ROFS_SECTORS` / `LFS_BASE`, `main.rs` `LFS_FIRST`, loader `MAX_FILE` 8 MiB, program manager heap 4096 pages). The persisted /data region's marker records `LFS_FIRST`, so the old region on the eMMC is reinitialised once from the new disk image (settings reset).
- `kloader` takes a disk image before the kernel: frame "MDSK", size, checksum, payload (acknowledged per 512 bytes) goes to 0x0600_1000 with a record at 0x0600_0000 (`fdt::initrd` prefers it, and `obj.rs` clears the record once the RAM disk is copied, so a later standalone boot uses the card's disk). `metallium-load.py --disk FILE` sends it; `--bootstrap` first sends the kernel alone (a running kernel that predates MDSK cannot take a disk), then the disk and kernel again to the new kernel's own window. 12 MiB takes about 2.5 minutes. Nothing is written to the eMMC or SD card: a power cycle goes back to the stored system.

## boot-03 (2026-11-20): MetalliumOS with a desktop on the board (`metallium/logs/boot-03-gliesewm-on-board.txt`)
The overlay was brought up to the general tree of that day (device-tree contract: `kmain(dtb)`, per-core stacks from RAM, new platform hooks, 16-bit object ids,
session pages that scale with the task slots; see `docs/BOARD-SYNC.md` in [Metallium-kernel](https://github.com/MetalliumOS/Metallium-kernel/blob/main/docs/BOARD-SYNC.md)) and a desktop linked in
(`DESKTOP=<its repository> scripts/build-metallium.sh`, after `make desktop-lib desktop-programs disk DESKTOP=<it>` in the general tree for the library and the disk image).
Sent over the serial loader with `scripts/metallium-load.py --reset --disk <disk.img> metallium/out/metal.img`. Result: 4 cores over PSCI, GICv3, TRNG health check OK,
HDMI 1080p60, the desktop up at 1920 x 1080, the USB keyboard and mouse found by the board's own drivers. The board's input driver does not
implement `INPUT_WAIT` (the desktop falls back to sleeping 10 ms when idle). All four cores are modelled as efficiency cores (`core_is_little` answers true).

Data survives a power cycle on the board (2026-11-20, tested by the owner): a config file changed on the board was still there after cycling the power. `fetch` shows the board's own names (display `VOP2 + DW-HDMI`, storage `initrd + eMMC/SD`) and `IOMMU none (no Arm SMMU; DMA unconfined)`: the RK3566 has no Arm SMMU and no Rockchip IOMMU is driven, so the board's DMA masters (eMMC/SD, GMAC, USB, I2S) are not confined as they are on QEMU.

## Following the general tree, 2026-12-11 (compiled, not run on the board)

The overlays had fallen behind the general tree (block and network rings, five-page file sessions, new `make_sessions`, `reboot_bootloader`) and the board image did not build. Now:
- `kernel/src/platform.rs`: the VFS/system-image/lfs objects and the three block buffers (`BLK_BUF_PAGES + 1` pages, the last one for the client's rings) are real memory as in the general `setup_blk`; the network ring page is a real page; `make_sessions` takes the stride; `reboot_bootloader` is a plain PSCI restart.
- `user/src/blk.rs`: serves the clients' `dring` request rings (`BLK_ATTACH` with the protocol version and an instance number, `BLK_KICK`, read/write/flush) besides the older one-request calls. A request is a copy to or from the RAM disk and, inside the `/data` region, a write to the eMMC or SD card that has finished before the completion is pushed; a flush therefore only answers. (The eMMC's own cache is not flushed: not done.)
- `user/src/netdrv.rs`: frames go to `netd` as `OP_RX` entries and come back as `OP_TX`, on the shared `dring` page; room for every transmit in flight is kept in the completion ring; the protocol version is written. A link change completes what was queued.
- `GPU_HELLO` and `INPUT_HELLO` answered. Not done on the board: fences, asynchronous present, `GPU_FLIP` (Eclipse falls back to plain presents).
Verified only by `scripts/build-metallium.sh` succeeding against the general tree at its 2026-12-11 state. Next on the board: load it with `metallium-load.py` and look for `[blk] ...`, `[net] link up`, `[eclipse] up`.

### First run of the ring drivers on the board, 2026-12-11
Booted from U-Boot over the serial line without installing anything: at the prompt `loady` (YMODEM, 1.5 Mbaud: the kernel 30 s, the 12 MiB disk 146 s) to 0x02000000 and 0x12180000, `fdt move` of U-Boot's own tree to `$fdt_addr_r`, `booti 0x02000000 0x12180000:<size> 0x12000000`. (A reset from a running Metallium goes back to U-Boot and its eMMC Linux: this U-Boot is mainline 2026.10 with the eMMC's Arch install, not Armbian's.)
- Block on `dring`: rofs and lfs mount through the rings, the VFS tests pass (including system-image runs), `/data` restored from the eMMC at the next boot (5632 KiB in 63 ticks). The first run wrote the region to the eMMC at sector 294912, inside what the Arch install had there.
- U-Boot's `dhcp` with no cable leaves the MAC stopped (GMAC1 aclk reset asserted, GRF CON0/CON1 cleared); `platform/net.rs` `probe()` now releases the reset and writes the RGMII values itself (CON0 0, CON1 0x10) when it finds that. Result: MAC version 0x3051, PHY id 001c:c916.
- **Ethernet verified through the `dring` net driver** (cable to the laptop, NetworkManager `metal-share` on eno1): link 1000 Mbit/s full duplex, DHCP lease 10.42.0.221, NTP set the clock, ping from the laptop. The first try with the MAC's own delay lines on (GRF CON1 0x13, as the old Armbian boot had) sent frames the laptop never saw and received nothing: this U-Boot's device tree says `rgmii-id` (the PHY adds the delays, U-Boot's driver configures it so) and the MAC must add none: CON0 0, CON1 0x10. The net driver prints a status line and the MAC's counters every 5 s (frames taken from netd, sent, received; MTL and MAC debug words, MMC counters).
- (Old line, superseded:) no cable was plugged in at first. HDMI: the PHY i2c writes time out and the PLL does not lock with this U-Boot (it does not set up the display clocks the way Armbian's did): not looked at.


### Block driver loop: a client with a corrupt completion ring, 2026-12-11
Found on the phone (same loop): a client whose completion ring reports no space because its consumer index is corrupt (the protocol test rewrites the ring page) was skipped, never dropped, so the driver spun without ever calling `recv`. It is dropped now. Compiled only on this board; the self-test suite has not been run here with the rings.
