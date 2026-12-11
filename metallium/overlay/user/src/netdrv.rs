// SPDX-License-Identifier: GPL-2.0-only
//! Network driver (role 18) for the RK3566's GMAC1: a DesignWare Ethernet QoS MAC with a Realtek RTL8211F PHY on its MDIO bus
//! (address 1), RGMII. It keeps the interface of the virtio driver it replaces: it only moves frames between the MAC's
//! descriptor rings and the rings `netd` shares with it (see `netring`), one RX slot per RX descriptor, frames at offset
//! `HDR` of a 2 KiB slot. The kernel hands over the registers, the descriptor memory (uncached), the packet buffers and the
//! clock controller page (for the RGMII speed divider). U-Boot leaves the pins, clocks, GRF and the PHY configured; the MAC
//! and DMA setup follows U-Boot's dwc_eth_qos.c (eqos_start), the PHY status uses the RTL8211F's PHYSR (page 0xa43, reg 0x1a).
use crate::dring::{self, status, Entry, Next, Push, Server};
use crate::netring::*;
use crate::*;
use core::ptr::{read_volatile, write_volatile};

const MMIO_VA: usize = 0x8020_0000;
const DESC_VA: usize = 0x8021_0000;
const CRU_VA: usize = 0x8023_0000;
const RING_VA: usize = 0x8024_0000;
const BUFS_VA: usize = 0x8030_0000;
pub const NET_EVENT: u64 = 0x100;

const PHY: u32 = 1;
const MAC_ADDR: [u8; 6] = [0x02, 0x4d, 0x65, 0x74, 0x61, 0x6c]; // locally administered: "Metal"

// MAC
const MAC_CONFIG: usize = 0x000;
const MAC_FILTER: usize = 0x008;
const MAC_RXQ_CTRL0: usize = 0x0a0;
const MAC_RXQ_CTRL1: usize = 0x0a4;
const MAC_HW_FEATURE1: usize = 0x120;
const MAC_MDIO_ADDR: usize = 0x200;
const MAC_MDIO_DATA: usize = 0x204;
const MAC_ADDR_HI: usize = 0x300;
const MAC_ADDR_LO: usize = 0x304;
// MTL
const MTL_TXQ0_OP: usize = 0xd00;
const MTL_TXQ0_QW: usize = 0xd18;
const MTL_RXQ0_OP: usize = 0xd30;
// DMA
const DMA_MODE: usize = 0x1000;
const DMA_SYSBUS: usize = 0x1004;
const DMA_CH_CTRL: usize = 0x1100;
const DMA_TX_CTRL: usize = 0x1104;
const DMA_RX_CTRL: usize = 0x1108;
const DMA_TXD_HI: usize = 0x1110;
const DMA_TXD_LO: usize = 0x1114;
const DMA_RXD_HI: usize = 0x1118;
const DMA_RXD_LO: usize = 0x111c;
const DMA_TX_TAIL: usize = 0x1120;
const DMA_RX_TAIL: usize = 0x1128;
const DMA_TX_LEN: usize = 0x112c;
const DMA_RX_LEN: usize = 0x1130;
const DMA_INT_EN: usize = 0x1134;
const DMA_STATUS: usize = 0x1160;

const NRXD: usize = NRX; // RX descriptor i <-> RX slot i
const NTXD: usize = 64;
const TX_DESC: usize = 0;
const RX_DESC: usize = 0x1000;
const RBUF: u32 = 1536; // receive buffer size per descriptor (a multiple of the bus width)

const OWN: u32 = 1 << 31;
const IOC: u32 = 1 << 30;
const FD: u32 = 1 << 29;
const LD: u32 = 1 << 28;
const BUF1V: u32 = 1 << 24;
const ES: u32 = 1 << 15;

struct Gmac {
    regs: usize,
    desc: usize,
    desc_pa: u32,
    bufs: usize,
    bufs_pa: u32,
    cru: usize,
    up: bool,
    speed: u32,
    rx_next: usize,
    rx_arm: usize,
    held: [bool; NRXD],
    tx_head: usize,
    tx_tail: usize,
    tx_slot: [u16; NTXD],
    link_checked: u64,
    srv: Server,
    /// Transmit slots netd gave and the MAC has not finished with (`tx_inflight` counts them): the completion ring always keeps room for these.
    tx_busy: [bool; NTX],
    tx_inflight: usize,
    /// Counters for the status line: frames taken from netd, sent by the MAC, received.
    n_tx: u32,
    n_sent: u32,
    n_rx: u32,
}

