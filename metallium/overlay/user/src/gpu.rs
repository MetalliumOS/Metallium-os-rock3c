// SPDX-License-Identifier: GPL-2.0-only
//! Display: the virtio-gpu driver (role 12) and the conductor's drawing test.
//!
//! The driver owns the device. Its DMA reach is limited by the kernel's IOMMU to its queue page,
//! its command page and the framebuffer. A client holds only the framebuffer (mapped for
//! drawing) and an endpoint: it draws pixels itself and asks the driver to present a rectangle.
//! Commands follow the virtio specification's GPU device (2D resources, one scanout).
use crate::{font, virtio};
use crate::*;

pub const W: usize = 1920;
pub const H: usize = 1080;
const FB_BYTES: usize = W * H * 4;

/// Present a rectangle: w1 = x | y << 16 | w << 32 | h << 48.
pub const GPU_FLUSH: u64 = 30;
/// Test only: a driver whose device is made to read memory outside its grant.
pub const GPU_EVIL: u64 = 31;
/// Ask for (scanout width | height << 32, whether the host reports the display enabled).
pub const GPU_INFO: u64 = 32;
/// Test only: send a command without notifying the device, so it never answers.
pub const GPU_STALL: u64 = 33;
/// Present up to two rectangles in one call: w1 and w2 are each `x | y << 16 | w << 32 | h << 48`; a zero rectangle is skipped.
/// Both are copied to the host, then one flush covers the pair. Replies 0, or 1 if a rectangle is outside the screen.
pub const GPU_FLUSH2: u64 = 34;
const WATCHDOG_TICKS: u64 = 500;

// the driver's view
const MMIO_VA: usize = 0x8020_0000;
const QUEUE_VA: usize = 0x8021_0000;
const CMD_VA: usize = 0x8022_0000;
const CFG_VA: usize = 0x8023_0000;
/// (the framebuffer is 3 MiB: it goes in the large shared-memory window)
const FB_VA: usize = 0xBC00_0000;
const RESP: usize = 0x800; // responses go in the second half of the command page

// virtio_gpu_ctrl_type
const CMD_GET_DISPLAY_INFO: u32 = 0x0100;
const CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
const CMD_SET_SCANOUT: u32 = 0x0103;
const CMD_RESOURCE_FLUSH: u32 = 0x0104;
const CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
const CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;
const RESP_OK_NODATA: u32 = 0x1100;
const RESP_OK_DISPLAY_INFO: u32 = 0x1101;
/// VIRTIO_GPU_FORMAT_B8G8R8X8_UNORM: a pixel is the 32-bit word 0x00RRGGBB.
const FORMAT_B8G8R8X8: u32 = 2;
const RESOURCE: u32 = 1;

fn put32(off: usize, v: u32) {
    unsafe { write_volatile((va(CMD_VA) + off) as *mut u32, v) }
}
fn put64(off: usize, v: u64) {
    unsafe { write_volatile((va(CMD_VA) + off) as *mut u64, v) }
}
fn get32(off: usize) -> u32 {
    unsafe { read_volatile((va(CMD_VA) + off) as *const u32) }
}

struct Gpu {
    pci: virtio::Pci,
    q: virtio::Queue,
    cmd_pa: u64,
    fb_pa: u64,
    host_enabled: u32,
}

impl Gpu {
    /// Start a request: clear the 24-byte control header and set its type.
    fn begin(&self, ty: u32) {
        for o in (0..24).step_by(8) {
            put64(o, 0);
        }
        put32(0, ty);
    }

    /// Send the request in the command page (`req` bytes) and wait for the response (`resp` bytes).
    fn send(&mut self, req: usize, resp: usize) -> u32 {
        unsafe { core::ptr::write_bytes((va(CMD_VA) + RESP) as *mut u8, 0, resp) };
        self.q.submit(&[
            virtio::Buf { pa: self.cmd_pa, va: va(CMD_VA), len: req as u32, dev_writes: false },
            virtio::Buf { pa: self.cmd_pa + RESP as u64, va: va(CMD_VA) + RESP, len: resp as u32, dev_writes: true },
        ]);
        self.wait_done(WATCHDOG_TICKS);
        get32(RESP)
    }

