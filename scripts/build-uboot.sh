#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only
# Builds U-Boot for the ROCK 3C. Builds in a space-free temp dir because U-Boot's Makefile rejects
# source paths with spaces. Needs: aarch64-linux-gnu-gcc, dtc, bison, flex, python3-dev, and a venv
# with pyelftools setuptools pyyaml swig on PATH.
set -e
HERE="$(cd "$(dirname "$0")/.." && pwd)"
W="${TMPDIR:-/tmp}/rock3c-build"; mkdir -p "$W"
rsync -a --exclude .git "$HERE/third_party/u-boot/" "$W/u-boot/"
R="$HERE/third_party/rkbin/bin/rk35"
cp "$R/rk3568_bl31_v1.46.elf" "$R/rk3566_ddr_1056MHz_v1.26.bin" "$W/"
cd "$W/u-boot"
export CROSS_COMPILE=aarch64-linux-gnu- BL31="$W/rk3568_bl31_v1.46.elf" ROCKCHIP_TPL="$W/rk3566_ddr_1056MHz_v1.26.bin"
make O="$W/out" rock-3c-rk3566_defconfig
make O="$W/out" -j"$(nproc)"
mkdir -p "$HERE/boot"; cp "$W"/out/{idbloader.img,u-boot.itb,u-boot-rockchip.bin} "$HERE/boot/"
