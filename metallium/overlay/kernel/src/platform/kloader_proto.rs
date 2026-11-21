// SPDX-License-Identifier: GPL-2.0-only
//! The development loader's serial protocol, version 2. Pure logic, no hardware: the kernel's `kloader.rs` feeds it bytes from the UART and `scripts/loadproto-test` compiles this
//! same file for the host and runs it against the real sender (`scripts/metallium-load.py`) over a link that loses, flips and duplicates bytes.
//!
//! Why: version 1 (a checksum at the very end, one acknowledgement per 512 bytes, a 1 second stall aborts everything) lost whole transfers to a single bad byte or hiccup of the USB-serial
//! adapter, and sent every byte of the 12 MiB disk image although most of it is zeros. Version 2 numbers and checksums every chunk, takes a stall as a pause, resends from the right
//! place on any error, and sends a run of zero chunks as one small frame.
//!
//! Host to board (all integers little endian; `crc` is CRC-32/ISO-HDLC, the zlib one, over the bytes after the sync byte up to the crc):
//!   `A5 'B' kind size:u32 total_crc:u32 crc:u32`   begin: `kind` 1 = a disk image, 2 = a kernel; `size` bytes follow in chunks of `CHUNK`; `total_crc` is the CRC-32 of all of them
//!   `A5 'F' seq:u16 len:u16 <len bytes> crc:u32`    data: chunk number `seq` (offset `seq * CHUNK`); `len` is `CHUNK` unless it is the last chunk
//!   `A5 'Z' seq:u16 count:u16 crc:u32`              `count` chunks starting at `seq` that are all zero (the last of them may be a short one: the bytes up to `size`)
//! Board to host, each reply `A6 type lo hi chk` (`chk` = type ^ lo ^ hi ^ 0x5A):
//!   `'A' next`  the begin was taken (next = 0) or every chunk before `next` is stored (a cumulative acknowledgement; sent for every good frame, also for a duplicate)
//!   `'N' next`  a frame was damaged or out of order: resend from chunk `next`
//!   `'X' 0`     the begin was refused (too big, or a kind the board does not take)
//!   `'E' ok`    all bytes arrived: `ok` = 1 if the total CRC matched (then, for a kernel, the board starts it)
//! The host sends a window of frames ahead (go-back-N) and, if nothing is acknowledged for a while, resends from the last acknowledged chunk.
#![allow(dead_code)]

pub const SYNC: u8 = 0xA5;
pub const REPLY_SYNC: u8 = 0xA6;
pub const CHUNK: usize = 1024;
pub const KIND_DISK: u8 = 1;
pub const KIND_KERNEL: u8 = 2;

/// CRC-32 (reflected, polynomial 0xEDB88320), one byte at a time: no table, so it costs no memory and still keeps far ahead of a 1.5 Mbaud line.
pub fn crc_update(mut crc: u32, byte: u8) -> u32 {
    crc ^= byte as u32;
    for _ in 0..8 {
        crc = if crc & 1 != 0 { crc >> 1 ^ 0xEDB8_8320 } else { crc >> 1 };
    }
    crc
}

pub fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |c, &b| crc_update(c, b))
}

/// What the receiver does with what it understood.
pub trait Sink {
    /// A transfer of `size` bytes of `kind` begins: false to refuse it.
    fn begin(&mut self, kind: u8, size: usize) -> bool;
    /// Store bytes at `offset` of the transfer's destination.
    fn data(&mut self, offset: usize, bytes: &[u8]);
    /// Store `len` zero bytes at `offset`.
    fn zero(&mut self, offset: usize, len: usize);
    /// Send bytes to the host.
    fn reply(&mut self, bytes: &[u8]);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    Nothing,
    /// A transfer was accepted (the listener may now wait longer for bytes).
    Began,
    /// A transfer is complete: its kind and whether its total CRC matched.
    Finished { kind: u8, ok: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Hunt,
    Type,
    Body,
}

pub struct Receiver {
    state: State,
    /// The frame being read: its type byte, then everything after it up to and including the crc.
    buf: [u8; CHUNK + 16],
    n: usize,
    need: usize,
    ty: u8,
    active: bool,
    kind: u8,
    size: usize,
    total_crc: u32,
    running: u32,
    next: usize,
    got: usize,
    /// How the last finished transfer ended, until the next begin: a host whose final `E` reply was lost asks again with a frame and gets it repeated.
    last_ok: Option<bool>,
}

fn reply(sink: &mut dyn Sink, ty: u8, v: u16) {
    let (lo, hi) = (v as u8, (v >> 8) as u8);
    sink.reply(&[REPLY_SYNC, ty, lo, hi, ty ^ lo ^ hi ^ 0x5A]);
}

impl Receiver {
    pub const fn new() -> Receiver {
        Receiver { state: State::Hunt, buf: [0; CHUNK + 16], n: 0, need: 0, ty: 0, active: false, kind: 0, size: 0, total_crc: 0, running: !0, next: 0, got: 0, last_ok: None }
    }

    /// Is a transfer in progress (a begin was taken and not all of it has arrived)?
    pub fn active(&self) -> bool {
        self.active
    }

    /// Is a transfer under way, or a frame half read? (The listener then keeps waiting, and does not mistake the bytes for another protocol's magic.)
    pub fn in_transfer(&self) -> bool {
        self.active || self.state != State::Hunt
    }

    /// The size of the current (or the last) transfer.
    pub fn size(&self) -> usize {
        self.size
    }