    /// Wait for the device to finish the command in flight; a device that stays silent for `limit` ticks
    /// is treated as dead (the driver exits, the kernel restarts it, starting up resets the device).
    fn wait_done(&mut self, limit: u64) {
        let deadline = ticks() + limit; // (absolute: the interrupt line may be shared, so wake-ups prove nothing)
        loop {
            let left = deadline.saturating_sub(ticks());
            if left == 0 || irq_wait_timeout(5, left) == E_TIMEDOUT {
                println!("[gpu] watchdog: the device did not answer within {} ms; restarting the driver", limit * 10);
                exit(1);
            }
            self.pci.ack_isr();
            if self.q.done() {
                return;
            }
        }
    }

    fn rect(&self, at: usize, x: usize, y: usize, w: usize, h: usize) {
        put32(at, x as u32);
        put32(at + 4, y as u32);
        put32(at + 8, w as u32);
        put32(at + 12, h as u32);
    }

    fn create(&mut self, id: u32, w: usize, h: usize) -> bool {
        self.begin(CMD_RESOURCE_CREATE_2D);
        put32(24, id);
        put32(28, FORMAT_B8G8R8X8);
        put32(32, w as u32);
        put32(36, h as u32);
        self.send(40, 24) == RESP_OK_NODATA
    }

    /// Back resource `id` with one contiguous guest range.
    fn attach(&mut self, id: u32, addr: u64, len: usize) -> bool {
        self.begin(CMD_RESOURCE_ATTACH_BACKING);
        put32(24, id);
        put32(28, 1); // one memory entry
        put64(32, addr);
        put32(40, len as u32);
        put32(44, 0);
        self.send(48, 24) == RESP_OK_NODATA
    }

    fn scanout(&mut self, id: u32, w: usize, h: usize) -> bool {
        self.begin(CMD_SET_SCANOUT);
        self.rect(24, 0, 0, w, h);
        put32(40, 0); // scanout 0
        put32(44, id);
        self.send(48, 24) == RESP_OK_NODATA
    }

    /// Copy a rectangle of the guest framebuffer to the host resource, then flush it to the screen.
    fn present(&mut self, id: u32, x: usize, y: usize, w: usize, h: usize) -> bool {
        self.transfer(id, x, y, w, h) && self.flush(id, x, y, w, h)
    }

    /// Copy a rectangle of the backing store to the host.
    fn transfer(&mut self, id: u32, x: usize, y: usize, w: usize, h: usize) -> bool {
        // the device reads the rectangle from memory: what the screen task drew must have left the CPU's caches
        // (only the resource this driver itself backs with the framebuffer is mapped here: id 1)
        if id == RESOURCE {
            crate::dma::clean(va(FB_VA) + (y * W + x) * 4, ((h - 1) * W + w) * 4);
        }
        self.begin(CMD_TRANSFER_TO_HOST_2D);
        self.rect(24, x, y, w, h);
        put64(40, ((y * W + x) * 4) as u64); // where the rectangle's first pixel is in the backing store
        put32(48, id);
        put32(52, 0);
        self.send(56, 24) == RESP_OK_NODATA
    }

    /// Show a rectangle that was transferred.
    fn flush(&mut self, id: u32, x: usize, y: usize, w: usize, h: usize) -> bool {
        self.begin(CMD_RESOURCE_FLUSH);
        self.rect(24, x, y, w, h);
        put32(40, id);
        put32(44, 0);
        self.send(48, 24) == RESP_OK_NODATA
    }
}

