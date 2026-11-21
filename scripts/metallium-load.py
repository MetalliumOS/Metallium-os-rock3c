#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Send a kernel Image to the ROCK 3C chain loader over the debug UART, then show what the kernel prints.

  metallium-load.py metallium/out/metal.img                 wait for 'LOADER READY' (power-cycle the board), send, watch
  metallium-load.py --reset metallium/out/metal.img         first reset a running board (Ctrl-R x3 to the kernel, 'MRST'
                                                    to the loader), wait for the boot chain, send, watch
Output is also appended to --log. Protocol: see loader/loader.S.
"""
import argparse, os, select, struct, subprocess, sys, time

CHUNK = 512

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('image')
    ap.add_argument('--disk', default=None, help='a disk image (the initrd) to send first; the new kernel uses it instead of the card\'s')
    ap.add_argument('--bootstrap', action='store_true', help='the running loader is too old to take a disk: send the kernel once without it, then again with it to the new kernel\'s own loader')
    ap.add_argument('--dev', default='/dev/ttyUSB0')
    ap.add_argument('--reset', action='store_true', help='reset a running board first')
    ap.add_argument('--wait', type=int, default=120, help='seconds to wait for the loader (default 120)')
    ap.add_argument('--watch', type=int, default=30, help='seconds of kernel output to show after loading')
    ap.add_argument('--log', default=None)
    a = ap.parse_args()

    subprocess.run(['stty', '-F', a.dev, '1500000', 'raw', '-echo', '-hupcl'], check=True)
    fd = os.open(a.dev, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    log = open(a.log, 'ab') if a.log else None
    buf = bytearray()

    def pump(t):
        end = time.time() + t
        while time.time() < end:
            r, _, _ = select.select([fd], [], [], 0.05)
            if r:
                try: d = os.read(fd, 4096)
                except BlockingIOError: continue
                buf.extend(d)
                txt = d.replace(b'\r', b'').replace(b'\x00', b'')
                sys.stdout.buffer.write(txt); sys.stdout.flush()
                if log: log.write(txt); log.flush()

    def read_exact(n, timeout):
        """n raw bytes (no echo to the console): used for the 'K' acknowledgements."""
        got = bytearray(); end = time.time() + timeout
        while len(got) < n and time.time() < end:
            r, _, _ = select.select([fd], [], [], 0.05)
            if r:
                try: got.extend(os.read(fd, n - len(got)))
                except BlockingIOError: pass
        return bytes(got)

    img = open(a.image, 'rb').read()
    csum = sum(img) & 0xffffffff

    if a.reset:
        print('[load] resetting the board ...')
        os.write(fd, b'\x12\x12\x12'); pump(0.3)   # a running Metal kernel resets on Ctrl-R x3
        os.write(fd, b'MRST'); pump(0.3)            # the loader resets on "MRST"

    print(f'[load] waiting up to {a.wait}s for "LOADER READY" ({len(img)} bytes to send) ...')
    end = time.time() + a.wait
    mark = 0  # (the marker may already have arrived: the kernel's window is short)
    while time.time() < end and b'LOADER READY' not in buf[mark:] and b'[kloader] listening' not in buf[mark:]:
        pump(0.01)
    if b'LOADER READY' not in buf[mark:] and b'[kloader] listening' not in buf[mark:]:
        print('\n[load] loader did not show up: is the card in with loader.img as /metal.img, and the board powered?')
        sys.exit(2)
    # (the kernel's loader prints its banner and then listens for 400 ms; what arrives while it is still printing the banner can overrun the 16-byte receive FIFO and be lost:
    # wait for the end of the line before sending anything)
    if b'[kloader] listening' in buf[mark:]:
        t_end = time.time() + 1.5
        while b'400 ms' not in buf[buf.rfind(b'[kloader] listening'):] and time.time() < t_end:
            pump(0.001)
        pump(0.003)  # (the line's last two characters, CR LF)
    def send(tag, data):
        os.write(fd, tag + struct.pack('<II', len(data), sum(data) & 0xffffffff))
        t0 = time.time(); sent = 0
        while sent < len(data):
            n = min(CHUNK, len(data) - sent)
            # (in small writes with a short pause: a burst of 512 bytes can overrun the board's 16-byte UART FIFO when the host is busy)
            for k in range(0, n, 128):
                os.write(fd, data[sent + k:sent + min(k + 128, n)])
                time.sleep(0.0004)
            sent += n
            if sent % CHUNK == 0 or sent == len(data):
                if read_exact(1, 5) != b'K':
                    print(f'\n[load] no acknowledgement at byte {sent}: aborting'); sys.exit(3)
            if sent % (512 * 1024) == 0:
                print(f'[load] {tag.decode()} {sent * 100 // len(data)}%', flush=True)
        return time.time() - t0

    if a.disk and a.bootstrap:
        # (the kernel on the card does not know "MDSK": give the board a kernel that does, then send everything to that one)
        mark = len(buf)
        send(b'MLDR', img)
        print('\n[load] bootstrap kernel sent; waiting for its own loader window ...', flush=True)
        end = time.time() + 60
        while time.time() < end and b'[kloader] listening' not in buf[mark:]:
            pump(0.01)
        if b'[kloader] listening' not in buf[mark:]:
            print('\n[load] the bootstrap kernel did not offer a loader window'); sys.exit(4)
    if a.disk:
        disk = open(a.disk, 'rb').read()
        print(f'[load] sending the disk image ({len(disk)} bytes) ...', flush=True)
        send(b'MDSK', disk)
        pump(0.2)
    dt = send(b'MLDR', img)
    print(f'\n[load] sent {len(img)} bytes in {dt:.1f}s ({len(img)/dt/1024:.0f} KiB/s); board says:')
    pump(a.watch)

if __name__ == '__main__':
    main()
