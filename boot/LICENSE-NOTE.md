# Licences of the files in `boot/`

- `rk3566-rock-3c.dtb`: built from the mainline Linux device tree (dual-licensed GPL-2.0 / MIT upstream), used here under
  GPL-2.0 (`LICENSE-GPL-2.0` in this folder).
- `u-boot.itb` and `idbloader.img` are not in this repository: they bundle Rockchip's proprietary, unmodified DDR-init and BL31
  blobs (redistributable, not GPL). `../scripts/build-uboot.sh` builds them from mainline U-Boot (GPL-2.0+) and `rkbin` (see
  `../PROVENANCE-ROCK3C.md` for the pinned versions).