fn gpu_init() -> Result<Gpu, &'static str> {
    if mem_map(1, MMIO_VA, true) != 0
        || mem_map(2, QUEUE_VA, true) != 0
        || mem_map(3, CMD_VA, true) != 0
        || mem_map(4, FB_VA, true) != 0
        || mem_map(6, CFG_VA, false) != 0
    {
        return Err("mapping failed");
    }
    let (s1, _, bar_pages, _) = cap_info(1);
    let (s2, queue_pa, _, _) = cap_info(2);
    let (s3, cmd_pa, _, _) = cap_info(3);
    let (s4, fb_pa, fb_pages, _) = cap_info(4);
    if s1 != 0 || s2 != 0 || s3 != 0 || s4 != 0 {
        return Err("cap_info failed");
    }
    if (fb_pages as usize) * 4096 < FB_BYTES {
        return Err("framebuffer too small");
    }
    // SAFETY: the BAR and config-space mappings the kernel gave this driver (`bar_pages` pages at MMIO_VA / CFG_VA, per its facts).
    let pci = unsafe { virtio::Pci::open(va(MMIO_VA), bar_pages as usize * 4096, va(CFG_VA), 0x1050) }?;
    pci.start()?;
    // the DMA pages outlive a crashed driver: forget stale queue and command state
    unsafe {
        core::ptr::write_bytes(va(QUEUE_VA) as *mut u8, 0, 4096);
        core::ptr::write_bytes(va(CMD_VA) as *mut u8, 0, 4096);
    }
    let q = pci.queue(0, 8, va(QUEUE_VA), queue_pa)?; // queue 0 is the control queue
    pci.driver_ok();
    let mut g = Gpu { pci, q, cmd_pa, fb_pa, host_enabled: 0 };

    g.begin(CMD_GET_DISPLAY_INFO);
    if g.send(24, 24 + 16 * 24) != RESP_OK_DISPLAY_INFO {
        return Err("display info failed");
    }
    let (host_w, host_h, enabled) = (get32(RESP + 32), get32(RESP + 36), get32(RESP + 40));
    g.host_enabled = enabled;
    if !g.create(RESOURCE, W, H) || !g.attach(RESOURCE, fb_pa, FB_BYTES) || !g.scanout(RESOURCE, W, H) {
        return Err("could not set up the scanout");
    }
    println!("[gpu] scanout {W}x{H} ready (host reports {host_w}x{host_h}, enabled={enabled})");
    Ok(g)
}

/// ROCK 3C: the console draws into a back buffer; the VOP2 scans out a front buffer. "Presenting" a rectangle copies it from
/// back to front, starting at the beginning of a frame (the VOP2's frame-start flag) so that the copy stays ahead of the
/// scanline and the picture is never shown half-painted; the front buffer's cache lines are then written back, because the
/// display engine reads memory directly. (The virtio driver below is kept for reference.)
pub fn gpu_driver() -> ! {
    println!("[gpu] driver starting (VOP2, double buffered)");
    const FRONT_VA: usize = 0xBD00_0000;
    if mem_map(1, MMIO_VA, true) != 0 || mem_map(4, FB_VA, true) != 0 || mem_map(2, FRONT_VA, true) != 0 {
        println!("[gpu] cannot map the VOP2 registers or the framebuffers");
        exit(1)
    }
    let (s4, _, fb_pages, _) = cap_info(4);
    let (s2, _, front_pages, _) = cap_info(2);
    if s4 != 0 || s2 != 0 || (fb_pages as usize) * 4096 < FB_BYTES || (front_pages as usize) * 4096 < FB_BYTES {
        println!("[gpu] framebuffers missing or too small");
        exit(1)
    }
    let (vop, back, front) = (va(MMIO_VA), va(FB_VA), va(FRONT_VA));
    println!("[gpu] scanout {W}x{H} ready (VOP2, 1080p60 HDMI, vsync-paced copies)");
    let counter = || -> u64 {
        let c: u64;
        unsafe { core::arch::asm!("mrs {}, cntvct_el0", out(reg) c, options(nomem, nostack)) };
        c
    };
    // 24 MHz counter: a frame is 400,000 ticks; the copy may start up to 3 ms (72,000 ticks) after the frame started
    let mut frame_start = 0u64;
    let mut sync = move || {
        if counter().wrapping_sub(frame_start) < 72_000 {
            return; // still early in a frame we already synchronised to: the copy stays ahead of the scanline
        }
        unsafe { write_volatile((vop + 0xA4) as *mut u32, 1 << 16 | 1) }; // VP0_INT_CLR: clear the frame-start flag
        for _ in 0..20_000 {
            if unsafe { read_volatile((vop + 0xAC) as *const u32) } & 1 != 0 {
                break; // VP0_INT_RAW_STATUS: frame start
            }
            sleep_us(250); // (no spinning: the flag is checked every quarter millisecond)
        }
        frame_start = counter();
    };
    let copy = |x: usize, y: usize, w: usize, h: usize| {
        for row in y..y + h {
            let off = (row * W + x) * 4;
            unsafe { core::ptr::copy_nonoverlapping((back + off) as *const u8, (front + off) as *mut u8, w * 4) };
            crate::dma::clean(front + off, w * 4);
        }
    };
    loop {
        let m = recv(0);
        match m.w[0] {
            GPU_FLUSH => {
                let (x, y, w, h) = (m.w[1] as usize & 0xffff, (m.w[1] >> 16) as usize & 0xffff, (m.w[1] >> 32) as usize & 0xffff, (m.w[1] >> 48) as usize);
                if w == 0 || h == 0 || x + w > W || y + h > H {
                    reply([1, 0, 0]);
                    continue;
                }
                sync();
                copy(x, y, w, h);
                reply([0, 0, 0]);
            }
            GPU_FLUSH2 => {
                let unpack = |v: u64| (v as usize & 0xffff, (v >> 16) as usize & 0xffff, (v >> 32) as usize & 0xffff, (v >> 48) as usize);
                let rects = [unpack(m.w[1]), unpack(m.w[2])];
                let valid = |&(x, y, w, h): &(usize, usize, usize, usize)| w != 0 && h != 0 && x + w <= W && y + h <= H;
                if rects.iter().any(|r| (r.2 != 0 || r.3 != 0) && !valid(r)) {
                    reply([1, 0, 0]);
                    continue;
                }
                sync();
                for r in rects.iter().filter(|r| valid(r)) {
                    copy(r.0, r.1, r.2, r.3);
                }
                reply([0, 0, 0]);
            }
            GPU_HELLO => {
                reply(if m.w[1] == crate::proto::gpu::VERSION as u64 { [0, crate::proto::gpu::VERSION as u64, 0] } else { [crate::proto::HELLO_VERSION, crate::proto::gpu::VERSION as u64, 0] });
            }
            GPU_INFO => {
                reply([W as u64 | (H as u64) << 32, 1, 0]);
            }
            _ => {
                reply([1, 0, 0]);
            }
        }
    }
}

