// SPDX-License-Identifier: GPL-2.0-only
//! The ROCK 3C's block device driver (role 4): the disk is a RAM disk the kernel built from the bootloader's initrd (the object in slot 1); requests are
//! copies between it and the caller's own buffer. The part that holds /data persists on the eMMC (or the SD card): written through, restored at start.
use crate::*;

mod emmc;
mod sdcard;

const BUF_VA: usize = 0x8022_0000; // 3 consecutive pages: rofs, lfs, client

fn buf_for(sender: u64) -> Option<usize> {
    match sender {
        5 => Some(0), // rofs-server
        6 => Some(1), // lfs-server
        0 => Some(2), // test client
        _ => None,
    }
}

/// ROCK 3C: the disk is a RAM disk the kernel built from the bootloader's initrd (object in slot 1); requests are copies
/// between it and the caller's own buffer. (The virtio driver below is kept for reference.)
/// The device /data persists on: the eMMC (preferred) or the SD card.
enum Store {
    Emmc(emmc::Emmc),
    Sd(sdcard::Sd),
}
impl Store {
    fn name(&self) -> &'static str {
        match self {
            Store::Emmc(_) => "eMMC",
            Store::Sd(_) => "SD card",
        }
    }
    fn read(&self, lba: u32, out: &mut [u8]) -> Result<(), u32> {
        match self {
            Store::Emmc(e) => e.read(lba, out),
            Store::Sd(s) => s.read(lba, out),
        }
    }
    fn write(&self, lba: u32, data: &[u8]) -> Result<(), u32> {
        match self {
            Store::Emmc(e) => e.write(lba, data),
            Store::Sd(s) => s.write(lba, data),
        }
    }
}

pub fn blk_driver() -> ! {
    println!("[blk] driver starting (RAM disk)");
    const RAMDISK_VA: usize = 0xBC00_0000; // large shared-memory window: the disk is several MiB
    if mem_map(1, RAMDISK_VA, true) != 0 {
        println!("[blk] cannot map the RAM disk");
        exit(1)
    }
    let (s1, _, pages, _) = cap_info(1);
    if s1 != 0 {
        println!("[blk] cap_info failed");
        exit(1)
    }
    for i in 0..3 {
        if mem_map(3 + i as u64, BUF_VA + i * 0x1000, true) != 0 {
            println!("[blk] buffer mapping failed");
            exit(1)
        }
    }
    let sectors = pages * 8;
    let disk = va(RAMDISK_VA) as *mut u8;
    println!("[blk] RAM disk ready: {sectors} sectors ({} KiB)", sectors / 2);

    // Persistence: the log-structured /data region lives on the SD card, in the sectors right after the boot partition. At
    // start it is restored into the RAM disk (or, the first time, initialised from the RAM disk's copy); every later write
    // to that region goes to the card as well. Sector 0 of the area holds a marker.
    const SD_MMIO_VA: usize = 0x8030_0000;
    const SD_DATA_START: u32 = 294_912; // first sector after partition 1 (32768 + 262144)
    const LFS_FIRST: u64 = 13312; // the disk image's data region (see storage.rs / tools/mkdisk.py)
    const LFS_COUNT: u64 = 11264;
    const EMMC_MMIO_VA: usize = 0x8031_0000;
    // the eMMC when it answers (it is what U-Boot booted from), else the SD card
    let store = (if mem_map(9, EMMC_MMIO_VA, true) == 0 { emmc::Emmc::new(va(EMMC_MMIO_VA)).map(Store::Emmc) } else { None })
        .or_else(|| if mem_map(8, SD_MMIO_VA, true) == 0 { sdcard::Sd::new(va(SD_MMIO_VA)).map(Store::Sd) } else { None });
    if let Some(sd) = &store {
        println!("[blk] persistent storage: {}", sd.name());
        let mut head = [0u8; 512];
        let marker = b"METALSD1";
        let valid = sd.read(SD_DATA_START, &mut head).is_ok()
            && &head[..8] == marker
            && u32::from_le_bytes([head[8], head[9], head[10], head[11]]) as u64 == LFS_FIRST
            && u32::from_le_bytes([head[12], head[13], head[14], head[15]]) as u64 == LFS_COUNT;
        let t0 = ticks();
        let region = unsafe { core::slice::from_raw_parts_mut(disk.add(LFS_FIRST as usize * 512), LFS_COUNT as usize * 512) };
        if valid {
            let mut ok = true;
            for (i, chunk) in region.chunks_mut(8 * 512).enumerate() {
                if sd.read(SD_DATA_START + 1 + i as u32 * 8, chunk).is_err() {
                    ok = false;
                    break;
                }
            }
            println!("[blk] restored the /data region ({} KiB) from storage in {} ticks{}", LFS_COUNT / 2, ticks() - t0, if ok { "" } else { ": READ ERROR" });
        } else {
            let mut ok = true;
            for (i, chunk) in region.chunks(8 * 512).enumerate() {
                if sd.write(SD_DATA_START + 1 + i as u32 * 8, chunk).is_err() {
                    ok = false;
                    break;
                }
            }
            if ok {
                head = [0u8; 512];
                head[..8].copy_from_slice(marker);
                head[8..12].copy_from_slice(&(LFS_FIRST as u32).to_le_bytes());
                head[12..16].copy_from_slice(&(LFS_COUNT as u32).to_le_bytes());
                ok = sd.write(SD_DATA_START, &head).is_ok();
            }
            println!("[blk] first use: wrote the /data region ({} KiB) to storage in {} ticks{}", LFS_COUNT / 2, ticks() - t0, if ok { "" } else { ": WRITE ERROR (data will not persist)" });
        }
    } else {
        println!("[blk] no eMMC or SD card access: /data is not persistent");
    }
    loop {
        let m = recv(0);
        match m.w[0] {
            BLK_READ | BLK_WRITE => {
                let (sector, nsec) = (m.w[1], m.w[2]);
                if nsec == 0 || nsec > 8 || sector.saturating_add(nsec) > sectors {
                    reply([1, 0, 0]);
                    continue;
                }
                let Some(buf) = buf_for(m.sender) else {
                    reply([1, 0, 0]);
                    continue;
                };
                let (dev, mine, n) = (unsafe { disk.add(sector as usize * 512) }, va(BUF_VA + buf * 0x1000) as *mut u8, nsec as usize * 512);
                if m.w[0] == BLK_WRITE {
                    unsafe { core::ptr::copy_nonoverlapping(mine, dev, n) };
                    // write through: the part of the request inside the persistent region also goes to the SD card
                    let (lo, hi) = (sector.max(LFS_FIRST), (sector + nsec).min(LFS_FIRST + LFS_COUNT));
                    if let (Some(sd), true) = (&store, lo < hi) {
                        let data = unsafe { core::slice::from_raw_parts(disk.add(lo as usize * 512), (hi - lo) as usize * 512) };
                        if sd.write(SD_DATA_START + 1 + (lo - LFS_FIRST) as u32, data).is_err() {
                            reply([1, 0, 0]); // the card did not take it: report the failure
                            continue;
                        }
                    }
                } else {
                    unsafe { core::ptr::copy_nonoverlapping(dev, mine, n) };
                }
                reply([0, nsec * 512, 0]);
            }
            BLK_INFO => {
                reply([sectors, 0, 0]);
            }
            _ => {
                reply([1, 0, 0]); // (no fault-injection tools on this driver)
            }
        }
    }
}