impl Gmac {
    fn r(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.regs + off) as *const u32) }
    }
    fn w(&self, off: usize, v: u32) {
        unsafe { write_volatile((self.regs + off) as *mut u32, v) }
    }

    fn mdio_wait(&self) -> bool {
        for _ in 0..20_000 {
            if self.r(MAC_MDIO_ADDR) & 1 == 0 {
                return true;
            }
        }
        false
    }
    fn mdio_read(&self, reg: u32) -> Option<u16> {
        if !self.mdio_wait() {
            return None;
        }
        // MDC clock range 4, operation "read" (3), busy
        self.w(MAC_MDIO_ADDR, PHY << 21 | reg << 16 | 4 << 8 | 3 << 2 | 1);
        self.mdio_wait().then(|| self.r(MAC_MDIO_DATA) as u16)
    }
    fn mdio_write(&self, reg: u32, v: u16) {
        if self.mdio_wait() {
            self.w(MAC_MDIO_DATA, v as u32);
            self.w(MAC_MDIO_ADDR, PHY << 21 | reg << 16 | 4 << 8 | 1 << 2 | 1); // operation "write" (1)
            self.mdio_wait();
        }
    }

    /// (speed in Mbit/s, full duplex) if the PHY has a link.
    fn link(&self) -> Option<(u32, bool)> {
        let _ = self.mdio_read(1); // BMSR's link bit is latched low: read twice
        let bmsr = self.mdio_read(1)?;
        if bmsr & 4 == 0 {
            return None;
        }
        self.mdio_write(31, 0xa43); // RTL8211F: page 0xa43, PHYSR in register 0x1a
        let s = self.mdio_read(26);
        self.mdio_write(31, 0);
        let s = s?;
        if s & 4 == 0 {
            return None;
        }
        Some((match (s >> 4) & 3 { 0 => 10, 1 => 100, _ => 1000 }, s & 8 != 0))
    }

    fn desc_w(&self, off: usize, i: usize, w: [u32; 4]) {
        let a = self.desc + off + 16 * i;
        unsafe {
            write_volatile(a as *mut u32, w[0]);
            write_volatile((a + 4) as *mut u32, w[1]);
            write_volatile((a + 8) as *mut u32, w[2]);
            write_volatile((a + 12) as *mut u32, w[3]); // (the OWN bit lives here: written last)
        }
    }
    fn des(&self, off: usize, i: usize, n: usize) -> u32 {
        unsafe { read_volatile((self.desc + off + 16 * i + 4 * n) as *const u32) }
    }
    fn desc_pa(&self, off: usize, i: usize) -> u32 {
        self.desc_pa + (off + 16 * i) as u32
    }
    fn rx_buf(&self, slot: usize) -> (usize, u32) {
        (self.bufs + slot * SLOT + HDR, self.bufs_pa + (slot * SLOT + HDR) as u32)
    }

    /// Give RX descriptor `i` to the DMA (empty buffer in slot i).
    fn arm(&self, i: usize) {
        let (va, pa) = self.rx_buf(i);
        crate::dma::flush(va, RBUF as usize); // nothing dirty may be written back over what the DMA will deliver
        self.desc_w(RX_DESC, i, [pa, 0, 0, OWN | IOC | BUF1V]);
    }

    fn arm_free(&mut self) {
        // arm descriptors in ring order while their slots are not held by netd; one descriptor stays unarmed (tail semantics)
        let mut moved = false;
        while (self.rx_arm + 1) % NRXD != self.rx_next && !self.held[self.rx_arm] {
            self.arm(self.rx_arm);
            self.rx_arm = (self.rx_arm + 1) % NRXD;
            moved = true;
        }
        if moved {
            self.w(DMA_RX_TAIL, self.desc_pa(RX_DESC, self.rx_arm));
        }
    }

    /// The completion of transmit slot `slot` (the room for it was kept: see `tx_inflight`).
    fn finish_tx(&mut self, slot: usize) {
        if slot < NTX && self.tx_busy[slot] {
            self.tx_busy[slot] = false;
            self.tx_inflight -= 1;
            let e = Entry { cookie: slot as u64, offset: ((NRX + slot) * SLOT) as u32, op: OP_TX, status: status::OK, ..Entry::default() };
            let _ = self.srv.cq.push_quiet(&e);
        }
    }

    /// Answer a request with an error, if the completion ring has room beyond what the transmits in flight need (else it is dropped).
    fn refuse(&mut self, e: &Entry, st: u16) {
        if self.srv.cq.space().is_some_and(|s| s > self.tx_inflight) {
            let _ = self.srv.cq.push_quiet(&e.done(st, 0));
        }
    }

    fn stop(&mut self) {
        self.w(DMA_INT_EN, 0);
        self.w(MAC_CONFIG, self.r(MAC_CONFIG) & !3); // TE, RE off
        self.w(DMA_TX_CTRL, self.r(DMA_TX_CTRL) & !1); // ST off
        self.w(DMA_RX_CTRL, self.r(DMA_RX_CTRL) & !1); // SR off
        self.up = false;
    }

    /// Start the MAC and DMA for a link of `speed` Mbit/s (eqos_start in U-Boot's dwc_eth_qos.c).
    fn bring_up(&mut self, speed: u32, full: bool) -> bool {
        // the RGMII clock divider follows the speed: 125 MHz / 25 MHz (÷5) / 2.5 MHz (÷50): CLKSEL_CON(33) bits 5:4 = 0 / 2 / 1
        let sel = match speed { 1000 => 0u32, 100 => 2, _ => 1 };
        unsafe { write_volatile((self.cru + 0x184) as *mut u32, 0x30 << 16 | sel << 4) };
        // soft reset of the DMA (needs the PHY's RX clock, which a link provides)
        self.w(DMA_MODE, 1);
        let mut done = false;
        for _ in 0..200 {
            if self.r(DMA_MODE) & 1 == 0 {
                done = true;
                break;
            }
            sleep_us(500);
        }
        if !done {
            println!("[net] DMA reset did not finish");
            return false;
        }
        let hf1 = self.r(MAC_HW_FEATURE1);
        let (tx_fifo, rx_fifo) = (128u32 << ((hf1 >> 6) & 0x1f), 128u32 << (hf1 & 0x1f));
        let (tqs, rqs) = (tx_fifo / 256 - 1, rx_fifo / 256 - 1);
        // MTL: store-and-forward both ways, queue sizes from the hardware features, one queue each
        self.w(MTL_TXQ0_OP, 1 << 1 | 2 << 2 | tqs << 16);
        self.w(MTL_TXQ0_QW, 0x10);
        self.w(MTL_RXQ0_OP, 1 << 5 | rqs << 20);
        // MAC: RX queue enabled (DCB), multicast/broadcast queue, promiscuous receive, link speed and duplex
        self.w(MAC_RXQ_CTRL0, 2);
        self.w(MAC_RXQ_CTRL1, self.r(MAC_RXQ_CTRL1) | 1 << 20);
        self.w(MAC_FILTER, 1);
        let mut cfg = 1 << 21 | 1 << 20; // CST, ACS: strip the CRC and padding
        if speed != 1000 {
            cfg |= 1 << 15; // PS: port select (MII)
        }
        if speed == 100 {
            cfg |= 1 << 14; // FES
        }
        if full {
            cfg |= 1 << 13; // DM
        }
        self.w(MAC_CONFIG, cfg);
        self.w(MAC_ADDR_HI, (MAC_ADDR[5] as u32) << 8 | MAC_ADDR[4] as u32);
        self.w(MAC_ADDR_LO, (MAC_ADDR[3] as u32) << 24 | (MAC_ADDR[2] as u32) << 16 | (MAC_ADDR[1] as u32) << 8 | MAC_ADDR[0] as u32);
        // DMA
        self.w(DMA_TX_CTRL, 1 << 4); // OSP
        self.w(DMA_RX_CTRL, RBUF << 1);
        self.w(DMA_CH_CTRL, 1 << 16); // PBLx8
        self.w(DMA_TX_CTRL, self.r(DMA_TX_CTRL) | (tqs + 1).min(32) << 16);
        self.w(DMA_RX_CTRL, self.r(DMA_RX_CTRL) | 8 << 16);
        self.w(DMA_SYSBUS, 2 << 16 | 1 << 11 | 1 << 3 | 1 << 2 | 1 << 1);
        // descriptors
        for i in 0..NTXD {
            self.desc_w(TX_DESC, i, [0; 4]);
        }
        self.tx_head = 0;
        self.tx_tail = 0;
        for i in 0..NRXD {
            self.desc_w(RX_DESC, i, [0; 4]);
        }
        self.rx_next = 0;
        self.rx_arm = 0;
        self.w(DMA_TXD_HI, 0);
        self.w(DMA_TXD_LO, self.desc_pa(TX_DESC, 0));
        self.w(DMA_TX_LEN, NTXD as u32 - 1);
        self.w(DMA_RXD_HI, 0);
        self.w(DMA_RXD_LO, self.desc_pa(RX_DESC, 0));
        self.w(DMA_RX_LEN, NRXD as u32 - 1);
        self.w(DMA_TX_TAIL, self.desc_pa(TX_DESC, 0));
        self.arm_free();
        self.w(DMA_STATUS, 0xffff_ffff);
        self.w(DMA_INT_EN, 1 << 15 | 1 << 6 | 1); // normal summary, receive, transmit
        self.w(DMA_TX_CTRL, self.r(DMA_TX_CTRL) | 1); // ST
        self.w(DMA_RX_CTRL, self.r(DMA_RX_CTRL) | 1); // SR
        self.w(MAC_CONFIG, self.r(MAC_CONFIG) | 3); // TE | RE
        self.up = true;
        self.speed = speed;
        true
    }
}

