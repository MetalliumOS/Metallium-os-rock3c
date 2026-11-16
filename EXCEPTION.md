# GPL exception for `rock 3c test/`

The rest of this repository is Apache-2.0 OR MIT and contains no code copied or derived from Linux
or other copyleft sources (see `../PROVENANCE.md`). **This folder is the single exception.**

## Purpose
Test how Metal OS performs on real hardware (Radxa ROCK 3C, Rockchip RK3566, 4x Cortex-A55) instead
of QEMU, with HDMI output to a TV. It is a test port, not a release artefact.

## Scope
- Applies only to this directory and its subdirectories.
- Code here that is copied or derived from U-Boot, the Linux kernel (drivers, device trees) or other
  GPL-2.0 sources is licensed **GPL-2.0-only** (`LICENSE-GPL-2.0`) and carries an SPDX header.
- Files that are entirely original keep the project licence, but any binary that links GPL-derived
  code is GPL as a whole.

## Rules
1. **One-way flow.** Code from the parent tree may be used here. Nothing from this folder (including
   anything written while reading Linux/U-Boot source) goes back to the parent tree. A parent-tree
   version of a driver must be rewritten from the TRM/spec.
2. **Separation by default.** U-Boot is built and shipped as a separate binary; the Metal kernel
   `Image` is loaded by it, not linked with it. GPL-derived Rust drivers are allowed here but must be
   listed in `PROVENANCE-ROCK3C.md` and built into the port's own artefacts only.
3. **Log every source.** Each file, its source (TRM / U-Boot / Linux file + version / original), and
   its licence goes into `PROVENANCE-ROCK3C.md` when it is added.
4. **Proprietary blobs** (Rockchip DDR init, BL31) are redistributable binaries from `rkbin`, kept
   outside the source tree, never modified, and listed as such.
5. **Don't ship.** Images from this folder are not distributed without GPL source offers for the GPL
   parts.
