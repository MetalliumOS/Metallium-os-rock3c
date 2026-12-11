// SPDX-License-Identifier: GPL-2.0-only
//! Input driver (role 14): virtio-input over PCI (keyboard and pointer), polled.
//!
//! The device writes 8-byte events (`type`, `code`, `value`, little endian) into buffers the
//! driver keeps on its event queue. Nothing here waits for an interrupt: the shell asks for keys
//! (`KBD_POLL`) and the driver drains the queue, turns key presses into characters with a US
//! layout, and returns up to 16 at a time. Key numbers are the PC/AT scan-code-set-1 numbering of
//! the main keyboard block, which is what the virtio specification's evdev codes use for these keys.
use crate::virtio;
use crate::*;

/// Ask for pending characters: reply = [count, bytes 0..8 packed little-endian, bytes 8..16].
pub const KBD_POLL: u64 = 70;
/// Ask for pending input events (keys as the device numbers them, pointer position, buttons, wheel):
/// reply = [count | 1 << 8 if the machine has a pointer, event, event], at most two events of eight bytes (see `Event`).
pub const INPUT_POLL: u64 = 71;

/// An input event, packed in a word: `kind` (low byte), `code` (next 16 bits), `value` (high 32 bits).
pub mod ev {
    /// `code` = key number (the device's numbering: the PC/AT set-1 numbers of the main block, 0x110.. for mouse buttons),
    /// `value` = 1 pressed, 0 released, 2 auto-repeat.
    pub const KEY: u64 = 1;
    /// The pointer's absolute position, `value` = x | y << 16, each 0..=32767 of the device's range.
    pub const MOVE: u64 = 2;
    /// A pointer button, `code` = 1 left, 2 right, 3 middle, 4.. others; `value` = 1 pressed, 0 released.
    pub const BUTTON: u64 = 3;
    /// The wheel, `value` = signed clicks (positive = away from the user).
    pub const WHEEL: u64 = 4;
    pub fn pack(kind: u64, code: u16, value: i32) -> u64 {
        kind | (code as u64) << 8 | (value as u32 as u64) << 32
    }
}

// special characters the driver reports
pub const K_BACKSPACE: u8 = 0x08;
pub const K_UP: u8 = 0x80;
pub const K_DOWN: u8 = 0x81;
pub const K_LEFT: u8 = 0x82;
pub const K_RIGHT: u8 = 0x83;
pub const K_HOME: u8 = 0x84;
pub const K_END: u8 = 0x85;
pub const K_PGUP: u8 = 0x86;
pub const K_PGDN: u8 = 0x87;
pub const K_DELETE: u8 = 0x88;
/// Ctrl+Alt+Delete or Ctrl+Shift+Escape: the "attention" key; the console shows the task manager instead of passing it to a window.
pub const K_ATTENTION: u8 = 0x90;

// where the two devices' memory goes in this task: (registers, queue page, config copy)
const VAS: [(usize, usize, usize); 2] = [(0x8020_0000, 0x8021_0000, 0x8022_0000), (0x8024_0000, 0x8025_0000, 0x8026_0000)];
const NBUF: u16 = 16;
const BUF_OFF: usize = 0x400; // 16 event buffers of 8 bytes, after the rings

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_REL: u16 = 2;
const EV_ABS: u16 = 3;
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;
const REL_WHEEL: u16 = 8;
const BTN_LEFT: u16 = 0x110;
const CFG_EV_BITS: u8 = 0x11;
const KEY_LCTRL: u16 = 29;
const KEY_LSHIFT: u16 = 42;
const KEY_RSHIFT: u16 = 54;
const KEY_RCTRL: u16 = 97;
const KEY_CAPSLOCK: u16 = 58;
const KEY_LALT: u16 = 56;
const KEY_RALT: u16 = 100;
const KEY_DELETE: u16 = 111;
const KEY_ESC: u16 = 1;

/// (unshifted, shifted) character for a key number; 0 for keys we do not map.
pub fn map(code: u16) -> (u8, u8) {
    const DIGITS: &[u8; 10] = b"1234567890";
    const SHIFTED: &[u8; 10] = b"!@#$%^&*()";
    match code {
        1 => (0x1b, 0x1b),
        2..=11 => (DIGITS[code as usize - 2], SHIFTED[code as usize - 2]),
        12 => (b'-', b'_'),
        13 => (b'=', b'+'),
        14 => (K_BACKSPACE, K_BACKSPACE),
        15 => (b'\t', b'\t'),
        16..=25 => (b"qwertyuiop"[code as usize - 16], b"QWERTYUIOP"[code as usize - 16]),
        26 => (b'[', b'{'),
        27 => (b']', b'}'),
        28 => (b'\n', b'\n'),
        30..=38 => (b"asdfghjkl"[code as usize - 30], b"ASDFGHJKL"[code as usize - 30]),
        39 => (b';', b':'),
        40 => (b'\'', b'"'),
        41 => (b'`', b'~'),
        43 => (b'\\', b'|'),
        44..=50 => (b"zxcvbnm"[code as usize - 44], b"ZXCVBNM"[code as usize - 44]),
        51 => (b',', b'<'),
        52 => (b'.', b'>'),
        53 => (b'/', b'?'),
        57 => (b' ', b' '),
        102 => (K_HOME, K_HOME),
        103 => (K_UP, K_UP),
        104 => (K_PGUP, K_PGUP),
        105 => (K_LEFT, K_LEFT),
        106 => (K_RIGHT, K_RIGHT),
        107 => (K_END, K_END),
        108 => (K_DOWN, K_DOWN),
        109 => (K_PGDN, K_PGDN),
        111 => (K_DELETE, K_DELETE),
        _ => (0, 0),
    }
}

struct Dev {
    pci: virtio::Pci,
    q: virtio::Queue,
    queue_va: usize,
    queue_pa: u64,
    pointer: bool,
}

struct Kbd {
    dev: [Option<Dev>; 2],
    shift: bool,
    ctrl: bool,
    alt: bool,
    caps: bool,
    out: [u8; 64],
    head: usize,
    tail: usize,
    /// Input events not yet taken (a ring; a full ring drops the oldest event).
    evs: [u64; 64],
    ev_head: usize,
    ev_len: usize,
    /// The pointer's position so far, and whether it moved since the last report.
    px: i32,
    py: i32,
    moved: bool,
    /// A USB mouse is attached (virtio devices set this through `dev`).
    usb_pointer: bool,
}

impl Kbd {
    fn push(&mut self, c: u8) {
        let next = (self.tail + 1) % self.out.len();
        if next != self.head {
            self.out[self.tail] = c;
            self.tail = next;
        } // a full buffer drops the key
    }

    fn push_event(&mut self, e: u64) {
        if self.ev_len == self.evs.len() {
            self.ev_head = (self.ev_head + 1) % self.evs.len();
            self.ev_len -= 1;
        }
        let at = (self.ev_head + self.ev_len) % self.evs.len();
        self.evs[at] = e;
        self.ev_len += 1;
    }

    /// The pointer's position changed: report it, replacing a position report nobody has taken yet.
    fn push_move(&mut self) {
        let e = ev::pack(ev::MOVE, 0, self.px | self.py << 16);
        if self.ev_len > 0 {
            let last = (self.ev_head + self.ev_len - 1) % self.evs.len();
            if self.evs[last] & 0xff == ev::MOVE {
                self.evs[last] = e;
                return;
            }
        }
        self.push_event(e);
    }

    fn key(&mut self, code: u16, value: u32) {
        self.push_event(ev::pack(ev::KEY, code, value as i32));
        match code {
            KEY_LSHIFT | KEY_RSHIFT => self.shift = value != 0,
            KEY_LCTRL | KEY_RCTRL => self.ctrl = value != 0,
            KEY_LALT | KEY_RALT => self.alt = value != 0,
            // the attention key: Ctrl+Alt+Delete, or Ctrl+Shift+Escape
            KEY_DELETE if value == 1 && self.ctrl && self.alt => self.push(K_ATTENTION),
            KEY_ESC if value == 1 && self.ctrl && self.shift => self.push(K_ATTENTION),
            KEY_CAPSLOCK if value == 1 => self.caps = !self.caps,
            _ if value == 0 => {}
            _ => {
                let (plain, shifted) = map(code);
                let letter = plain.is_ascii_lowercase();
                let c = if self.shift != (self.caps && letter) { shifted } else { plain };
                if c == 0 {
                    return;
                }
                self.push(if self.ctrl && letter { c & 0x1f } else { c });
            }
        }
    }

    fn pointer_event(&mut self, ty: u16, code: u16, value: u32) {
        match (ty, code) {
            (EV_ABS, ABS_X) => {
                self.px = value.min(32767) as i32;
                self.moved = true;
            }
            (EV_ABS, ABS_Y) => {
                self.py = value.min(32767) as i32;
                self.moved = true;
            }
            (EV_KEY, BTN_LEFT..=0x117) => self.push_event(ev::pack(ev::BUTTON, code - BTN_LEFT + 1, (value != 0) as i32)),
            (EV_REL, REL_WHEEL) => self.push_event(ev::pack(ev::WHEEL, 0, value as i32)),
            (EV_SYN, _) if self.moved => {
                self.moved = false;
                self.push_move();
            }
            _ => {}
        }
    }

