# MetalliumOS drivers: Radxa ROCK 3C

> Part of [MetalliumOS](https://github.com/MetalliumOS). A board port: it is not in the top-level [MetalliumOS](https://github.com/MetalliumOS/MetalliumOS) clone, because the QEMU build does not need it.

The board port of [MetalliumOS](https://github.com/MetalliumOS/Metallium-kernel) to the Radxa ROCK 3C (Rockchip RK3566, 4x
Cortex-A55), with HDMI output: the boot loader stages, the kernel and user-space overlays (display, eMMC and SD, USB keyboard,
Ethernet, audio, the random number generator, the device tree reader) and the scripts that build, install and load it.

The drivers were ported from Linux and U-Boot drivers, so **this whole repository is licensed GPL-2.0-only** (`LICENSE`).
Every source file carries an `SPDX-License-Identifier: GPL-2.0-only` header, and where each one comes from is listed in
`PROVENANCE-ROCK3C.md`. MetalliumOS itself (Apache-2.0 OR MIT) contains none of this code, and nothing from here goes back into
it: a driver for the main tree is rewritten from the hardware manuals.

`metallium/overlay/` is laid over a checkout of MetalliumOS by `scripts/build-metallium.sh`. The U-Boot image is not kept here (it bundles
Rockchip's proprietary DDR-init and BL31 blobs from `rkbin`): `scripts/build-uboot.sh` builds it from mainline U-Boot at the
version pinned in `PROVENANCE-ROCK3C.md`. See `PORT-PLAN.md` and `HARDWARE-NOTES.md` for the state of the port.

## Building

```sh
git clone https://github.com/MetalliumOS/Metallium-kernel.git
git clone https://github.com/MetalliumOS/Metallium-networking.git   # next to Metallium-kernel: the stack, `netd` and the HTTP client
git clone https://github.com/MetalliumOS/MetalliumOS-rock3c.git
METALLIUM_OS=$PWD/Metallium-kernel MetalliumOS-rock3c/scripts/build-metallium.sh
```

(Without `METALLIUM_OS`, the scripts take the folder this repository sits in as the MetalliumOS tree, as when it was `rock 3c test/`
inside it.)
