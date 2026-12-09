#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Catch the U-Boot prompt on the debug UART (resetting the board and retrying until it works: autoboot has no delay), then
run the commands given on the command line and print what U-Boot says. Resets a running Metallium kernel with Ctrl-R x3.

  uboot-shell.py "mmc list" "mmc dev 0" "mmc info"
"""
import os, select, subprocess, sys, time

def main():
    cmds = sys.argv[1:]
    dev = '/dev/ttyUSB0'
    subprocess.run(['stty', '-F', dev, '1500000', 'raw', '-echo', '-hupcl'], check=True)
    fd = os.open(dev, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    buf = bytearray()
    def pump(t, echo=False):
        end = time.time() + t
        while time.time() < end:
            r, _, _ = select.select([fd], [], [], 0.02)
            if r:
                try: d = os.read(fd, 4096)
                except BlockingIOError: continue
                buf.extend(d)
                if echo: sys.stdout.buffer.write(d.replace(b'\r', b'').replace(b'\x00', b'')); sys.stdout.flush()
    def prompt_seen(): return b'=> ' in bytes(buf[-40:]).replace(b'\x03', b'')
    for attempt in range(12):
        buf.clear()
        os.write(fd, b'\x12\x12\x12'); pump(0.3)          # a running Metallium kernel resets
        t0 = time.time(); got = False
        while time.time() - t0 < 40 and not got:           # spam Ctrl-C through the boot
            os.write(fd, b'\x03'); pump(0.05)
            if prompt_seen(): got = True
            if b'Starting kernel' in buf: break              # missed it: the kernel is booting, retry
        if got: break
        print(f'[uboot-shell] attempt {attempt + 1}: missed the prompt, retrying', file=sys.stderr)
        # wait for a running kernel, then the next loop's Ctrl-R resets it
        pump(25)
    else:
        print('[uboot-shell] could not get a prompt', file=sys.stderr); sys.exit(2)
    pump(1.0)
    for c in cmds:
        buf.clear()
        for ch in (c + '\n').encode():
            os.write(fd, bytes([ch])); pump(0.02)
        end = time.time() + 120
        quiet = time.time()
        n = 0
        while time.time() < end:
            pump(0.3)
            if len(buf) != n: n = len(buf); quiet = time.time()
            if time.time() - quiet > 1.5 and prompt_seen(): break
        print(f'=> {c}')
        print(bytes(buf).replace(b'\r', b'').replace(b'\x00', b'').decode(errors='replace').replace(c + '\n', '', 1).rstrip())

if __name__ == '__main__':
    main()