    /// Drain finished event buffers, give each back to the device, and decode the events.
    fn pump(&mut self) {
        for i in 0..2 {
            let mut posted = false;
            if let Some(d) = &self.dev[i] {
                d.pci.ack_isr(); // (polled: the kernel keeps the device from interrupting, and this clears whatever it holds)
            }
            // The device writes the used ring: bound the work and the ids it hands back.
            for _ in 0..2 * NBUF {
                let Some(d) = self.dev[i].as_mut() else { break };
                let Some((id, _)) = d.q.next_used() else { break };
                if id >= NBUF {
                    continue;
                }
                let e = (d.queue_va + BUF_OFF + 8 * id as usize) as *const u8;
                let (ty, code, value) = unsafe { (read_volatile(e as *const u16), read_volatile(e.add(2) as *const u16), read_volatile(e.add(4) as *const u32)) };
                let (pa, va, pointer) = (d.queue_pa + (BUF_OFF + 8 * id as usize) as u64, d.queue_va + BUF_OFF + 8 * id as usize, d.pointer);
                d.q.post(id, virtio::Buf { pa, va, len: 8, dev_writes: true });
                posted = true;
                if pointer {
                    self.pointer_event(ty, code, value);
                } else if ty == EV_KEY {
                    self.key(code, value);
                }
            }
            if posted {
                if let Some(d) = &self.dev[i] {
                    d.q.kick();
                }
            }
        }
    }

    /// Up to 16 pending characters, packed for the reply.
    fn take(&mut self) -> [u64; 3] {
        let (mut n, mut w) = (0u64, [0u64; 2]);
        while self.head != self.tail && n < 16 {
            w[n as usize / 8] |= (self.out[self.head] as u64) << (8 * (n % 8));
            self.head = (self.head + 1) % self.out.len();
            n += 1;
        }
        [n, w[0], w[1]]
    }

    /// Up to two pending input events.
    fn take_events(&mut self) -> [u64; 3] {
        let mut r = [0u64; 3];
        let mut n = 0;
        while self.ev_len > 0 && n < 2 {
            r[1 + n] = self.evs[self.ev_head];
            self.ev_head = (self.ev_head + 1) % self.evs.len();
            self.ev_len -= 1;
            n += 1;
        }
        r[0] = n as u64 | ((self.dev.iter().flatten().any(|d| d.pointer) || self.usb_pointer) as u64) << 8;
        r
    }
}

/// Bring one device up from the capabilities in slots `base`, `base + 1`, `base + 2` (registers, queue page, config copy).
fn dev_init(which: usize, base: u64) -> Result<Dev, &'static str> {
    let (mmio_va, queue_va, cfg_va) = VAS[which];
    if mem_map(base, mmio_va, true) != 0 || mem_map(base + 1, queue_va, true) != 0 || mem_map(base + 2, cfg_va, false) != 0 {
        return Err("mapping failed");
    }
    let (mmio_va, queue_va, cfg_va) = (va(mmio_va), va(queue_va), va(cfg_va)); // (where the kernel put them)
    let (s1, _, bar_pages, _) = cap_info(base);
    let (s2, queue_pa, _, _) = cap_info(base + 1);
    if s1 != 0 || s2 != 0 {
        return Err("cap_info failed");
    }
    // SAFETY: the BAR and config-space mappings the kernel gave this driver (`bar_pages` pages at MMIO_VA / CFG_VA, per its facts).
    let pci = unsafe { virtio::Pci::open(mmio_va, bar_pages as usize * 4096, cfg_va, 0x1052) }?;
    // a pointer has absolute axes: ask the device which kinds of events it produces (virtio-input's EV_BITS query)
    pci.set_config8(0, CFG_EV_BITS);
    pci.set_config8(1, EV_ABS as u8);
    let pointer = pci.config8(2) != 0;
    pci.start()?;
    unsafe { core::ptr::write_bytes(queue_va as *mut u8, 0, 4096) }; // forget a crashed predecessor's ring state
    let q = pci.queue(0, NBUF, queue_va, queue_pa)?; // queue 0 is the event queue
    pci.driver_ok();
    let mut d = Dev { pci, q, queue_va, queue_pa, pointer };
    for id in 0..NBUF {
        d.q.post(id, virtio::Buf { pa: queue_pa + (BUF_OFF + 8 * id as usize) as u64, va: queue_va + BUF_OFF + 8 * id as usize, len: 8, dev_writes: true });
    }
    d.q.kick();
    Ok(d)
}

fn kbd_init() -> Result<Kbd, &'static str> {
    let first = dev_init(0, 1)?;
    let second = dev_init(1, 4).ok(); // (no second device: no pointer)
    Ok(Kbd {
        dev: [Some(first), second],
        shift: false,
        ctrl: false,
        alt: false,
        caps: false,
        out: [0; 64],
        head: 0,
        tail: 0,
        evs: [0; 64],
        ev_head: 0,
        ev_len: 0,
        px: 0,
        py: 0,
        moved: false,
        usb_pointer: false,
    })
}

#[allow(dead_code)]
fn kbd_driver_virtio() -> ! {
    println!("[kbd] driver starting");
    let mut k = match kbd_init() {
        Ok(k) => k,
        Err(e) => {
            println!("[kbd] init failed: {e}");
            exit(1)
        }
    };
    let kinds: alloc::vec::Vec<&str> = k.dev.iter().flatten().map(|d| if d.pointer { "pointer" } else { "keyboard" }).collect();
    println!("[kbd] virtio-input ready: {} ({NBUF} event buffers each, polled)", kinds.join(" + "));
    loop {
        let m = recv(0);
        k.pump();
        match m.w[0] {
            KBD_POLL => reply(k.take()),
            INPUT_POLL => reply(k.take_events()),
            _ => reply([0, 0, 0]),
        };
    }
}


// =====================================================================================================================
// ROCK 3C: USB input. The RK3566's two USB 2.0 host ports are OHCI controllers (the EHCI siblings hand their ports over, see
// the kernel's usb.rs). This driver talks to both: it resets each controller, enumerates what is plugged in, switches HID
// keyboards and mice to the boot protocol and polls their interrupt endpoints. Polled like the virtio driver: the
// controller keeps receiving reports into a ring of TDs between the console's polls.
// Written from the OpenHCI 1.0a specification (HCCA, endpoint and transfer descriptors, root hub), the USB 2.0 specification
// (chapter 9 requests) and the USB HID 1.11 specification (boot protocol reports, appendix B). Linux's ohci-hcd.c was read
// for the register sequences (allowed here, see README.md).
// =====================================================================================================================

// operational registers
const HC_CONTROL: usize = 0x04;
const HC_CMD: usize = 0x08;
const HC_INT_STATUS: usize = 0x0c;
const HC_INT_DISABLE: usize = 0x14;
const HC_HCCA: usize = 0x18;
const HC_CTRL_HEAD: usize = 0x20;
const HC_CTRL_CUR: usize = 0x24;
const HC_BULK_HEAD: usize = 0x28;
const HC_FM_INTERVAL: usize = 0x34;
const HC_PERIODIC_START: usize = 0x40;
const HC_LS_THRESHOLD: usize = 0x44;
const HC_RH_STATUS: usize = 0x50;
const HC_RH_PORT1: usize = 0x54;

// layout of the one DMA page of a controller
const HCCA_OFF: usize = 0x000; // 256 bytes, 256-aligned
const ED_OFF: usize = 0x100; // 4 endpoint descriptors of 16 bytes
const TD_OFF: usize = 0x200; // 32 transfer descriptors of 16 bytes
const SETUP_OFF: usize = 0x400; // 8-byte SETUP packet
const DATA_OFF: usize = 0x440; // control transfer data (up to 256 bytes)
const REPORT_OFF: usize = 0x600; // interrupt report buffers: 2 endpoints x 8 slots x 8 bytes
const ED_CTRL: usize = 0;
const RING: usize = 8; // TDs per interrupt endpoint
const TD_CTRL0: usize = 0; // control transfers use TDs 0..=3
const TD_INT0: usize = 8; // interrupt endpoint n uses TDs 8 + 8n ..
const NOT_ACCESSED: u32 = 0xF;

fn rd32(a: usize) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}
fn wr32(a: usize, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}

/// What a HID interface is.
#[derive(Clone, Copy, PartialEq)]
enum HidKind {
    Keyboard,
    Mouse,
}

#[derive(Clone, Copy)]
struct IntEp {
    kind: HidKind,
    ed: usize,
    ring: usize, // first TD slot of this endpoint's ring
    head: usize, // ring position of the oldest outstanding TD
    len: usize,
    last: [u8; 8], // previous keyboard report / mouse buttons
    held: u16,        // key being held down (keyboards): the one that auto-repeats
    next_repeat: u64, // counter value of its next repeat
}

struct Host {
    idx: usize,
    regs: usize,
    dma_va: usize,
    dma_pa: u64,
    connected: bool,
    last_ps: u32,
    eps: [Option<IntEp>; 2],
}

fn ticks_sleep(ms: u64) {
    sleep(ms.div_ceil(10).max(1)); // the scheduler's tick is 10 ms
}