#[allow(dead_code)]
fn gpu_driver_virtio() -> ! {
    println!("[gpu] driver starting");
    let mut g = match gpu_init() {
        Ok(g) => g,
        Err(e) => {
            println!("[gpu] init failed: {e}");
            exit(1)
        }
    };
    loop {
        let m = recv(0);
        match m.w[0] {
            GPU_FLUSH => {
                let (x, y, w, h) = (m.w[1] as usize & 0xffff, (m.w[1] >> 16) as usize & 0xffff, (m.w[1] >> 32) as usize & 0xffff, (m.w[1] >> 48) as usize);
                if w == 0 || h == 0 || x + w > W || y + h > H {
                    reply([1, 0, 0]);
                    continue;
                }
                let ok = g.present(RESOURCE, x, y, w, h);
                reply([!ok as u64, 0, 0]);
            }
            GPU_FLUSH2 => {
                let unpack = |v: u64| (v as usize & 0xffff, (v >> 16) as usize & 0xffff, (v >> 32) as usize & 0xffff, (v >> 48) as usize);
                let rects = [unpack(m.w[1]), unpack(m.w[2])];
                let valid = |&(x, y, w, h): &(usize, usize, usize, usize)| w != 0 && h != 0 && x + w <= W && y + h <= H;
                // a rectangle that is all zero is "none"; anything else that is off the screen refuses the whole call
                if rects.iter().any(|r| (r.2 != 0 || r.3 != 0) && !valid(r)) {
                    reply([1, 0, 0]);
                    continue;
                }
                let mut ok = true;
                let (mut x0, mut y0, mut x1, mut y1, mut any) = (W, H, 0, 0, false);
                for r in rects.iter().filter(|r| valid(r)) {
                    ok &= g.transfer(RESOURCE, r.0, r.1, r.2, r.3);
                    (x0, y0, x1, y1, any) = (x0.min(r.0), y0.min(r.1), x1.max(r.0 + r.2), y1.max(r.1 + r.3), true);
                }
                if ok && any {
                    ok = g.flush(RESOURCE, x0, y0, x1 - x0, y1 - y0);
                }
                reply([!ok as u64, 0, 0]);
            }
            GPU_INFO => {
                reply([W as u64 | (H as u64) << 32, g.host_enabled as u64, 0]);
            }
            GPU_STALL => {
                if m.sender != 0 {
                    reply([1, 0, 0]);
                    continue;
                }
                println!("[gpu] test: sending a command without telling the device");
                g.begin(CMD_GET_DISPLAY_INFO);
                g.q.submit_quiet(&[
                    virtio::Buf { pa: g.cmd_pa, va: va(CMD_VA), len: 24, dev_writes: false },
                    virtio::Buf { pa: g.cmd_pa + RESP as u64, va: va(CMD_VA) + RESP, len: 24 + 16 * 24, dev_writes: true },
                ]);
                g.wait_done(100); // exits through the watchdog; never replies
            }
            GPU_EVIL if m.sender != 0 => {
                reply([1, 0, 0]); // fault injection is the test conductor's tool (the syscall fuzzer found it open to everyone)
            }
            GPU_EVIL => {
                // Make the device read a page beyond the framebuffer: back a second resource with it
                // and transfer. The IOMMU faults the access and the kernel restarts this driver, so
                // this never replies.
                let target = g.fb_pa + (FB_BYTES.div_ceil(4096) * 4096) as u64 + 0x1000;
                println!("[gpu] misbehaving: pointing the device at memory outside my grant ({target:#x})");
                let ok = g.create(2, 16, 16) && g.attach(2, target, 16 * 16 * 4) && g.present(2, 0, 0, 16, 16);
                reply([ok as u64, 0, 0]); // only reached if the DMA was NOT blocked
            }
            _ => {
                reply([1, 0, 0]);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// the conductor's display tests; the pixels are drawn by the screen task (info.rs)
// ---------------------------------------------------------------------------
/// Colour bars (white, yellow, cyan, green, magenta, red, blue, black), a grey ramp, and a title.
/// # Safety
/// `fb` must be the mapped `W * H` word framebuffer.
pub unsafe fn draw_test_card(fb: *mut u32) {
    const BARS: [u32; 8] = [0xFFFFFF, 0xFFFF00, 0x00FFFF, 0x00FF00, 0xFF00FF, 0xFF0000, 0x0000FF, 0x000000];
    for y in 0..H {
        for x in 0..W {
            let c = if y < H * 2 / 3 {
                BARS[x / (W / 8)]
            } else if y < H * 5 / 6 {
                let v = (x * 255 / (W - 1)) as u32;
                v << 16 | v << 8 | v
            } else {
                0x000040
            };
            unsafe { write_volatile(fb.add(y * W + x), c) };
        }
    }
    // SAFETY: the contract: `fb` is `W * H` mapped words; the reference lives for this call only.
    font::draw_text(unsafe { core::slice::from_raw_parts_mut(fb, W * H) }, W, (W - 8 * 6 * 8) / 2, H * 5 / 6 + 28, 8, 0xFFFFFF, "METAL OS");
}

fn flush_all() -> i64 {
    let (st, r) = call(21, [GPU_FLUSH, (W as u64) << 32 | (H as u64) << 48, 0]);
    if st != 0 {
        st
    } else if r[0] != 0 {
        -1
    } else {
        0
    }
}

pub fn gpu_tests() {
    // the screen task draws a test card into the framebuffer and has the driver present it
    let (st, r) = call(23, [crate::info::INFO_CARD, 0, 0]);
    let st = if st != 0 { st } else if r[0] != 0 { -1 } else { 0 };
    println!("[client] TEST display: a test card is drawn and the driver presents it (status={st}): {}", verdict(st == 0));
    // The harness takes a screenshot as soon as it sees this line; hold the picture for it.
    println!("[gpu] frame presented");
    sleep(40);

    // a driver whose device is made to read outside its grant: the IOMMU stops it, it is restarted
    let (st, _) = call(21, [GPU_EVIL, 0, 0]);
    println!("[client] TEST IOMMU stops the display driver's device from reading outside its grant, driver restarted (status={st}): {}", verdict(st == E_DEAD));
    // the restarted driver resets the device and sets the scanout up again; the picture is still in the framebuffer
    let mut st = -1;
    for _ in 0..50 {
        st = flush_all();
        if st == 0 {
            break;
        }
        sleep(2);
    }
    println!("[client] TEST restarted display driver presents the frame again (status={st}): {}", verdict(st == 0));
    println!("[gpu] frame re-presented");

    sleep(40);

    // a display device that never answers: the driver's watchdog restarts it
    let (st, _) = call(21, [GPU_STALL, 0, 0]);
    println!("[client] TEST a display device that never answers is caught by the driver's watchdog, driver restarted (status={st}): {}", verdict(st == E_DEAD));
    let mut st = -1;
    for _ in 0..50 {
        st = flush_all();
        if st == 0 {
            break;
        }
        sleep(2);
    }
    println!("[client] TEST the display driver presents again after the watchdog restart (status={st}): {}", verdict(st == 0));
}