fn init() -> Result<Gmac, &'static str> {
    if mem_map(1, MMIO_VA, true) != 0 || mem_map(2, DESC_VA, true) != 0 || mem_map(5, RING_VA, true) != 0 || mem_map(7, CRU_VA, true) != 0 {
        return Err("mapping failed");
    }
    if mem_map(4, BUFS_VA, true) != 0 {
        return Err("mapping the buffers failed");
    }
    let (s2, desc_pa, _, _) = cap_info(2);
    let (s4, bufs_pa, _, _) = cap_info(4);
    if s2 != 0 || s4 != 0 {
        return Err("cap_info failed");
    }
    let ring = va(RING_VA);
    // SAFETY: RING_VA is the page mapped (checked) from capability 5, 4096 bytes and page aligned; the rings are made afresh (a crashed predecessor's are gone) before netd is told the driver is up.
    unsafe { dring::init(ring as *mut u8, NET_CLASS) };
    // SAFETY: the same page, just initialised for this class.
    let srv = unsafe { Server::open(ring as *mut u8, NET_CLASS, 0) }.map_err(|_| "the ring page is not ours")?;
    // SAFETY: INFO..PROTO are inside the page (checked by the net-ring crate's tests) and after the part `dring::init` clears; netd waits for READY, which is written last, behind the fence.
    unsafe {
        let m = (ring + INFO) as *mut u8;
        for i in 0..6 {
            write_volatile(m.add(i), MAC_ADDR[i]);
        }
        let epoch = read_volatile((ring + EPOCH) as *const u32);
        write_volatile((ring + EPOCH) as *mut u32, epoch.wrapping_add(1));
        write_volatile((ring + PROTO) as *mut u32, PROTO_VERSION);
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        write_volatile((ring + READY) as *mut u32, 1);
    }
    for o in (0..8192).step_by(4) {
        unsafe { write_volatile((va(DESC_VA) + o) as *mut u32, 0) };
    }
    Ok(Gmac {
        regs: va(MMIO_VA),
        desc: va(DESC_VA),
        desc_pa: desc_pa as u32,
        bufs: va(BUFS_VA),
        bufs_pa: bufs_pa as u32,
        cru: va(CRU_VA),
        up: false,
        speed: 0,
        rx_next: 0,
        rx_arm: 0,
        held: [false; NRXD],
        tx_head: 0,
        tx_tail: 0,
        tx_slot: [0; NTXD],
        link_checked: 0,
        srv,
        tx_busy: [false; NTX],
        tx_inflight: 0,
        n_tx: 0,
        n_sent: 0,
        n_rx: 0,
    })
}