/// HID usage (keyboard page) to the key numbers `map` uses (the PC/AT set-1 numbering of evdev).
fn usage_to_key(u: u8) -> u16 {
    const LETTERS: [u16; 26] = [30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44];
    match u {
        0x04..=0x1d => LETTERS[(u - 4) as usize],
        0x1e..=0x26 => 2 + (u - 0x1e) as u16, // 1..9
        0x27 => 11,                           // 0
        0x28 => 28,                           // enter
        0x29 => 1,                            // escape
        0x2a => 14,                           // backspace
        0x2b => 15,                           // tab
        0x2c => 57,                           // space
        0x2d => 12,
        0x2e => 13,
        0x2f => 26,
        0x30 => 27,
        0x31 | 0x32 => 43,
        0x33 => 39,
        0x34 => 40,
        0x35 => 41,
        0x36 => 51,
        0x37 => 52,
        0x38 => 53,
        0x39 => 58, // caps lock
        0x4a => 102, // home
        0x4b => 104, // page up
        0x4c => 111, // delete
        0x4d => 107, // end
        0x4e => 109, // page down
        0x4f => 106, // right
        0x50 => 105, // left
        0x51 => 108, // down
        0x52 => 103, // up
        _ => 0,
    }
}

impl Host {
    fn ed(&self, i: usize) -> usize {
        self.dma_va + ED_OFF + 16 * i
    }
    fn td(&self, i: usize) -> usize {
        self.dma_va + TD_OFF + 16 * i
    }
    fn pa(&self, off: usize) -> u32 {
        (self.dma_pa as usize + off) as u32
    }
    fn td_pa(&self, i: usize) -> u32 {
        self.pa(TD_OFF + 16 * i)
    }
    fn ed_pa(&self, i: usize) -> u32 {
        self.pa(ED_OFF + 16 * i)
    }
    fn reg(&self, off: usize) -> u32 {
        rd32(self.regs + off)
    }
    fn set(&self, off: usize, v: u32) {
        wr32(self.regs + off, v)
    }

    fn write_ed(&self, i: usize, w0: u32, tail: u32, head: u32, next: u32) {
        let a = self.ed(i);
        wr32(a + 4, tail);
        wr32(a + 8, head);
        wr32(a + 12, next);
        wr32(a, w0);
    }
    fn write_td(&self, i: usize, w0: u32, cbp: u32, next: u32, be: u32) {
        let a = self.td(i);
        wr32(a + 4, cbp);
        wr32(a + 8, next);
        wr32(a + 12, be);
        wr32(a, w0);
    }
    fn td_cc(&self, i: usize) -> u32 {
        rd32(self.td(i)) >> 28
    }

    /// Reset the controller and start it: HCCA, empty lists, 1 ms frames, root hub powered. (OpenHCI 1.0a section 5.1.1.)
    fn start(&mut self) -> bool {
        // zero the whole DMA page: HCCA, descriptors and buffers
        for o in (0..4096).step_by(4) {
            wr32(self.dma_va + o, 0);
        }
        self.set(HC_CMD, 1); // HostControllerReset
        for _ in 0..50 {
            if self.reg(HC_CMD) & 1 == 0 {
                break;
            }
            ticks_sleep(1);
        }
        if self.reg(HC_CMD) & 1 != 0 {
            println!("[usb{}] controller reset did not finish", self.idx);
            return false;
        }
        self.set(HC_INT_DISABLE, 0xC000_007F); // polled: no interrupts at all
        // the control list starts with a skipped endpoint, so it is harmless while empty
        self.write_ed(ED_CTRL, 1 << 14, self.td_pa(TD_CTRL0 + 3), self.td_pa(TD_CTRL0 + 3), 0);
        self.set(HC_HCCA, self.pa(HCCA_OFF));
        self.set(HC_CTRL_HEAD, self.ed_pa(ED_CTRL));
        self.set(HC_CTRL_CUR, 0);
        self.set(HC_BULK_HEAD, 0);
        self.set(HC_FM_INTERVAL, 0x2778_2EDF);
        self.set(HC_PERIODIC_START, 0x2A2F);
        self.set(HC_LS_THRESHOLD, 0x0628);
        // operational; control list enabled (bulk and isochronous not used), periodic list enabled, 4:1 control/bulk ratio
        self.set(HC_CONTROL, (0b10 << 6) | (1 << 4) | (1 << 2) | 0b11);
        self.set(HC_RH_STATUS, 1 << 16); // SetGlobalPower
        self.set(HC_RH_PORT1, 1 << 8); // SetPortPower
        true
    }

    /// One control transfer on the default control endpoint. `req` is the 8-byte SETUP packet; `data_in` = how many bytes the
    /// data stage reads (0: none). Returns the bytes read (in the data buffer) or None on error.
    fn control(&self, fa: u32, mps: u32, lowspeed: bool, req: [u8; 8], data_in: usize) -> Option<usize> {
        // SETUP packet into its buffer
        for i in 0..8 {
            unsafe { write_volatile((self.dma_va + SETUP_OFF + i) as *mut u8, req[i]) };
        }
        for o in (0..256).step_by(4) {
            wr32(self.dma_va + DATA_OFF + o, 0);
        }
        let (setup_pa, data_pa) = (self.pa(SETUP_OFF), self.pa(DATA_OFF));
        let (t0, t1, t2, t3) = (TD_CTRL0, TD_CTRL0 + 1, TD_CTRL0 + 2, TD_CTRL0 + 3);
        // stop the list from looking at the endpoint while we rewrite it
        self.set(HC_CONTROL, self.reg(HC_CONTROL) & !(1 << 4));
        ticks_sleep(2);
        let nac = NOT_ACCESSED << 28;
        let ed0 = fa | (mps << 16) | ((lowspeed as u32) << 13);
        const SETUP: u32 = 0b00 << 19;
        const OUT: u32 = 0b01 << 19;
        const IN: u32 = 0b10 << 19;
        const NOINT: u32 = 7 << 21;
        const DATA0: u32 = 0b10 << 24;
        const DATA1: u32 = 0b11 << 24;
        let last;
        if data_in > 0 {
            self.write_td(t0, nac | SETUP | NOINT | DATA0, setup_pa, self.td_pa(t1), setup_pa + 7);
            self.write_td(t1, nac | IN | NOINT | DATA1 | (1 << 18), data_pa, self.td_pa(t2), data_pa + data_in as u32 - 1);
            self.write_td(t2, nac | OUT | NOINT | DATA1, 0, self.td_pa(t3), 0);
            last = t2;
        } else {
            self.write_td(t0, nac | SETUP | NOINT | DATA0, setup_pa, self.td_pa(t2), setup_pa + 7);
            self.write_td(t2, nac | IN | NOINT | DATA1, 0, self.td_pa(t3), 0);
            last = t2;
        }
        self.write_td(t3, 0, 0, 0, 0); // the dummy tail
        self.write_ed(ED_CTRL, ed0, self.td_pa(t3), self.td_pa(t0), 0);
        self.set(HC_CTRL_CUR, 0);
        self.set(HC_CONTROL, self.reg(HC_CONTROL) | (1 << 4));
        self.set(HC_CMD, 1 << 1); // ControlListFilled
        let mut ok = false;
        for _ in 0..60 {
            ticks_sleep(10);
            if self.td_cc(last) != NOT_ACCESSED {
                ok = true;
                break;
            }
        }
        // park the endpoint again
        self.set(HC_CONTROL, self.reg(HC_CONTROL) & !(1 << 4));
        let cc = self.td_cc(last);
        let first_cc = self.td_cc(t0);
        self.write_ed(ED_CTRL, 1 << 14, self.td_pa(t3), self.td_pa(t3), 0);
        self.set(HC_CONTROL, self.reg(HC_CONTROL) | (1 << 4));
        if !ok || cc != 0 || first_cc != 0 {
            println!("[usb{}] control transfer {:02x}{:02x} failed: setup cc={first_cc} last cc={cc} (accessed: {ok})", self.idx, req[0], req[1]);
            return None;
        }
        // bytes actually read: the data TD's current buffer pointer is 0 when everything arrived
        if data_in > 0 {
            let cbp = rd32(self.td(t1) + 4);
            Some(if cbp == 0 { data_in } else { (cbp - data_pa) as usize })
        } else {
            Some(0)
        }
    }

    fn data(&self, i: usize) -> u8 {
        unsafe { read_volatile((self.dma_va + DATA_OFF + i) as *const u8) }
    }

