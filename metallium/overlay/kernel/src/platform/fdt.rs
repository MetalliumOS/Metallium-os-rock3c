// SPDX-License-Identifier: GPL-2.0-only
//! A minimal flattened-device-tree reader (Devicetree Specification, chapter 5): just enough to find the initrd U-Boot
//! announces in `/chosen` and to list the memory the firmware describes.
use core::ptr::read_volatile;

extern "C" {
    static dtb_ptr: u64;
}

fn be32(a: usize) -> u32 {
    u32::from_be(unsafe { read_volatile(a as *const u32) })
}

fn cstr(a: usize) -> &'static [u8] {
    let mut n = 0;
    while unsafe { read_volatile((a + n) as *const u8) } != 0 {
        n += 1;
    }
    unsafe { core::slice::from_raw_parts(a as *const u8, n) }
}

/// Address of the blob the bootloader handed over, if it looks like a device tree.
pub fn blob() -> Option<usize> {
    let p = unsafe { read_volatile(&dtb_ptr) } as usize;
    (p != 0 && be32(p) == 0xd00d_feed).then_some(p)
}

/// Value of a property of the node `/chosen` (cells 4 or 8 bytes wide, big endian) as a number.
fn chosen_u64(name: &[u8]) -> Option<u64> {
    let base = blob()?;
    let (off_struct, off_strings, size_struct) = (be32(base + 8) as usize, be32(base + 12) as usize, be32(base + 36) as usize);
    let (mut p, end) = (base + off_struct, base + off_struct + size_struct);
    let mut depth = 0usize;
    let mut in_chosen = false;
    while p < end {
        let tok = be32(p);
        p += 4;
        match tok {
            1 => {
                // FDT_BEGIN_NODE: NUL-terminated name, padded to 4 bytes
                let n = cstr(p);
                depth += 1;
                if depth == 2 && n == b"chosen" {
                    in_chosen = true;
                }
                p += (n.len() + 1 + 3) & !3;
            }
            2 => {
                if depth == 2 {
                    in_chosen = false;
                }
                depth = depth.saturating_sub(1);
            }
            3 => {
                let (len, nameoff) = (be32(p) as usize, be32(p + 4) as usize);
                let data = p + 8;
                if in_chosen && cstr(base + off_strings + nameoff) == name {
                    return match len {
                        4 => Some(be32(data) as u64),
                        8 => Some((be32(data) as u64) << 32 | be32(data + 4) as u64),
                        _ => None,
                    };
                }
                p = data + ((len + 3) & !3);
            }
            4 => {}
            _ => return None, // FDT_END or garbage
        }
    }
    None
}

/// The `want`-th range `(start, end)` of the `reg` properties of the tree's memory nodes (`/memory@...`), in the order the tree lists them (U-Boot fixes the banks it found in). Reads with plain loads
/// of aligned words and bytes only: callable with the MMU off.
pub fn memory_bank(want: usize) -> Option<(u64, u64)> {
    let base = blob()?;
    let (off_struct, off_strings, size_struct) = (be32(base + 8) as usize, be32(base + 12) as usize, be32(base + 36) as usize);
    let (mut p, end) = (base + off_struct, base + off_struct + size_struct);
    let (mut depth, mut in_memory, mut count) = (0usize, false, 0usize);
    let (mut ac, mut sc) = (2usize, 2usize); // (#address-cells and #size-cells of the root: 2 unless it says otherwise)
    while p < end {
        let tok = be32(p);
        p += 4;
        match tok {
            1 => {
                let n = cstr(p);
                depth += 1;
                if depth == 2 && n.starts_with(b"memory") {
                    in_memory = true;
                }
                p += (n.len() + 1 + 3) & !3;
            }
            2 => {
                if depth == 2 {
                    in_memory = false;
                }
                depth = depth.saturating_sub(1);
            }
            3 => {
                let (len, nameoff) = (be32(p) as usize, be32(p + 4) as usize);
                let data = p + 8;
                let name = cstr(base + off_strings + nameoff);
                if depth == 1 && name == b"#address-cells" && len == 4 {
                    ac = be32(data) as usize;
                } else if depth == 1 && name == b"#size-cells" && len == 4 {
                    sc = be32(data) as usize;
                } else if in_memory && name == b"reg" && (1..=2).contains(&ac) && (1..=2).contains(&sc) {
                    let tuple = 4 * (ac + sc);
                    for t in 0..len / tuple {
                        let at = data + t * tuple;
                        let cell = |i: usize, n: usize| (0..n).fold(0u64, |v, k| v << 32 | be32(at + 4 * (i + k)) as u64);
                        let (start, size) = (cell(0, ac), cell(ac, sc));
                        if count == want {
                            return Some((start, start + size));
                        }
                        count += 1;
                    }
                }
                p = data + ((len + 3) & !3);
            }
            4 => {}
            _ => return None,
        }
    }
    None
}

/// Copy `len` bytes between physical addresses (identity-mapped RAM); used to bring the initrd into memory the kernel manages.
pub fn copy_phys(src: usize, dst: usize, len: usize) {
    unsafe { core::ptr::copy_nonoverlapping(src as *const u8, dst as *mut u8, len) };
}

/// A disk image sent over the serial line by `kloader` (development): a record at this address (magic, length), the image 4 KiB after it.
pub const SERIAL_DISK_REC: usize = 0x0600_0000;
pub const SERIAL_DISK_MAGIC: u64 = 0x314c_4144_4b53_4d; // "MSKDAL1"
const SERIAL_DISK_DATA: usize = SERIAL_DISK_REC + 0x1000;

fn serial_disk() -> Option<(usize, usize)> {
    let magic = unsafe { core::ptr::read_volatile(SERIAL_DISK_REC as *const u64) };
    let len = unsafe { core::ptr::read_volatile((SERIAL_DISK_REC + 8) as *const u64) } as usize;
    (magic == SERIAL_DISK_MAGIC && len > 0).then_some((SERIAL_DISK_DATA, len))
}

/// Forget a serial disk once it has been copied, so a later (standalone) boot after a soft reset uses the card's disk again.
pub fn forget_serial_disk() {
    unsafe { core::ptr::write_volatile(SERIAL_DISK_REC as *mut u64, 0) };
}

/// The initial RAM disk the bootloader loaded: (physical start, length in bytes). A disk sent over the serial line wins.
pub fn initrd() -> Option<(usize, usize)> {
    if let Some(d) = serial_disk() {
        return Some(d);
    }
    let start = chosen_u64(b"linux,initrd-start")? as usize;
    let end = chosen_u64(b"linux,initrd-end")? as usize;
    (end > start).then_some((start, end - start))
}
