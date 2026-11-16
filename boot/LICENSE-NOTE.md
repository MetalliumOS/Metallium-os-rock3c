# Licences of the files in `boot/`

- `u-boot.itb`, `idbloader.img`: built from U-Boot (GPL-2.0+; the full text is `LICENSE-GPL-2.0` in this folder) together with Rockchip's
  proprietary, unmodified DDR-init and BL31 blobs from `rkbin` (redistributable, not GPL). Corresponding source: U-Boot mainline, built by
  `../scripts/build-uboot.sh` (see `../PROVENANCE-ROCK3C.md` for the pinned versions).
- `rk3566-rock-3c.dtb`: built from the mainline Linux device tree (GPL-2.0 / MIT dual-licensed).