    /// A device appeared on the root port: reset it, give it an address, read its configuration, switch its HID interfaces to
    /// the boot protocol and start polling their interrupt endpoints.
    fn enumerate(&mut self) {
        let low = self.reg(HC_RH_PORT1) >> 9 & 1 == 1;
        println!("[usb{}] device attached ({} speed): resetting the port", self.idx, if low { "low" } else { "full" });
        ticks_sleep(150); // let the connection settle (USB 2.0 section 7.1.7.3)
        self.set(HC_RH_PORT1, 1 << 4); // SetPortReset
        for _ in 0..30 {
            ticks_sleep(10);
            if self.reg(HC_RH_PORT1) & (1 << 20) != 0 {
                break; // PortResetStatusChange
            }
        }
        self.set(HC_RH_PORT1, (1 << 20) | (1 << 16)); // clear the change bits
        ticks_sleep(20);
        let ps = self.reg(HC_RH_PORT1);
        if ps & 2 == 0 {
            println!("[usb{}] port not enabled after reset (status {ps:#x})", self.idx);
            return;
        }
        let low = ps >> 9 & 1 == 1;
        let mps0: u32 = if low { 8 } else { 64 };
        // 1. device descriptor, first 8 bytes: bMaxPacketSize0
        let Some(n) = self.control(0, mps0, low, [0x80, 6, 0, 1, 0, 0, 8, 0], 8) else { return };
        if n < 8 {
            return;
        }
        let mps = self.data(7) as u32;
        // 2. address
        let addr = 1 + self.idx as u32;
        if self.control(0, mps, low, [0, 5, addr as u8, 0, 0, 0, 0, 0], 0).is_none() {
            return;
        }
        ticks_sleep(20);
        // 3. device descriptor (vendor/product, for the log), then the configuration descriptor
        let Some(_) = self.control(addr, mps, low, [0x80, 6, 0, 1, 0, 0, 18, 0], 18) else { return };
        let (vid, pid) = (self.data(8) as u16 | (self.data(9) as u16) << 8, self.data(10) as u16 | (self.data(11) as u16) << 8);
        println!("[usb{}] device {vid:04x}:{pid:04x}, class {}, max packet {mps}", self.idx, self.data(4));
        let Some(_) = self.control(addr, mps, low, [0x80, 6, 0, 2, 0, 0, 9, 0], 9) else { return };
        let total = (self.data(2) as usize | (self.data(3) as usize) << 8).min(255);
        let cfg_value = self.data(5);
        let Some(got) = self.control(addr, mps, low, [0x80, 6, 0, 2, 0, 0, total as u8, 0], total) else { return };
        // walk the descriptors: interfaces (type 4) and their endpoints (type 5)
        let mut found: [Option<(HidKind, u8, u8, u32, u32)>; 2] = [None; 2]; // kind, interface, endpoint, max packet, interval
        let (mut i, mut cur_iface, mut cur_kind) = (0usize, 0u8, None);
        while i + 2 <= got {
            let (len, ty) = (self.data(i) as usize, self.data(i + 1));
            if len < 2 || i + len > got {
                break;
            }
            if ty == 4 && len >= 9 {
                cur_iface = self.data(i + 2);
                // class 3 (HID), subclass 1 (boot interface), protocol 1 keyboard / 2 mouse
                cur_kind = match (self.data(i + 5), self.data(i + 6), self.data(i + 7)) {
                    (3, 1, 1) => Some(HidKind::Keyboard),
                    (3, 1, 2) => Some(HidKind::Mouse),
                    _ => None,
                };
            } else if ty == 5 && len >= 7 {
                let (addr_ep, attrs) = (self.data(i + 2), self.data(i + 3));
                if let (Some(kind), true) = (cur_kind, addr_ep & 0x80 != 0 && attrs & 3 == 3) {
                    if let Some(slot) = found.iter_mut().find(|s| s.is_none()) {
                        *slot = Some((kind, cur_iface, addr_ep & 0xf, (self.data(i + 4) as u32 | (self.data(i + 5) as u32) << 8) & 0x7ff, self.data(i + 6) as u32));
                        cur_kind = None; // one endpoint per interface
                    }
                }
            }
            i += len;
        }
        if found.iter().all(|f| f.is_none()) {
            println!("[usb{}] no HID boot keyboard or mouse interface on this device", self.idx);
            return;
        }
        // 4. configuration, then per interface: boot protocol, no idle
        if self.control(addr, mps, low, [0, 9, cfg_value, 0, 0, 0, 0, 0], 0).is_none() {
            return;
        }
        let mut n_eps = 0;
        for (slot, f) in found.iter().enumerate() {
            let Some((kind, iface, ep, mp, interval)) = *f else { continue };
            let _ = self.control(addr, mps, low, [0x21, 0x0b, 0, 0, iface, 0, 0, 0], 0); // SET_PROTOCOL(boot)
            let _ = self.control(addr, mps, low, [0x21, 0x0a, 0, 0, iface, 0, 0, 0], 0); // SET_IDLE(0)
            println!("[usb{}] {} on interface {iface}, endpoint {ep}, max packet {mp}, interval {interval} ms", self.idx, if kind == HidKind::Keyboard { "keyboard" } else { "mouse" });
            let ed_i = 1 + slot;
            let ring = TD_INT0 + RING * slot;
            let len = (mp as usize).clamp(3, 8);
            // the ring: RING-1 TDs outstanding, the last slot is the dummy tail
            for k in 0..RING - 1 {
                self.arm(ring, k, slot, len, self.td_pa(ring + k + 1));
            }
            self.write_td(ring + RING - 1, 0, 0, 0, 0);
            let w0 = addr | (ep as u32) << 7 | (0b10 << 11) | ((low as u32) << 13) | (mp.max(len as u32) << 16);
            self.write_ed(ed_i, w0, self.td_pa(ring + RING - 1), self.td_pa(ring), if slot == 0 { 0 } else { 0 });
            self.eps[slot] = Some(IntEp { kind, ed: ed_i, ring, head: 0, len, last: [0; 8], held: 0, next_repeat: 0 });
            n_eps += 1;
        }
        // 5. the periodic list: every HCCA interrupt slot (so every 1 ms frame) points at the endpoint chain
        let first = (0..2).find(|&s| self.eps[s].is_some());
        if let Some(f) = first {
            if let (Some(a), Some(b)) = (self.eps[f], (f + 1..2).find_map(|s| self.eps[s])) {
                // chain ed a -> ed b
                self.write_ed(a.ed, rd32(self.ed(a.ed)), rd32(self.ed(a.ed) + 4), rd32(self.ed(a.ed) + 8), self.ed_pa(b.ed));
            }
            let head = self.ed_pa(self.eps[f].unwrap().ed);
            for k in 0..32 {
                wr32(self.dma_va + HCCA_OFF + 4 * k, head);
            }
        }
        println!("[usb{}] ready: {n_eps} HID endpoint(s) polling", self.idx);
    }

    /// Fill ring slot `k` of an interrupt endpoint with a fresh IN transfer into its report buffer.
    fn arm(&self, ring: usize, k: usize, ep_slot: usize, len: usize, next: u32) {
        let buf = self.pa(REPORT_OFF + (ep_slot * RING + k) * 8);
        for o in 0..8 {
            unsafe { write_volatile((self.dma_va + REPORT_OFF + (ep_slot * RING + k) * 8 + o) as *mut u8, 0) };
        }
        // IN, rounding (short reports are fine), no interrupt, data toggle from the endpoint
        self.write_td(ring + k, (NOT_ACCESSED << 28) | (1 << 18) | (0b10 << 19) | (7 << 21), buf, next, buf + len as u32 - 1);
    }

    fn drop_device(&mut self) {
        println!("[usb{}] device removed", self.idx);
        for k in 0..32 {
            wr32(self.dma_va + HCCA_OFF + 4 * k, 0);
        }
        self.eps = [None; 2];
    }

    /// Hot-plug handling and interrupt-endpoint draining; called whenever the console polls.
    fn poll(&mut self, k: &mut Kbd) {
        let ps = self.reg(HC_RH_PORT1);
        if ps != self.last_ps {
            println!("[usb{}] root port status {ps:#x} (connected {}, enabled {}, low speed {})", self.idx, ps & 1, ps >> 1 & 1, ps >> 9 & 1);
            self.last_ps = ps;
        }
        if ps & (1 << 16) != 0 {
            self.set(HC_RH_PORT1, 1 << 16); // clear ConnectStatusChange
            let now = ps & 1 == 1;
            if self.connected {
                self.drop_device();
            }
            self.connected = now;
            if now {
                self.enumerate();
            }
        }
        for slot in 0..2 {
            let Some(mut ep) = self.eps[slot] else { continue };
            // an endpoint the controller halted (stall, error): un-halt it
            let headp = rd32(self.ed(ep.ed) + 8);
            if headp & 1 != 0 {
                wr32(self.ed(ep.ed) + 8, headp & !1);
            }
            for _ in 0..RING {
                let td = ep.ring + ep.head;
                if self.td_cc(td) == NOT_ACCESSED {
                    break;
                }
                let ok = self.td_cc(td) == 0;
                let mut rep = [0u8; 8];
                if ok {
                    for o in 0..8 {
                        rep[o] = unsafe { read_volatile((self.dma_va + REPORT_OFF + (slot * RING + ep.head) * 8 + o) as *const u8) };
                    }
                    match ep.kind {
                        HidKind::Keyboard => keyboard_report(k, &mut ep, rep),
                        HidKind::Mouse => mouse_report(k, &mut ep.last, rep),
                    }
                }
                // re-arm: the dummy tail becomes this report's successor, the slot we just drained becomes the new tail
                let dummy = (ep.head + RING - 1) % RING;
                let next_tail = self.td_pa(ep.ring + ep.head);
                self.arm(ep.ring, dummy, slot, ep.len, next_tail);
                self.write_td(ep.ring + ep.head, 0, 0, 0, 0);
                wr32(self.ed(ep.ed) + 4, next_tail);
                ep.head = (ep.head + 1) % RING;
            }
            // auto-repeat: a USB keyboard reports a key going down once; the host repeats it while it stays down
            if ep.kind == HidKind::Keyboard && ep.held != 0 {
                let now = counter();
                if now >= ep.next_repeat {
                    k.key(ep.held, 2);
                    ep.next_repeat = now + REPEAT_INTERVAL;
                }
            }
            self.eps[slot] = Some(ep);
        }
    }
}

const REPEAT_DELAY: u64 = 12_000_000; // 500 ms at 24 MHz
const REPEAT_INTERVAL: u64 = 800_000; // 33 ms: 30 repeats a second

