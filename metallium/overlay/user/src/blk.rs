// SPDX-License-Identifier: GPL-2.0-only
//! The ROCK 3C's block device driver (role 4): the disk is a RAM disk the kernel built from the bootloader's initrd (the object in slot 1); requests are
//! copies between it and the caller's own buffer, through the request rings (`dring`, as the general tree's driver) or the older one-request calls. The part that holds /data persists on the eMMC (or the SD card): written through, restored at start.
//! A ring request is done when it is taken (the copy is the whole job; a write has reached the card before its completion), so a flush has nothing to wait for.
use crate::dring::{status, Next, Push, Server};
use crate::*;

mod emmc;
mod sdcard;

const BUF_VA: usize = 0x8022_0000; // the three clients' buffers (rofs, lfs, client), `BUF_STRIDE` apart
/// Pages between one client's buffer and the next: 16 of data and the page of its request rings (`kernel/src/obj.rs`, `BLK_BUF_PAGES`).
const BUF_STRIDE: usize = 17 * 0x1000;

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
        if mem_map(3 + i as u64, BUF_VA + i * BUF_STRIDE, true) != 0 {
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
    let mut srv: [Option<Server>; 3] = [None, None, None];
    let instance = fresh_instance();
    // the copy (and, inside the persistent region, the write to the card) of one request: false if the card did not take it
    let io = |write: bool, sector: u64, nsec: u64, mine: *mut u8| -> bool {
        let (dev, n) = (unsafe { disk.add(sector as usize * 512) }, nsec as usize * 512);
        if !write {
            unsafe { core::ptr::copy_nonoverlapping(dev, mine, n) };
            return true;
        }
        unsafe { core::ptr::copy_nonoverlapping(mine, dev, n) };
        // write through: the part of the request inside the persistent region also goes to the card
        let (lo, hi) = (sector.max(LFS_FIRST), (sector + nsec).min(LFS_FIRST + LFS_COUNT));
        if let (Some(sd), true) = (&store, lo < hi) {
            let data = unsafe { core::slice::from_raw_parts(disk.add(lo as usize * 512), (hi - lo) as usize * 512) };
            return sd.write(SD_DATA_START + 1 + (lo - LFS_FIRST) as u32, data).is_ok();
        }
        true
    };
    loop {
        // the requests in the clients' rings: each is answered at once (a client whose completion ring is full is left until it takes some)
        let mut worked = true;
        while worked {
            worked = false;
            for c in 0..3 {
                let Some(s) = srv[c].as_mut() else { continue };
                match s.cq.space() {
                    None => {
                        // the client's consumer index is corrupt (it rewrote its ring): drop it, or the loop would wait for it for ever; it attaches again
                        srv[c] = None;
                        continue;
                    }
                    Some(0) => continue,
                    Some(_) => {}
                }
                match s.take() {
                    Next::Empty => {}
                    Next::Corrupt => {
                        println!("[blk] client {c}'s ring is corrupt: reading it again from what it published");
                        srv[c] = unsafe { Server::open(ring_page(c), proto::blk::RING_CLASS, c as u16) }.ok();
                    }
                    Next::Request(t) => {
                        let e = t.entry;
                        let write = e.op == proto::blk::OP_WRITE;
                        let flush = e.op == proto::blk::OP_FLUSH;
                        let st = if e.op != proto::blk::OP_READ && !write && !flush {
                            status::BAD_OP
                        } else if e.buf != 0 {
                            status::BAD_BUF
                        } else if flush {
                            if e.arg != 0 || e.offset != 0 || e.len != 0 { status::BAD_RANGE } else { status::OK } // (every write is on the card when it is answered)
                        } else if e.len == 0 || e.len % 512 != 0 || e.span(proto::blk::DATA_BYTES).is_none() || e.arg.saturating_add(e.len as u64 / 512) > sectors {
                            status::BAD_RANGE
                        } else if io(write, e.arg, e.len as u64 / 512, (va(BUF_VA + c * BUF_STRIDE) + e.offset as usize) as *mut u8) {
                            status::OK
                        } else {
                            status::IO
                        };
                        let done = e.done(st, if st == status::OK { e.len } else { 0 });
                        match s.cq.push(&done) {
                            Push::Done { wake } => {
                                if wake {
                                    wake_word(s.cq.index_addr(), 1);
                                }
                            }
                            _ => srv[c] = None, // (space was checked: a corrupt ring; the client attaches again)
                        }
                        worked = true;
                    }
                }
            }
        }
        // before sleeping: tell every ring so, and look once more
        let mut ok = true;
        for s in srv.iter_mut().flatten() {
            ok &= s.sq.prepare_wait();
        }
        if !ok {
            continue;
        }
        let m = recv(0);
        match m.w[0] {
            BLK_KICK => {
                // a plain message: the sender's ring has requests, or is new
                if let Some(c) = buf_for(m.sender) {
                    if srv[c].is_none() {
                        srv[c] = unsafe { Server::open(ring_page(c), proto::blk::RING_CLASS, c as u16) }.ok();
                    }
                }
                if m.is_call {
                    reply([0, 0, 0]);
                }
            }
            BLK_ATTACH if m.w[1] != proto::blk::VERSION as u64 => {
                reply([proto::blk::ATTACH_VERSION, 0, proto::blk::VERSION as u64]);
            }
            BLK_ATTACH => match buf_for(m.sender) {
                Some(c) => {
                    if srv[c].is_none() {
                        srv[c] = unsafe { Server::open(ring_page(c), proto::blk::RING_CLASS, c as u16) }.ok();
                    }
                    reply([0, instance, proto::blk::VERSION as u64]);
                }
                None => {
                    reply([1, 0, 0]);
                }
            },
            BLK_READ | BLK_WRITE => {
                let (sector, nsec) = (m.w[1], m.w[2]);
                if nsec == 0 || nsec > 8 || sector.saturating_add(nsec) > sectors {
                    reply([1, 0, 0]);
                    continue;
                }
                let Some(c) = buf_for(m.sender) else {
                    reply([1, 0, 0]);
                    continue;
                };
                if io(m.w[0] == BLK_WRITE, sector, nsec, va(BUF_VA + c * BUF_STRIDE) as *mut u8) {
                    reply([0, nsec * 512, 0]);
                } else {
                    reply([1, 0, 0]); // the card did not take it: report the failure
                }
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

/// A client's request-ring page: the last page of its buffer object.
fn ring_page(c: usize) -> *mut u8 {
    (va(BUF_VA + c * BUF_STRIDE) + 16 * 0x1000) as *mut u8
}

/// A number that differs between one start of the driver and the next: what `BLK_ATTACH` tells a client, so that it can tell a restart from a slow device.
fn fresh_instance() -> u64 {
    let c: u64;
    // SAFETY: the EL0-readable virtual counter; only the output register is written.
    unsafe { core::arch::asm!("mrs {}, cntvct_el0", out(reg) c) };
    (ticks() << 40) ^ c ^ 1
}