pub fn net_driver() -> ! {
    println!("[net] driver starting (GMAC1 + RTL8211F)");
    let mut g = match init() {
        Ok(g) => g,
        Err(e) => {
            println!("[net] init failed: {e}");
            exit(1)
        }
    };
    let id = (g.mdio_read(2), g.mdio_read(3));
    println!("[net] PHY id {:04x?}:{:04x?}, MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, {NRX} receive and {NTX} transmit buffers", id.0.unwrap_or(0), id.1.unwrap_or(0), MAC_ADDR[0], MAC_ADDR[1], MAC_ADDR[2], MAC_ADDR[3], MAC_ADDR[4], MAC_ADDR[5]);
    let mut last_event = 0u64;
    let mut last_state: Option<(u32, bool)> = None;
    loop {
        let poll = unsafe { read_volatile((va(RING_VA) + POLL) as *const u32) }.clamp(1, 100) as u64;
        // wake for an interrupt, a kick from netd, or after a while; with no link just look again soon
        let r = irq_wait_timeout(6, if g.up { poll.min(5) } else { 10 });
        if r == 0 {
            g.w(DMA_STATUS, 1 << 15 | 1 << 6 | 1 << 0 | 1 << 14); // acknowledge normal summary, receive, transmit (and receive-buffer-unavailable)
        }
        // link management: every 50 ms
        let t = ticks();
        if t.wrapping_sub(g.link_checked) >= 5 {
            g.link_checked = t;
            let now = g.link();
            if now != last_state {
                match now {
                    Some((s, f)) => {
                        println!("[net] link up: {s} Mbit/s, {} duplex", if f { "full" } else { "half" });
                        if g.up {
                            g.stop();
                            // (the new link starts the descriptor rings afresh: what was queued on the old one will never go)
                            while g.tx_head != g.tx_tail {
                                g.finish_tx(g.tx_slot[g.tx_head] as usize);
                                g.tx_head = (g.tx_head + 1) % NTXD;
                            }
                        }
                        let ok = g.bring_up(s, f);
                        println!("[net] MAC {}", if ok { "running" } else { "FAILED to start" });
                    }
                    None => {
                        println!("[net] link down");
                        g.stop();
                        // frames queued for sending will never go: report them done
                        while g.tx_head != g.tx_tail {
                            g.finish_tx(g.tx_slot[g.tx_head] as usize);
                            g.tx_head = (g.tx_head + 1) % NTXD;
                        }
                    }
                }
                last_state = now;
            }
        }
        let mut news = false;
        if g.up {
            // frames the MAC received go to netd as `OP_RX` while the completion ring has room beyond what the transmits in flight will need
            while g.rx_next != g.rx_arm {
                let i = g.rx_next;
                let d3 = g.des(RX_DESC, i, 3);
                if d3 & OWN != 0 {
                    break;
                }
                let len = (d3 & 0x7fff) as usize;
                let good = d3 & ES == 0 && d3 & (FD | LD) == (FD | LD) && len > 0 && len <= RBUF as usize;
                g.rx_next = (g.rx_next + 1) % NRXD;
                if good {
                    let (bva, _) = g.rx_buf(i);
                    crate::dma::flush(bva, len); // drop any stale lines: the DMA wrote memory
                    let room = g.srv.cq.space().is_some_and(|s| s > g.tx_inflight);
                    let e = Entry { cookie: i as u64, offset: (i * SLOT) as u32, len: (len + HDR) as u32, op: OP_RX, status: status::OK, ..Entry::default() };
                    if room && matches!(g.srv.cq.push_quiet(&e), Push::Done { .. }) {
                        g.n_rx += 1;
                        g.held[i] = true;
                        news = true;
                    } // else netd is behind: the frame is dropped and the slot goes back to the MAC
                }
            }
            // frames the MAC has sent: the completions of netd's `OP_TX`
            while g.tx_head != g.tx_tail && g.des(TX_DESC, g.tx_head, 3) & OWN == 0 {
                g.finish_tx(g.tx_slot[g.tx_head] as usize);
                g.n_sent += 1;
                news = true;
                g.tx_head = (g.tx_head + 1) % NTXD;
            }
            // what netd asks: receive slots it has finished with, frames to send
            let mut sent = false;
            for _ in 0..dring::ENTRIES {
                let Next::Request(t) = g.srv.take() else { break };
                let e = t.entry;
                match e.op {
                    OP_RX_RELEASE => {
                        let slot = e.cookie as usize;
                        if slot < NRXD && g.held[slot] {
                            g.held[slot] = false;
                        }
                    }
                    OP_TX => {
                        let (slot, len) = (tx_slot(e.offset), e.len as usize);
                        let ok = slot.is_some_and(|s| !g.tx_busy[s]) && len > 0 && len + HDR <= SLOT && e.span(BUF_BYTES as u32).is_some() && (g.tx_tail + 1) % NTXD != g.tx_head;
                        let Some(slot) = slot.filter(|_| ok) else {
                            g.refuse(&e, status::BAD_RANGE);
                            news = true;
                            continue;
                        };
                        let off = (NRX + slot) * SLOT + HDR;
                        crate::dma::clean(g.bufs + off, len); // the MAC reads memory, not the caches
                        let t = g.tx_tail;
                        g.tx_slot[t] = slot as u16;
                        g.tx_busy[slot] = true;
                        g.tx_inflight += 1;
                        g.n_tx += 1;
                        g.desc_w(TX_DESC, t, [g.bufs_pa + off as u32, 0, len as u32 | IOC, OWN | FD | LD | len as u32]);
                        g.tx_tail = (t + 1) % NTXD;
                        sent = true;
                    }
                    _ => {
                        g.refuse(&e, status::BAD_OP);
                        news = true;
                    }
                }
            }
            g.arm_free();
            if sent {
                g.w(DMA_TX_TAIL, g.desc_pa(TX_DESC, g.tx_tail));
            }
        } else {
            // no link: frames netd queues are dropped (and reported done), received slots are returned
            for _ in 0..dring::ENTRIES {
                let Next::Request(t) = g.srv.take() else { break };
                let e = t.entry;
                match e.op {
                    OP_RX_RELEASE => {
                        let slot = e.cookie as usize;
                        if slot < NRXD {
                            g.held[slot] = false;
                        }
                    }
                    OP_TX => {
                        g.refuse(&e, status::IO);
                        news = true;
                    }
                    _ => {
                        g.refuse(&e, status::BAD_OP);
                        news = true;
                    }
                }
            }
        }
        if now_status(&mut g) {
            println!("[net] status: link {}, taken from netd {}, sent by the MAC {}, received {}; DMA status {:#x}, TX tail {} head {}", g.up, g.n_tx, g.n_sent, g.n_rx, g.r(DMA_STATUS), g.tx_tail, g.tx_head);
            // (the MAC's own view: the transmit queue's debug word, the MAC debug word, and the statistics counters: frames sent, underflows, frames received, CRC errors)
            println!("[net] MAC: MTL_TXQ0_DEBUG {:#x} MAC_DEBUG {:#x} tx frames {} underflow {} rx frames {} crc errors {} MAC_CONFIG {:#x} DMA_TX_CTRL {:#x}", g.r(0xd08), g.r(0x114), g.r(0x718), g.r(0x748), g.r(0x780), g.r(0x794), g.r(MAC_CONFIG), g.r(DMA_TX_CTRL));
        }
        let now = ticks();
        if news || now != last_event {
            last_event = now;
            let _ = send(0, [NET_EVENT, g.srv.cq.space().map_or(0, |s| (dring::ENTRIES - s) as u64), 0]);
        }
    }
}

/// True about every 5 seconds (500 ticks), while something is going on: a status line for the serial console.
fn now_status(g: &mut Gmac) -> bool {
    static LAST: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    let t = ticks();
    if t.wrapping_sub(LAST.load(core::sync::atomic::Ordering::Relaxed)) >= 500 {
        LAST.store(t, core::sync::atomic::Ordering::Relaxed);
        return g.n_tx + g.n_rx != 0 || g.up;
    }
    false
}