fn counter() -> u64 {
    let c: u64;
    unsafe { core::arch::asm!("mrs {}, cntvct_el0", out(reg) c, options(nomem, nostack)) };
    c
}

fn keyboard_report(k: &mut Kbd, ep: &mut IntEp, rep: [u8; 8]) {
    let last = &mut ep.last;
    // modifier byte: bit 0..7 = LCtrl LShift LAlt LGui RCtrl RShift RAlt RGui
    const MODS: [u16; 8] = [29, 42, 56, 125, 97, 54, 100, 126];
    for b in 0..8 {
        let (was, is) = (last[0] >> b & 1, rep[0] >> b & 1);
        if was != is {
            k.key(MODS[b], is as u32);
        }
    }
    for &u in &last[2..8] {
        if u > 3 && !rep[2..8].contains(&u) {
            let code = usage_to_key(u);
            if code != 0 {
                k.key(code, 0);
                if ep.held == code {
                    ep.held = 0;
                }
            }
        }
    }
    for &u in &rep[2..8] {
        if u > 3 && !last[2..8].contains(&u) {
            let code = usage_to_key(u);
            if code != 0 {
                k.key(code, 1);
                // modifier-like keys (caps lock) do not repeat; every other key starts repeating after a delay
                if code != 58 {
                    ep.held = code;
                    ep.next_repeat = counter() + REPEAT_DELAY;
                }
            }
        }
    }
    *last = rep;
}

fn mouse_report(k: &mut Kbd, last: &mut [u8; 8], rep: [u8; 8]) {
    // boot protocol: byte 0 buttons (bit 0 left, 1 right, 2 middle), byte 1 dx, byte 2 dy, (byte 3 wheel)
    for b in 0..3 {
        let (was, is) = (last[0] >> b & 1, rep[0] >> b & 1);
        if was != is {
            k.push_event(ev::pack(ev::BUTTON, b as u16 + 1, is as i32));
        }
    }
    let (dx, dy) = (rep[1] as i8 as i32, rep[2] as i8 as i32);
    if dx != 0 || dy != 0 {
        // the console wants absolute positions 0..32767: about 17 units per pixel across 1920 and 30 down 1080; the counts are scaled up 1.4x (24, 42) so the pointer feels as it did on the old 1024x768 picture.
        // Acceleration: up to 3 counts per report (10 ms) the pointer is exact, beyond that it speeds up to 4x.
        let speed = dx.abs() + dy.abs();
        let gain16 = if speed <= 3 { 16 } else { (16 + (speed - 3) * 5).min(64) };
        k.px = (k.px + dx * 24 * gain16 / 16).clamp(0, 32767);
        k.py = (k.py + dy * 42 * gain16 / 16).clamp(0, 32767);
        k.push_move();
    }
    let wheel = rep[3] as i8 as i32;
    if wheel != 0 {
        k.push_event(ev::pack(ev::WHEEL, 0, wheel));
    }
    *last = rep;
}

fn usb_init_host(idx: usize, mmio_slot: u64, dma_slot: u64) -> Option<Host> {
    let (regs_va, dma_va) = if idx == 0 { (0x8020_0000usize, 0x8021_0000usize) } else { (0x8024_0000, 0x8025_0000) };
    if mem_map(mmio_slot, regs_va, true) != 0 || mem_map(dma_slot, dma_va, true) != 0 {
        println!("[usb{idx}] mapping failed");
        return None;
    }
    let (s, dma_pa, _, _) = cap_info(dma_slot);
    if s != 0 {
        println!("[usb{idx}] cap_info failed");
        return None;
    }
    let (regs, dma) = (va(regs_va), va(dma_va));
    let rev = rd32(regs) & 0xff;
    if rev != 0x10 {
        println!("[usb{idx}] unexpected OHCI revision {rev:#x}");
        return None;
    }
    let mut h = Host { idx, regs, dma_va: dma, dma_pa, connected: false, last_ps: 0, eps: [None; 2] };
    if !h.start() {
        return None;
    }
    println!("[usb{idx}] OHCI controller running (root hub: {} port)", h.reg(0x48) & 0xff);
    Some(h)
}

// =====================================================================================================================
// xHCI (DWC3 on the RK3566): the two USB 3 controllers also carry USB 2.0 ports, one of which is the board's second black
// port. Written from the eXtensible Host Controller Interface specification 1.1 (rings, TRBs, contexts, slots) and USB 2.0
// chapter 9; Linux's xhci.c / xhci-mem.c / xhci-ring.c were read for the command sequences. Polled; one device per root port,
// no hubs. The controller's memory is one uncached DMA area (layout below); this driver is the only user.
// =====================================================================================================================
const X_USBCMD: usize = 0x00;
const X_USBSTS: usize = 0x04;
const X_CRCR: usize = 0x18;
const X_DCBAAP: usize = 0x30;
const X_CONFIG: usize = 0x38;
const X_PORTSC: usize = 0x400;

const XD_DCBAA: usize = 0x0000;
const XD_SCRATCH_ARR: usize = 0x0800;
const XD_SCRATCH_BUF: usize = 0x1000;
const XD_CMD_RING: usize = 0x2000; // 64 TRBs
const XD_EVT_RING: usize = 0x2400; // 64 TRBs
const XD_ERST: usize = 0x2800;
const XD_OUT_CTX: usize = 0x3000; // output (device) contexts, 0x800 each, one per root port
const XD_IN_CTX: usize = 0x4000; // input context
const XD_EP0_RING: usize = 0x5000; // 64 TRBs per port
const XD_INT_RING: usize = 0x6000; // 32 TRBs (0x200) per (port, interface): 4 rings
const XD_CTRL_BUF: usize = 0x7000; // control transfer data (256 bytes)
const XD_REPORT: usize = 0x7200; // interrupt report buffers: 4 endpoints x 256 bytes
const X_RING: usize = 64;
const X_INT_RING: usize = 32;

fn xr32(a: usize) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}
fn xw32(a: usize, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}

/// A transfer or command ring (a producer view): `n` TRBs, the last one a Link TRB back to the start.
struct XRing {
    va: usize,
    pa: u32,
    n: usize,
    enq: usize,
    cycle: u32,
}

impl XRing {
    fn new(va: usize, pa: u32, n: usize) -> XRing {
        for o in (0..n * 16).step_by(4) {
            xw32(va + o, 0);
        }
        // the Link TRB: points back to the start and toggles the producer's cycle state; its cycle bit is set when we reach it
        xw32(va + (n - 1) * 16, pa);
        xw32(va + (n - 1) * 16 + 12, (6 << 10) | (1 << 1));
        XRing { va, pa, n, enq: 0, cycle: 1 }
    }
    /// Queue a TRB (`ctrl` without the cycle bit). Returns its physical address.
    fn push(&mut self, p0: u32, p1: u32, status: u32, ctrl: u32) -> u32 {
        let a = self.va + self.enq * 16;
        let pa = self.pa + (self.enq * 16) as u32;
        xw32(a, p0);
        xw32(a + 4, p1);
        xw32(a + 8, status);
        xw32(a + 12, ctrl | self.cycle); // the cycle bit makes it visible to the controller: written last
        self.enq += 1;
        if self.enq == self.n - 1 {
            let l = self.va + (self.n - 1) * 16 + 12;
            xw32(l, (6 << 10) | (1 << 1) | self.cycle); // hand the Link TRB over with the current cycle state ...
            self.enq = 0;
            self.cycle ^= 1; // ... and flip it for the next lap
        }
        pa
    }
}

struct XEp {
    kind: HidKind,
    dci: u32,
    ring: XRing,
    len: usize,
    last: [u8; 8],
    held: u16,
    next_repeat: u64,
    buf_off: usize, // offset of this endpoint's report buffers in the DMA area
    reported: bool,
}

struct XDev {
    slot: u32,
    speed: u32,
    ep0: XRing,
    eps: [Option<XEp>; 2],
}

struct Xhci {
    idx: usize,
    cap: usize,
    op: usize,
    rt: usize,
    db: usize,
    dma_va: usize,
    dma_pa: u32,
    ctx_size: usize,
    cmd: XRing,
    ev_deq: usize,
    ev_cycle: u32,
    dev: [Option<XDev>; 2],
    last_ps: [u32; 2],
    // results the dispatcher fills while a command / control transfer is being waited for
    cmd_wait: u32,
    cmd_done: Option<(u32, u32)>, // (completion code, slot)
    ctrl_wait: u32,
    ctrl_done: Option<(u32, u32)>, // (completion code, bytes remaining)
    ctrl_short: Option<u32>, // bytes not transferred, from a short-packet event on the data stage
}

impl Xhci {
    fn pa(&self, off: usize) -> u32 {
        self.dma_pa + off as u32
    }
    fn va(&self, off: usize) -> usize {
        self.dma_va + off
    }
    fn ring_doorbell(&self, slot: u32, target: u32) {
        xw32(self.db + 4 * slot as usize, target);
    }
    fn ctx(&self, base: usize, i: usize) -> usize {
        base + i * self.ctx_size
    }

