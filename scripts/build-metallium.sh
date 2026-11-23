#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only
# Builds the Metal kernel for the ROCK 3C and packages it as a bootable arm64 Image (metallium/out/metal.img).
#
# The OS itself is the general tree's (../kernel, ../user, ../libs; its networking is the metallium-networking-userspace repository, which must sit next to the general tree): this folder only adds what is the board's own (metallium/overlay: drivers, the platform
# file, the linker script, the Cargo files). The build copies the general sources into metallium/stage and lays the overlay over them; a file in the overlay
# REPLACES the general tree's file of that name. Never edit anything in metallium/stage (it is thrown away on every build). See ../docs/BOARD-SYNC.md.
set -e
HERE="$(cd "$(dirname "$0")/.." && pwd)"
# the general tree: a Metallium-OS checkout given by METALLIUM_OS, else the folder this repository sits in (the old `rock 3c test` layout)
GENERAL="$(cd "${METALLIUM_OS:-$HERE/..}" && pwd)"
[ -d "$GENERAL/kernel" ] && [ -d "$GENERAL/libs" ] || { echo "no Metallium-OS tree at $GENERAL: set METALLIUM_OS to a checkout of https://github.com/anthonydarkoonx/metallium-os" >&2; exit 1; }
STAGE="$HERE/metallium/stage"
OVERLAY="$HERE/metallium/overlay"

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
# The general tree's user image takes the network driver from the networking repository (metallium-networking-userspace, next to the general tree) and
# re-exports it from main.rs. The board has its own driver (the overlay's netdrv.rs): drop the virtio one from that line and make the board's a module.
grep -q '^pub use metallium_net_services::{httpc, netd, netdrv, netring};$' "$STAGE/user/src/main.rs" \
    || { echo "user/src/main.rs of the general tree no longer re-exports the network driver as this script expects" >&2; exit 1; }
sed -i 's#^pub use metallium_net_services::{httpc, netd, netdrv, netring};$#pub use metallium_net_services::{httpc, netd, netring};\nmod netdrv; // (the board'"'"'s own: metallium/overlay/user/src/netdrv.rs)#' "$STAGE/user/src/main.rs"
# the general manifests, with the libs found from here, and not inside the general tree's workspace
for part in kernel user; do
    # (every relative path, the libs and anything else the general tree's manifest names, made absolute from where it was)
    sed -i "s#path = \"\.\./#path = \"$GENERAL/$part/../#g" "$STAGE/$part/Cargo.toml"
    grep -q '^\[workspace\]' "$STAGE/$part/Cargo.toml" || printf '\n[workspace]\n' >> "$STAGE/$part/Cargo.toml"
done

# A desktop (DESKTOP=<its repository>, e.g. ../GlieseWM) takes over the screen task, as `make run-window DESKTOP=...` does in the general tree: its library must have
# been built there first (`make desktop-lib desktop-programs disk DESKTOP=<it>` in the general tree, which also makes the disk image with its programs).
# (the general tree builds the user image position-independent, `-C relocation-model=pic` in its user/.cargo/config.toml; setting RUSTFLAGS replaces that, so it is repeated here)
DESKTOP_FLAGS="-C relocation-model=pic"
if [ -n "${DESKTOP:-}" ]; then
    DESKTOP_DIR="$(cd "$DESKTOP" && pwd)"
    DOUT="$DESKTOP_DIR/target-metallium-os/aarch64-unknown-none-softfloat/release"
    [ -f "$DOUT/libmetallium_desktop_boot.rlib" ] || { echo "no $DOUT/libmetallium_desktop_boot.rlib: run 'make desktop-lib DESKTOP=$DESKTOP' in $GENERAL first" >&2; exit 1; }
    DESKTOP_FLAGS="$DESKTOP_FLAGS --cfg desktop --extern metallium_desktop_boot=$DOUT/libmetallium_desktop_boot.rlib"
    for d in "$DOUT/deps" "$DOUT"/build/*/*/out; do [ -d "$d" ] && DESKTOP_FLAGS="$DESKTOP_FLAGS -L dependency=$d"; done
fi

# userspace first: the kernel embeds user/build/user.elf
USER_TARGET="${USER_TARGET_DIR:-$HERE/metallium/user-target}"
( cd "$STAGE/user" && RUSTFLAGS="$DESKTOP_FLAGS" CARGO_TARGET_DIR="$USER_TARGET" cargo build --release \
  && mkdir -p build && cp "$USER_TARGET/aarch64-unknown-none-softfloat/release/metallium-user" build/user.elf )
cd "$STAGE/kernel"
TARGET_DIR="${CARGO_TARGET_DIR:-$HERE/metallium/target}"
CARGO_TARGET_DIR="$TARGET_DIR" cargo build --release
ELF="$TARGET_DIR/aarch64-unknown-none-softfloat/release/metallium-kernel"
mkdir -p "$HERE/metallium/out"
OUT="$HERE/metallium/out/metal.img"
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