    /// Forget everything (the listener gave up on a stalled transfer).
    pub fn reset(&mut self) {
        *self = Receiver::new();
    }

    fn chunks(&self) -> usize {
        self.size.div_ceil(CHUNK)
    }

    pub fn feed(&mut self, b: u8, sink: &mut dyn Sink) -> Event {
        match self.state {
            State::Hunt => {
                if b == SYNC {
                    self.state = State::Type;
                }
                Event::Nothing
            }
            State::Type => {
                // the frame's type fixes how much follows; an unknown type is noise: look for the next sync byte
                self.ty = b;
                self.n = 0;
                match b {
                    b'B' => self.need = 1 + 4 + 4 + 4, // kind, size, total crc, crc
                    b'F' => self.need = 2 + 2, // seq, len; then the payload and the crc follow
                    b'Z' => self.need = 2 + 2 + 4,
                    _ => {
                        self.state = State::Hunt;
                        return Event::Nothing;
                    }
                }
                self.state = State::Body;
                Event::Nothing
            }
            State::Body => {
                self.buf[self.n] = b;
                self.n += 1;
                if self.ty == b'F' && self.n == 4 {
                    // the header of a data frame is complete: its length says how much more
                    let len = u16::from_le_bytes([self.buf[2], self.buf[3]]) as usize;
                    if len == 0 || len > CHUNK {
                        self.state = State::Hunt;
                        return self.nak(sink);
                    }
                    self.need = 4 + len + 4;
                }
                if self.n < self.need {
                    return Event::Nothing;
                }
                self.state = State::Hunt;
                self.frame(sink)
            }
        }
    }

    fn nak(&mut self, sink: &mut dyn Sink) -> Event {
        if self.active {
            reply(sink, b'N', self.next as u16);
        }
        Event::Nothing
    }

    fn crc_ok(&self) -> bool {
        // the crc covers the type byte and the body before the crc
        let body = &self.buf[..self.n - 4];
        let want = u32::from_le_bytes([self.buf[self.n - 4], self.buf[self.n - 3], self.buf[self.n - 2], self.buf[self.n - 1]]);
        !body.iter().fold(crc_update(!0, self.ty), |c, &b| crc_update(c, b)) == want
    }

    fn frame(&mut self, sink: &mut dyn Sink) -> Event {
        if !self.crc_ok() {
            return self.nak(sink);
        }
        match self.ty {
            b'B' => {
                let (kind, size) = (self.buf[0], u32::from_le_bytes([self.buf[1], self.buf[2], self.buf[3], self.buf[4]]) as usize);
                let total = u32::from_le_bytes([self.buf[5], self.buf[6], self.buf[7], self.buf[8]]);
                if self.active && kind == self.kind && size == self.size && total == self.total_crc {
                    reply(sink, b'A', self.next as u16); // (the host repeated its begin: say where we are)
                    return Event::Nothing;
                }
                if size == 0 || size.div_ceil(CHUNK) > u16::MAX as usize || !sink.begin(kind, size) {
                    reply(sink, b'X', 0);
                    return Event::Nothing;
                }
                (self.active, self.kind, self.size, self.total_crc, self.running, self.next, self.got, self.last_ok) = (true, kind, size, total, !0, 0, 0, None);
                reply(sink, b'A', 0);
                Event::Began
            }
            b'F' | b'Z' if !self.active => {
                if let Some(ok) = self.last_ok {
                    reply(sink, b'E', ok as u16);
                }
                Event::Nothing
            }
            b'F' => {
                let seq = u16::from_le_bytes([self.buf[0], self.buf[1]]) as usize;
                let len = u16::from_le_bytes([self.buf[2], self.buf[3]]) as usize;
                if seq < self.next {
                    reply(sink, b'A', self.next as u16); // a duplicate of what is stored
                    return Event::Nothing;
                }
                let offset = seq * CHUNK;
                if seq > self.next || offset + len > self.size || (len != CHUNK && offset + len != self.size) {
                    return self.nak(sink);
                }
                let data = &self.buf[4..4 + len];
                sink.data(offset, data);
                self.running = data.iter().fold(self.running, |c, &b| crc_update(c, b));
                self.next += 1;
                self.got += len;
                self.advance(sink)
            }
            _ => {
                // a run of zero chunks
                let seq = u16::from_le_bytes([self.buf[0], self.buf[1]]) as usize;
                let count = u16::from_le_bytes([self.buf[2], self.buf[3]]) as usize;
                if seq < self.next {
                    reply(sink, b'A', self.next as u16);
                    return Event::Nothing;
                }
                let end = ((seq + count) * CHUNK).min(self.size);
                if seq != self.next || count == 0 || seq * CHUNK >= self.size || seq + count > self.chunks() {
                    return self.nak(sink);
                }
                let len = end - seq * CHUNK;
                sink.zero(seq * CHUNK, len);
                for _ in 0..len {
                    self.running = crc_update(self.running, 0);
                }
                self.next += count;
                self.got += len;
                self.advance(sink)
            }
        }
    }

    /// A frame was stored: acknowledge it, and finish if that was the last of the bytes.
    fn advance(&mut self, sink: &mut dyn Sink) -> Event {
        if self.got < self.size {
            reply(sink, b'A', self.next as u16);
            return Event::Nothing;
        }
        let ok = !self.running == self.total_crc;
        reply(sink, b'E', ok as u16);
        let kind = self.kind;
        self.active = false;
        self.last_ok = Some(ok);
        Event::Finished { kind, ok }
    }
}