    fn start(&mut self) -> bool {
        // wait for "controller not ready" to clear, then reset
        for _ in 0..100 {
            if xr32(self.op + X_USBSTS) & (1 << 11) == 0 {
                break;
            }
            ticks_sleep(1);
        }
        xw32(self.op + X_USBCMD, xr32(self.op + X_USBCMD) & !1); // stop
        for _ in 0..100 {
            if xr32(self.op + X_USBSTS) & 1 != 0 {
                break; // HCHalted
            }
            ticks_sleep(1);
        }
        xw32(self.op + X_USBCMD, 1 << 1); // HCRST
        for _ in 0..200 {
            if xr32(self.op + X_USBCMD) & (1 << 1) == 0 && xr32(self.op + X_USBSTS) & (1 << 11) == 0 {
                break;
            }
            ticks_sleep(1);
        }
        if xr32(self.op + X_USBCMD) & (1 << 1) != 0 {
            println!("[xhci{}] controller reset did not finish", self.idx);
            return false;
        }
        for o in (0..0x8000).step_by(4) {
            xw32(self.dma_va + o, 0);
        }
        let hcs2 = xr32(self.cap + 8);
        let scratch = ((hcs2 >> 21 & 0x1f) << 5 | (hcs2 >> 27 & 0x1f)) as usize;
        if scratch > 1 {
            println!("[xhci{}] needs {scratch} scratchpad buffers: not supported", self.idx);
            return false;
        }
        if scratch == 1 {
            xw32(self.va(XD_DCBAA), self.pa(XD_SCRATCH_ARR)); // DCBAA[0] -> scratchpad buffer array
            xw32(self.va(XD_SCRATCH_ARR), self.pa(XD_SCRATCH_BUF)); // its one entry
        }
        xw32(self.op + X_CONFIG, 8); // slots enabled
        xw32(self.op + X_DCBAAP, self.pa(XD_DCBAA));
        xw32(self.op + X_DCBAAP + 4, 0);
        self.cmd = XRing::new(self.va(XD_CMD_RING), self.pa(XD_CMD_RING), X_RING);
        xw32(self.op + X_CRCR, self.pa(XD_CMD_RING) | 1); // ring cycle state 1
        xw32(self.op + X_CRCR + 4, 0);
        // event ring: one segment of 64 TRBs
        xw32(self.va(XD_ERST), self.pa(XD_EVT_RING));
        xw32(self.va(XD_ERST) + 8, X_RING as u32);
        let ir = self.rt + 0x20;
        xw32(ir + 0x08, 1); // ERSTSZ
        xw32(ir + 0x18, self.pa(XD_EVT_RING)); // ERDP
        xw32(ir + 0x1c, 0);
        xw32(ir + 0x10, self.pa(XD_ERST)); // ERSTBA (written last: it starts the ring)
        xw32(ir + 0x14, 0);
        self.ev_deq = 0;
        self.ev_cycle = 1;
        xw32(self.op + X_USBCMD, 1); // run
        for _ in 0..100 {
            if xr32(self.op + X_USBSTS) & 1 == 0 {
                return true; // no longer halted
            }
            ticks_sleep(1);
        }
        println!("[xhci{}] controller did not start (USBSTS {:#x})", self.idx, xr32(self.op + X_USBSTS));
        false
    }

    fn next_event(&mut self) -> Option<[u32; 4]> {
        let a = self.va(XD_EVT_RING) + self.ev_deq * 16;
        let c = xr32(a + 12);
        if c & 1 != self.ev_cycle {
            return None;
        }
        let ev = [xr32(a), xr32(a + 4), xr32(a + 8), c];
        self.ev_deq += 1;
        if self.ev_deq == X_RING {
            self.ev_deq = 0;
            self.ev_cycle ^= 1;
        }
        // tell the controller how far we got (and clear "event handler busy")
        xw32(self.rt + 0x20 + 0x18, self.pa(XD_EVT_RING + self.ev_deq * 16) | (1 << 3));
        xw32(self.rt + 0x20 + 0x1c, 0);
        Some(ev)
    }

    fn dispatch(&mut self, k: &mut Kbd, ev: [u32; 4]) {
        let ty = (ev[3] >> 10) & 0x3f;
        match ty {
            33 => {
                // command completion: parameter = the command TRB, status[31:24] completion code, control[31:24] slot
                if ev[0] == self.cmd_wait {
                    self.cmd_done = Some((ev[2] >> 24, ev[3] >> 24));
                }
            }
            32 => {
                let (slot, dci, cc, rem) = (ev[3] >> 24, (ev[3] >> 16) & 0x1f, ev[2] >> 24, ev[2] & 0xff_ffff);
                if dci == 1 && ev[0] == self.ctrl_wait {
                    self.ctrl_done = Some((cc, rem));
                } else if dci == 1 {
                    if cc == 13 {
                        self.ctrl_short = Some(rem); // short packet on the data stage: the status stage follows
                    }
                } else {
                    self.interrupt_done(k, slot, dci, ev[0], cc, rem);
                }
            }
            _ => {} // port status changes (we poll PORTSC), host controller events
        }
    }

    /// A completed interrupt IN transfer: hand the report to the HID decoder and queue a fresh transfer in its place.
    fn interrupt_done(&mut self, k: &mut Kbd, slot: u32, dci: u32, trb_pa: u32, cc: u32, rem: u32) {
        let dma_va = self.dma_va;
        let Some(dev) = self.dev.iter_mut().flatten().find(|d| d.slot == slot) else { return };
        let Some(ep) = dev.eps.iter_mut().flatten().find(|e| e.dci == dci) else { return };
        let slot_idx = (trb_pa.wrapping_sub(ep.ring.pa) / 16) as usize;
        if slot_idx >= X_INT_RING - 1 {
            return;
        }
        if cc == 1 || cc == 13 {
            let got = ep.len.saturating_sub(rem as usize);
            let mut rep = [0u8; 8];
            for o in 0..got.min(8) {
                rep[o] = unsafe { read_volatile((dma_va + ep.buf_off + slot_idx * 8 + o) as *const u8) };
            }
            match ep.kind {
                HidKind::Keyboard => xkeyboard(k, ep, rep),
                HidKind::Mouse => xmouse(k, ep, rep),
            }
        } else if !ep.reported {
            ep.reported = true;
            println!("[xhci{}] interrupt transfer failed, completion code {cc}", self.idx);
        }
        // queue the replacement at the enqueue position, with its own report buffer
        let e = ep.ring.enq;
        let buf = self.dma_pa + (ep.buf_off + e * 8) as u32;
        for o in 0..8 {
            unsafe { write_volatile((dma_va + ep.buf_off + e * 8 + o) as *mut u8, 0) };
        }
        ep.ring.push(buf, 0, ep.len as u32, (1 << 10) | (1 << 5) | (1 << 2)); // Normal TRB, IOC, ISP
        xw32(self.db + 4 * slot as usize, dci);
    }

    /// Process whatever events are waiting.
    fn drain(&mut self, k: &mut Kbd) {
        while let Some(ev) = self.next_event() {
            self.dispatch(k, ev);
        }
    }

    /// Issue a command and wait for its completion event. Returns (completion code, slot id).
    fn command(&mut self, k: &mut Kbd, p0: u32, p1: u32, ctrl: u32) -> Option<(u32, u32)> {
        self.cmd_done = None;
        let pa = self.cmd.push(p0, p1, 0, ctrl);
        self.cmd_wait = pa;
        self.ring_doorbell(0, 0);
        for _ in 0..2000 {
            self.drain(k);
            if let Some(r) = self.cmd_done.take() {
                return Some(r);
            }
            sleep_us(1000);
        }
        println!("[xhci{}] command timed out", self.idx);
        let ir = self.rt + 0x20;
        println!(
            "[xhci{}]   USBCMD={:#x} USBSTS={:#x} CRCR={:#x} IMAN={:#x} ERSTSZ={:#x} ERSTBA={:#x} ERDP={:#x} deq={} cycle={} cmd_wait={:#x}",
            self.idx, xr32(self.op + X_USBCMD), xr32(self.op + X_USBSTS), xr32(self.op + X_CRCR), xr32(ir), xr32(ir + 8), xr32(ir + 0x10), xr32(ir + 0x18), self.ev_deq, self.ev_cycle, self.cmd_wait
        );
        for i in 0..3 {
            let a = self.va(XD_EVT_RING) + i * 16;
            println!("[xhci{}]   event[{i}] = {:#x} {:#x} {:#x} {:#x}", self.idx, xr32(a), xr32(a + 4), xr32(a + 8), xr32(a + 12));
        }
        for port in 0..2 {
            let oc = self.va(XD_OUT_CTX + port * 0x800);
            let w = |o: usize| xr32(oc + o);
            println!(
                "[xhci{}]   port {} PORTSC={:#x}; output ctx slot: {:#x} {:#x} {:#x} {:#x}; ep0: {:#x} {:#x} {:#x} {:#x}",
                self.idx, port + 1, xr32(self.portsc(port)), w(0), w(4), w(8), w(12), w(self.ctx_size), w(self.ctx_size + 4), w(self.ctx_size + 8), w(self.ctx_size + 12)
            );
        }
        let a = self.va(XD_CMD_RING);
        println!("[xhci{}]   cmd[0] = {:#x} {:#x} {:#x} {:#x}", self.idx, xr32(a), xr32(a + 4), xr32(a + 8), xr32(a + 12));
        None
    }

