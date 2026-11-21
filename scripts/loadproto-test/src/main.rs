// SPDX-License-Identifier: GPL-2.0-only
//! Reads the bytes a sender would put on the serial line from stdin, feeds them to the receiver the kernel uses, writes its replies to stdout, and when a transfer finishes writes what
//! arrived to the file named by argv[1] (and `finished <kind> <ok>` to stderr).
#[path = "../../../metallium/overlay/kernel/src/platform/kloader_proto.rs"]
mod proto;

use proto::*;
use std::io::{Read, Write};

struct Mem {
    buf: Vec<u8>,
    out: std::io::Stdout,
}

impl Sink for Mem {
    fn begin(&mut self, kind: u8, size: usize) -> bool {
        if !(kind == KIND_DISK || kind == KIND_KERNEL) || size > 32 << 20 {
            return false;
        }
        self.buf = vec![0xEE; size]; // (not zero: a zero run that is not written would show)
        true
    }
    fn data(&mut self, offset: usize, bytes: &[u8]) {
        self.buf[offset..offset + bytes.len()].copy_from_slice(bytes);
    }
    fn zero(&mut self, offset: usize, len: usize) {
        self.buf[offset..offset + len].fill(0);
    }
    fn reply(&mut self, bytes: &[u8]) {
        self.out.write_all(bytes).unwrap();
        self.out.flush().unwrap();
    }
}

fn main() {
    let path = std::env::args().nth(1).expect("output file");
    let mut mem = Mem { buf: Vec::new(), out: std::io::stdout() };
    let mut rx = Receiver::new();
    let mut input = std::io::stdin().lock();
    let mut b = [0u8; 4096];
    loop {
        let n = input.read(&mut b).unwrap();
        if n == 0 {
            return;
        }
        for &x in &b[..n] {
            if let Event::Finished { kind, ok } = rx.feed(x, &mut mem) {
                std::fs::write(&path, &mem.buf).unwrap();
                eprintln!("finished {kind} {}", ok as u8);
            }
        }
    }
}
