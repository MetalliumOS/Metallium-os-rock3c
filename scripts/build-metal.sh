#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only
# Builds the Metal kernel for the ROCK 3C and packages it as a bootable arm64 Image (metal/out/metal.img).
#
# The OS itself is the general tree's (../kernel, ../user, ../libs): this folder only adds what is the board's own (metal/overlay: drivers, the platform
# file, the linker script, the Cargo files). The build copies the general sources into metal/stage and lays the overlay over them; a file in the overlay
# REPLACES the general tree's file of that name. Never edit anything in metal/stage (it is thrown away on every build). See ../docs/BOARD-SYNC.md.
set -e
HERE="$(cd "$(dirname "$0")/.." && pwd)"
# the general tree: a Metal OS checkout given by METAL_OS, else the folder this repository sits in (the old `rock 3c test` layout)
GENERAL="$(cd "${METAL_OS:-$HERE/..}" && pwd)"
[ -d "$GENERAL/kernel" ] && [ -d "$GENERAL/libs" ] || { echo "no Metal OS tree at $GENERAL: set METAL_OS to a checkout of https://github.com/anthonydarkoonx/metal-os" >&2; exit 1; }
STAGE="$HERE/metal/stage"
OVERLAY="$HERE/metal/overlay"

assemble() { # assemble <kernel|user>
    local part="$1"
    rm -rf "$STAGE/$part/src"
    mkdir -p "$STAGE/$part"
    cp -a "$GENERAL/$part/src" "$STAGE/$part/src"
    [ -d "$GENERAL/$part/.cargo" ] && { rm -rf "$STAGE/$part/.cargo"; cp -a "$GENERAL/$part/.cargo" "$STAGE/$part/.cargo"; }
    for f in build.rs linker.ld link.ld Cargo.toml; do
        [ -f "$GENERAL/$part/$f" ] && cp -a "$GENERAL/$part/$f" "$STAGE/$part/$f"
    done
    cp -a "$OVERLAY/$part/." "$STAGE/$part/"
}
assemble kernel
assemble user
# the general manifests, with the libs found from here, and not inside the general tree's workspace
for part in kernel user; do
    # (every relative path, the libs and anything else the general tree's manifest names, made absolute from where it was)
    sed -i "s#path = \"\.\./#path = \"$GENERAL/$part/../#g" "$STAGE/$part/Cargo.toml"
    grep -q '^\[workspace\]' "$STAGE/$part/Cargo.toml" || printf '\n[workspace]\n' >> "$STAGE/$part/Cargo.toml"
done

# userspace first: the kernel embeds user/build/user.elf
USER_TARGET="${USER_TARGET_DIR:-$HERE/metal/user-target}"
( cd "$STAGE/user" && CARGO_TARGET_DIR="$USER_TARGET" cargo build --release \
  && mkdir -p build && cp "$USER_TARGET/aarch64-unknown-none-softfloat/release/metal-user" build/user.elf )
cd "$STAGE/kernel"
TARGET_DIR="${CARGO_TARGET_DIR:-$HERE/metal/target}"
CARGO_TARGET_DIR="$TARGET_DIR" cargo build --release
ELF="$TARGET_DIR/aarch64-unknown-none-softfloat/release/metal-kernel"
mkdir -p "$HERE/metal/out"
OUT="$HERE/metal/out/metal.img"
aarch64-linux-gnu-objcopy -O binary "$ELF" "$OUT"
START=$(aarch64-linux-gnu-nm "$ELF" | awk '$3=="__kernel_start"{print $1}')
END=$(aarch64-linux-gnu-nm "$ELF" | awk '$3=="__kernel_end"{print $1}')
python3 - "$OUT" "$START" "$END" <<'PY'
import struct, sys
path, start, end = sys.argv[1], int(sys.argv[2], 16), int(sys.argv[3], 16)
d = bytearray(open(path, 'rb').read())
assert d[56:60] == b'ARM\x64', "no arm64 Image header at the start of the file"
d[16:24] = struct.pack('<Q', end - start)       # image_size includes .bss and the stacks
open(path, 'wb').write(d)
print(f"Image: {len(d)} bytes in the file, image_size {end-start:#x}")
PY
ls -l "$OUT"