    /// One control transfer on a device's default endpoint. Returns the bytes read.
    fn control(&mut self, k: &mut Kbd, port: usize, req: [u8; 8], data_in: usize) -> Option<usize> {
        let (slot, buf_pa) = (self.dev[port].as_ref()?.slot, self.pa(XD_CTRL_BUF));
        for o in (0..256).step_by(4) {
            xw32(self.va(XD_CTRL_BUF) + o, 0);
        }
        let p0 = u32::from_le_bytes([req[0], req[1], req[2], req[3]]);
        let p1 = u32::from_le_bytes([req[4], req[5], req[6], req[7]]);
        let trt = if data_in > 0 { 3 } else { 0 };
        let ep0 = &mut self.dev[port].as_mut()?.ep0;
        ep0.push(p0, p1, 8, (2 << 10) | (1 << 6) | (trt << 16)); // Setup stage, immediate data
        if data_in > 0 {
            ep0.push(buf_pa, 0, data_in as u32, (3 << 10) | (1 << 16) | (1 << 2)); // Data stage IN, interrupt on short packet
        }
        let dir = if data_in > 0 { 0 } else { 1 << 16 }; // status stage runs the other way
        let status_pa = ep0.push(0, 0, 0, (4 << 10) | (1 << 5) | dir); // Status stage, IOC
        self.ctrl_wait = status_pa;
        self.ctrl_done = None;
        self.ctrl_short = None;
        self.ring_doorbell(slot, 1);
        for _ in 0..500 {
            self.drain(k);
            if let Some((cc, _)) = self.ctrl_done.take() {
                if cc != 1 {
                    println!("[xhci{}] control transfer {:02x}{:02x} failed, completion code {cc}", self.idx, req[0], req[1]);
                    return None;
                }
                return Some(match self.ctrl_short.take() {
                    Some(rem) => data_in.saturating_sub(rem as usize),
                    None => data_in,
                });
            }
            sleep_us(1000);
        }
        println!("[xhci{}] control transfer {:02x}{:02x} timed out", self.idx, req[0], req[1]);
        None
    }

    fn data(&self, i: usize) -> u8 {
        unsafe { read_volatile((self.dma_va + XD_CTRL_BUF + i) as *const u8) }
    }

    fn portsc(&self, port: usize) -> usize {
        self.op + X_PORTSC + 0x10 * port
    }

    /// A device is connected to root port `port` (0-based): reset it, give it a slot and an address, read its descriptors, configure
    /// its HID boot interfaces and start their interrupt transfers.
    fn enumerate(&mut self, k: &mut Kbd, port: usize) {
        let ps = xr32(self.portsc(port));
        println!("[xhci{}] port {} connected (PORTSC {ps:#x}): resetting", self.idx, port + 1);
        ticks_sleep(100);
        // reset: PR, keeping port power; wait for the reset-change flag
        xw32(self.portsc(port), (1 << 9) | (1 << 4));
        for _ in 0..50 {
            ticks_sleep(10);
            if xr32(self.portsc(port)) & (1 << 21) != 0 {
                break;
            }
        }
        xw32(self.portsc(port), (1 << 9) | (0x7f << 17)); // clear the change flags
        ticks_sleep(20);
        let ps = xr32(self.portsc(port));
        if ps & 2 == 0 || ps & 1 == 0 {
            println!("[xhci{}] port {} not enabled after reset (PORTSC {ps:#x})", self.idx, port + 1);
            return;
        }
        let speed = (ps >> 10) & 0xf; // 1 full, 2 low, 3 high, 4 super
        let mps0: u32 = match speed {
            2 => 8,
            1 => 8,
            3 => 64,
            _ => 512,
        };
        // 1. a slot
        let Some((cc, slot)) = self.command(k, 0, 0, 9 << 10) else { return };
        if cc != 1 {
            println!("[xhci{}] Enable Slot failed, code {cc}", self.idx);
            return;
        }
        // 2. address it: input context with the slot and the default endpoint
        let (out_pa, in_va, in_pa) = (self.pa(XD_OUT_CTX + port * 0x800), self.va(XD_IN_CTX), self.pa(XD_IN_CTX));
        for o in (0..0x1000).step_by(4) {
            xw32(in_va + o, 0);
            xw32(self.va(XD_OUT_CTX + port * 0x800) + (o % 0x800), 0);
        }
        xw32(self.va(XD_DCBAA) + 8 * slot as usize, out_pa);
        let ep0 = XRing::new(self.va(XD_EP0_RING + port * 0x400), self.pa(XD_EP0_RING + port * 0x400), X_RING);
        let (icc, slotc, ep0c) = (self.ctx(in_va, 0), self.ctx(in_va, 1), self.ctx(in_va, 2));
        xw32(icc + 4, 0b11); // add flags: slot context, endpoint 0
        xw32(slotc, (1 << 27) | (speed << 20)); // one context entry, speed
        xw32(slotc + 4, ((port as u32 + 1) << 16)); // root hub port number
        xw32(ep0c + 4, (3 << 1) | (4 << 3) | (mps0 << 16)); // CErr 3, type Control, max packet
        xw32(ep0c + 8, ep0.pa | 1); // TR dequeue pointer, dequeue cycle state 1
        xw32(ep0c + 16, 8); // average TRB length
        self.dev[port] = Some(XDev { slot, speed, ep0, eps: [None, None] });
        let Some((cc, _)) = self.command(k, in_pa, 0, (11 << 10) | (slot << 24)) else { return };
        if cc != 1 {
            println!("[xhci{}] Address Device failed, code {cc}", self.idx);
            self.dev[port] = None;
            return;
        }
        // 3. first 8 bytes of the device descriptor: the real max packet size of endpoint 0
        let Some(n) = self.control(k, port, [0x80, 6, 0, 1, 0, 0, 8, 0], 8) else { return };
        if n < 8 {
            return;
        }
        let mps = self.data(7) as u32;
        if speed == 1 && mps != mps0 {
            // full speed: tell the controller (Evaluate Context, endpoint 0 only)
            for o in (0..0x1000).step_by(4) {
                xw32(in_va + o, 0);
            }
            xw32(icc + 4, 0b10);
            xw32(ep0c + 4, (3 << 1) | (4 << 3) | (mps << 16));
            xw32(ep0c + 8, self.dev[port].as_ref().unwrap().ep0.pa | 1 | 0); // (the controller ignores this on Evaluate)
            xw32(ep0c + 16, 8);
            let _ = self.command(k, in_pa, 0, (13 << 10) | (slot << 24));
        }
        // 4. device descriptor, configuration descriptor
        if self.control(k, port, [0x80, 6, 0, 1, 0, 0, 18, 0], 18).is_none() {
            return;
        }
        let (vid, pid) = (self.data(8) as u16 | (self.data(9) as u16) << 8, self.data(10) as u16 | (self.data(11) as u16) << 8);
        println!("[xhci{}] device {vid:04x}:{pid:04x}, class {}, speed {}, max packet {mps}", self.idx, self.data(4), ["?", "full", "low", "high", "super"][speed.min(4) as usize]);
        if self.control(k, port, [0x80, 6, 0, 2, 0, 0, 9, 0], 9).is_none() {
            return;
        }
        let total = (self.data(2) as usize | (self.data(3) as usize) << 8).min(255);
        let cfg_value = self.data(5);
        let Some(got) = self.control(k, port, [0x80, 6, 0, 2, 0, 0, total as u8, 0], total) else { return };
        let mut found: [Option<(HidKind, u8, u32, u32, u32)>; 2] = [None; 2]; // kind, interface, endpoint, max packet, interval
        let (mut i, mut cur_iface, mut cur_kind) = (0usize, 0u8, None);
        while i + 2 <= got {
            let (len, ty) = (self.data(i) as usize, self.data(i + 1));
            if len < 2 || i + len > got {
                break;
            }
            if ty == 4 && len >= 9 {
                cur_iface = self.data(i + 2);
                cur_kind = match (self.data(i + 5), self.data(i + 6), self.data(i + 7)) {
                    (3, 1, 1) => Some(HidKind::Keyboard),
                    (3, 1, 2) => Some(HidKind::Mouse),
                    _ => None,
                };
            } else if ty == 5 && len >= 7 {
                let (addr_ep, attrs) = (self.data(i + 2), self.data(i + 3));
                if let (Some(kind), true) = (cur_kind, addr_ep & 0x80 != 0 && attrs & 3 == 3) {
                    if let Some(s) = found.iter_mut().find(|s| s.is_none()) {
                        *s = Some((kind, cur_iface, addr_ep as u32 & 0xf, (self.data(i + 4) as u32 | (self.data(i + 5) as u32) << 8) & 0x7ff, self.data(i + 6) as u32));
                        cur_kind = None;
                    }
                }
            }
            i += len;
        }
        if found.iter().all(|f| f.is_none()) {
            println!("[xhci{}] no HID boot keyboard or mouse interface on this device", self.idx);
            return;
        }
        // 5. configure the interrupt endpoints in the controller (Configure Endpoint), then in the device (Set Configuration)
        for o in (0..0x1000).step_by(4) {
            xw32(in_va + o, 0);
        }
        let mut add = 1u32; // the slot context
        let mut max_dci = 1u32;
        for (n, f) in found.iter().enumerate() {
            let Some((kind, _, ep, mp, interval)) = *f else { continue };
            let dci = ep * 2 + 1; // an IN endpoint
            let ring_idx = port * 2 + n;
            let ring = XRing::new(self.va(XD_INT_RING + ring_idx * 0x200), self.pa(XD_INT_RING + ring_idx * 0x200), X_INT_RING);
            // interval: an exponent of 125 us units; for low/full speed the descriptor gives milliseconds
            let exp = match speed {
                3 | 4 => interval.clamp(1, 16) - 1,
                _ => (32 - (interval.max(1) * 8).leading_zeros()).clamp(3, 10) - 1,
            };
            let epc = self.ctx(in_va, dci as usize + 1);
            xw32(epc, exp << 16);
            xw32(epc + 4, (3 << 1) | (7 << 3) | (mp.max(1) << 16)); // CErr 3, interrupt IN
            xw32(epc + 8, ring.pa | 1);
            xw32(epc + 16, 8 | (mp.max(1) << 16)); // average TRB length, max ESIT payload
            add |= 1 << dci;
            max_dci = max_dci.max(dci);
            let len = (mp as usize).clamp(3, 8);
            self.dev[port].as_mut().unwrap().eps[n] = Some(XEp { kind, dci, ring, len, last: [0; 8], held: 0, next_repeat: 0, buf_off: XD_REPORT + ring_idx * 256, reported: false });
        }
        xw32(icc + 4, add);
        xw32(slotc, (max_dci << 27) | (speed << 20));
        xw32(slotc + 4, (port as u32 + 1) << 16);
        let Some((cc, _)) = self.command(k, in_pa, 0, (12 << 10) | (slot << 24)) else { return };
        if cc != 1 {
            println!("[xhci{}] Configure Endpoint failed, code {cc}", self.idx);
            return;
        }
        if self.control(k, port, [0, 9, cfg_value, 0, 0, 0, 0, 0], 0).is_none() {
            return;
        }
        let mut n_eps = 0;
        for (n, f) in found.iter().enumerate() {
            let Some((kind, iface, ep, mp, interval)) = *f else { continue };
            let _ = self.control(k, port, [0x21, 0x0b, 0, 0, iface, 0, 0, 0], 0); // SET_PROTOCOL(boot)
            let _ = self.control(k, port, [0x21, 0x0a, 0, 0, iface, 0, 0, 0], 0); // SET_IDLE(0)
            println!("[xhci{}] {} on interface {iface}, endpoint {ep}, max packet {mp}, interval {interval}", self.idx, if kind == HidKind::Keyboard { "keyboard" } else { "mouse" });
            // 6. start polling: keep 16 interrupt transfers queued
            let dma_va = self.dma_va;
            let dma_pa = self.dma_pa;
            let (db, dev_slot) = (self.db, slot);
            let ep_ref = self.dev[port].as_mut().unwrap().eps[n].as_mut().unwrap();
            for _ in 0..16 {
                let e = ep_ref.ring.enq;
                let buf = dma_pa + (ep_ref.buf_off + e * 8) as u32;
                for o in 0..8 {
                    unsafe { write_volatile((dma_va + ep_ref.buf_off + e * 8 + o) as *mut u8, 0) };
                }
                ep_ref.ring.push(buf, 0, ep_ref.len as u32, (1 << 10) | (1 << 5) | (1 << 2));
            }
            xw32(db + 4 * dev_slot as usize, ep_ref.dci);
            n_eps += 1;
        }
        println!("[xhci{}] ready: {n_eps} HID endpoint(s) polling", self.idx);
    }

