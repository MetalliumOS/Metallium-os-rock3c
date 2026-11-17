# Provenance: ROCK 3C test port

Everything here is GPL-2.0-only (`LICENSE`; see `README.md`). Update this table whenever a file is added.

| component | source | licence | notes |
|---|---|---|---|
| `u-boot` (boot chain, `rock-3c-rk3566` defconfig) | upstream U-Boot, mainline (pin version when fetched) | GPL-2.0+ | built out of tree, shipped as a separate binary |
| DDR init blob (`rk3566_ddr_*.bin`) | Rockchip `rkbin` | proprietary, redistributable | unmodified, not in source tree |
| BL31 (`rk3568_bl31_*.elf`) | Rockchip `rkbin` / TF-A | proprietary / BSD-3 | unmodified |
| Device tree reference (`rk3566-rock-3c.dts`) | mainline Linux / U-Boot | GPL-2.0 (+MIT dual on many files) | reference for addresses and wiring |
| `boot/*.img, u-boot.itb` | built from the two rows above (U-Boot + rkbin DDR blob `rk3566_ddr_1056MHz_v1.26` + rkbin BL31 `rk3568_bl31_v1.46`) with `scripts/build-uboot.sh` | GPL-2.0+ and proprietary blobs | built, not yet booted on hardware |
| `third_party/tfa` | TF-A upstream, cloned, unused for now (BL31 comes from rkbin) | BSD-3-Clause | needs the dtc submodule to build |
| `hello/hello.S`, `scripts/*.sh` | original; the 64-byte Image header follows Linux's documented arm64 boot protocol; UART2 address/shift from U-Boot's `rock-3c-rk3566_defconfig` (`DEBUG_UART_BASE=0xFE660000`, shift 2) | GPL-2.0-only | boot test, untested on hardware |
| `third_party/armbian-dl/armbian-head.img` (first 20 MiB of an Armbian ROCK 3C image: Rockchip vendor U-Boot 2017.09 SPL/BL31/U-Boot) | Armbian community build 26.11.0-trunk.120 | GPL-2.0+ and proprietary Rockchip blobs | used unmodified as the working bootloader; copied into the SD image by `scripts/make-sd-image.sh` |
| `boot/rk3566-rock-3c.dtb` | built from mainline Linux DT in U-Boot's `dts/upstream` | GPL-2.0 / MIT | passed to the test Image |
| `HARDWARE-NOTES.md` | measurements from the real board | n/a | |
| Everything else | not yet written | | |

## Hardware facts used (to be filled with sources)
UART2 debug console, GICv3, PSCI-over-SMC, SDHCI/DWCMSHC, VOP2 + DW-HDMI, CRU/GRF/PMU: each entry
gets its TRM chapter or the Linux/U-Boot file it came from.