    fn remove(&mut self, k: &mut Kbd, port: usize) {
        println!("[xhci{}] port {} device removed", self.idx, port + 1);
        if let Some(d) = self.dev[port].take() {
            let _ = self.command(k, 0, 0, (10 << 10) | (d.slot << 24)); // Disable Slot
            xw32(self.va(XD_DCBAA) + 8 * d.slot as usize, 0);
        }
    }

    fn poll(&mut self, k: &mut Kbd) {
        self.drain(k);
        for port in 0..2 {
            let ps = xr32(self.portsc(port));
            // diagnostics: report every change of a root port's state (connect, link state, speed)
            if ps != self.last_ps[port] {
                println!("[xhci{}] port {} PORTSC {:#x} -> {ps:#x} (connected {}, enabled {}, pls {}, speed {})", self.idx, port + 1, self.last_ps[port], ps & 1, ps >> 1 & 1, ps >> 5 & 15, ps >> 10 & 15);
                self.last_ps[port] = ps;
            }
            if ps & (1 << 17) != 0 {
                xw32(self.portsc(port), (1 << 9) | (1 << 17)); // clear the connect-status change
                if self.dev[port].is_some() {
                    self.remove(k, port);
                }
                if ps & 1 != 0 {
                    self.enumerate(k, port);
                }
            }
            // auto-repeat for held keys
            if let Some(d) = self.dev[port].as_mut() {
                for ep in d.eps.iter_mut().flatten() {
                    if ep.kind == HidKind::Keyboard && ep.held != 0 && counter() >= ep.next_repeat {
                        k.key(ep.held, 2);
                        ep.next_repeat = counter() + REPEAT_INTERVAL;
                    }
                }
            }
        }
    }
}

// the HID report decoders share the OHCI ones' logic, working on an xHCI endpoint's state
fn xkeyboard(k: &mut Kbd, ep: &mut XEp, rep: [u8; 8]) {
    const MODS: [u16; 8] = [29, 42, 56, 125, 97, 54, 100, 126];
    let last = &mut ep.last;
    for b in 0..8 {
        let (was, is) = (last[0] >> b & 1, rep[0] >> b & 1);
        if was != is {
            k.key(MODS[b], is as u32);
        }
    }
    for &u in &last[2..8] {
        if u > 3 && !rep[2..8].contains(&u) {
            let code = usage_to_key(u);
            if code != 0 {
                k.key(code, 0);
                if ep.held == code {
                    ep.held = 0;
                }
            }
        }
    }
    for &u in &rep[2..8] {
        if u > 3 && !last[2..8].contains(&u) {
            let code = usage_to_key(u);
            if code != 0 {
                k.key(code, 1);
                if code != 58 {
                    ep.held = code;
                    ep.next_repeat = counter() + REPEAT_DELAY;
                }
            }
        }
    }
    *last = rep;
}

fn xmouse(k: &mut Kbd, ep: &mut XEp, rep: [u8; 8]) {
    mouse_report(k, &mut ep.last, rep);
}

fn xhci_init(idx: usize, mmio_slot: u64, dma_slot: u64) -> Option<Xhci> {
    let (regs_va, dma_va) = if idx == 0 { (0x8028_0000usize, 0x8029_0000usize) } else { (0x802A_0000, 0x802B_0000) };
    if mem_map(mmio_slot, regs_va, true) != 0 || mem_map(dma_slot, dma_va, true) != 0 {
        println!("[xhci{idx}] mapping failed");
        return None;
    }
    let (s, dma_pa, _, _) = cap_info(dma_slot);
    if s != 0 {
        println!("[xhci{idx}] cap_info failed");
        return None;
    }
    let (cap, dma) = (va(regs_va), va(dma_va));
    let (caplen, ver) = (xr32(cap) & 0xff, xr32(cap) >> 16);
    if ver < 0x100 || ver > 0x120 {
        println!("[xhci{idx}] unexpected xHCI version {ver:#x}");
        return None;
    }
    let hcc1 = xr32(cap + 0x10);
    let mut x = Xhci {
        idx,
        cap,
        op: cap + caplen as usize,
        rt: cap + (xr32(cap + 0x18) & !0x1f) as usize,
        db: cap + (xr32(cap + 0x14) & !3) as usize,
        dma_va: dma,
        dma_pa: dma_pa as u32,
        ctx_size: if hcc1 & 4 != 0 { 64 } else { 32 },
        cmd: XRing { va: 0, pa: 0, n: 2, enq: 0, cycle: 1 },
        ev_deq: 0,
        ev_cycle: 1,
        dev: [None, None],
        last_ps: [0; 2],
        cmd_wait: 0,
        cmd_done: None,
        ctrl_wait: 0,
        ctrl_done: None,
        ctrl_short: None,
    };
    if !x.start() {
        return None;
    }
    println!("[xhci{idx}] controller running (xHCI {ver:#x}, {}-byte contexts, root hub {} ports)", x.ctx_size, xr32(cap + 4) >> 24);
    Some(x)
}

pub fn kbd_driver() -> ! {
    println!("[kbd] driver starting (USB: OHCI host controllers, HID boot protocol)");
    let mut k = Kbd {
        dev: [None, None],
        shift: false,
        ctrl: false,
        alt: false,
        caps: false,
        out: [0; 64],
        head: 0,
        tail: 0,
        evs: [0; 64],
        ev_head: 0,
        ev_len: 0,
        px: 16384,
        py: 16384,
        moved: false,
        usb_pointer: true, // the console shows a pointer as soon as a mouse could be plugged in
    };
    let mut hosts = [usb_init_host(0, 1, 2), usb_init_host(1, 4, 5)];
    let mut xhosts = [xhci_init(0, 7, 8), xhci_init(1, 9, 10)];
    loop {
        let m = recv(0);
        for h in hosts.iter_mut().flatten() {
            h.poll(&mut k);
        }
        for h in xhosts.iter_mut().flatten() {
            h.poll(&mut k);
        }
        match m.w[0] {
            INPUT_HELLO => {
                reply(if m.w[1] == crate::proto::input::VERSION as u64 { [0, crate::proto::input::VERSION as u64, 0] } else { [crate::proto::HELLO_VERSION, crate::proto::input::VERSION as u64, 0] });
            }
            KBD_POLL => {
                reply(k.take());
            }
            INPUT_POLL => {
                reply(k.take_events());
            }
            _ => {
                reply([0, 0, 0]);
            }
        }
    }
}
