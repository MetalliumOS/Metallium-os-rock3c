#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Send a kernel Image to the ROCK 3C chain loader over the debug UART, then show what the kernel prints.

  metallium-load.py metallium/out/metal.img                 wait for 'LOADER READY' (power-cycle the board), send, watch
  metallium-load.py --reset metallium/out/metal.img         first reset a running board (Ctrl-R x3 to the kernel, 'MRST'
                                                    to the loader), wait for the boot chain, send, watch
Output is also appended to --log. Protocol: see loader/loader.S.
"""
import argparse, os, select, struct, subprocess, sys, time, zlib

CHUNK = 512

# ---- protocol version 2 (kernel side: metallium/overlay/kernel/src/platform/kloader_proto.rs, which documents the wire format) -------------------------------------------
SYNC, REPLY_SYNC, V2_CHUNK = 0xA5, 0xA6, 1024
KIND_DISK, KIND_KERNEL = 1, 2


def crc32(data):
    return zlib.crc32(data) & 0xFFFFFFFF


def v2_frames(data):
    """The transfer as frames: ('F', first chunk, bytes) for a chunk with something in it, ('Z', first chunk, count) for a run of all-zero chunks."""
    n = -(-len(data) // V2_CHUNK)
    out, i = [], 0
    while i < n:
        chunk = data[i * V2_CHUNK:(i + 1) * V2_CHUNK]
        if any(chunk):
            out.append(('F', i, chunk))
            i += 1
        else:
            j = i
            while j < n and j - i < 0xFFFF and not any(data[j * V2_CHUNK:(j + 1) * V2_CHUNK]):
                j += 1
            out.append(('Z', i, j - i))
            i = j
    return out


def v2_encode(f):
    kind, seq, x = f
    if kind == 'Z':
        body = b'Z' + struct.pack('<HH', seq, x)
    else:
        body = b'F' + struct.pack('<HH', seq, len(x)) + x
    return bytes([SYNC]) + body + struct.pack('<I', crc32(body))


def v2_covers(f):
    return f[1] + (f[2] if f[0] == 'Z' else 1)


class Link:
    """The serial line as the sender sees it: write bytes, read what is there (waiting at most `timeout` seconds for something)."""
    def __init__(self, fd):
        self.fd = fd

    def write(self, data):
        view = memoryview(data)
        while view:
            try:
                n = os.write(self.fd, view[:1024])
            except BlockingIOError:
                # (the port is open non-blocking and its output buffer is full: the line is the slow part; wait until it takes more)
                select.select([], [self.fd], [], 0.2)
                continue
            view = view[n:]

    def read(self, timeout):
        r, _, _ = select.select([self.fd], [], [], timeout)
        if not r:
            return b''
        try:
            return os.read(self.fd, 4096)
        except BlockingIOError:
            return b''


class V2Error(Exception):
    pass


def send_v2(link, kind, data, log=print, window=8, timeout=0.6, max_stalls=60):
    """Send `data` (a disk image or a kernel) with go-back-N: a window of frames ahead, a cumulative acknowledgement from the board, a resend from the last acknowledged
    chunk after a negative acknowledgement or when nothing is acknowledged for `timeout` seconds. Returns the number of stalls it took; raises V2Error if it gives up."""
    frames = v2_frames(data)
    body = b'B' + struct.pack('<BII', kind, len(data), crc32(data))
    begin = bytes([SYNC]) + body + struct.pack('<I', crc32(body))
    pending = bytearray()
    replies = []

    def poll(t):
        pending.extend(link.read(t))
        while True:
            i = pending.find(bytes([REPLY_SYNC]))
            if i < 0:
                pending.clear()
                return
            del pending[:i]
            if len(pending) < 5:
                return
            ty, lo, hi, chk = pending[1], pending[2], pending[3], pending[4]
            if chk == ty ^ lo ^ hi ^ 0x5A and chr(ty) in 'ANXE':
                replies.append((chr(ty), lo | hi << 8))
                del pending[:5]
            else:
                del pending[:1]

    # the begin, repeated until the board answers
    for attempt in range(30):
        link.write(begin)
        poll(0.3)
        got = [r for r in replies if r[0] in 'AX']
        replies.clear()
        if got:
            if got[0][0] == 'X':
                raise V2Error('the board refused the transfer (too big, or not a kind it takes)')
            break
    else:
        raise V2Error('the board did not answer the begin')
    base = nxt = 0          # frames[base] is the oldest not yet acknowledged; frames[nxt] the next to send
    acked = 0               # the board's "next chunk"
    stalls = 0
    last_progress = time.time()
    last_report = 0
    total_chunks = -(-len(data) // V2_CHUNK)
    while True:
        while nxt < len(frames) and nxt < base + window:
            link.write(v2_encode(frames[nxt]))
            nxt += 1
        poll(0.02)
        for ty, n in replies:
            if ty == 'E':
                if n != 1:
                    raise V2Error('the board says the checksum of the whole transfer did not match')
                return stalls
            acked = max(acked, n) if ty == 'A' else acked
            if ty == 'N':
                # resend from chunk n
                while base > 0 and v2_covers(frames[base - 1]) > n:
                    base -= 1
                while base < len(frames) and v2_covers(frames[base]) <= n:
                    base += 1
                nxt = base
                continue
            moved = False
            while base < len(frames) and v2_covers(frames[base]) <= acked:
                base += 1
                moved = True
            if moved:
                last_progress = time.time()
                nxt = max(nxt, base)
        replies.clear()
        done = acked * 100 // max(total_chunks, 1)
        if done >= last_report + 10:
            last_report = done // 10 * 10
            log(f'[load] {done}%')
        if time.time() - last_progress > timeout:
            if acked >= total_chunks:
                return stalls  # (every chunk was acknowledged; only the final reply is missing: a kernel that took it is already running)
            stalls += 1
            if stalls > max_stalls:
                raise V2Error(f'no progress after {stalls} resends (the board has acknowledged {acked} of {total_chunks} chunks)')
            nxt = base          # go back and resend from the last acknowledged chunk
            last_progress = time.time()
            if base >= len(frames):
                link.write(v2_encode(frames[-1]))  # (everything was acknowledged but the final reply was lost: the last frame asks for it again)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('image')
    ap.add_argument('--disk', default=None, help='a disk image (the initrd) to send first; the new kernel uses it instead of the card\'s')
    ap.add_argument('--bootstrap', action='store_true', help='(no longer needed: an old loader on the board is detected and bootstrapped automatically)')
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
        os.write(fd, b'\x12\x12\x12'); pump(0.3)   # a running Metallium kernel resets on Ctrl-R x3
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

    # Which loader is on the board? A kernel that prints "(v2)" speaks protocol 2 (numbered, checksummed chunks, resends, zero runs); an older one only the old protocol, which cannot
    # be trusted with a disk image: it gets the kernel alone first (a kernel that has v2), and everything else goes to that one.
    start = buf.rfind(b'[kloader] listening')
    v2 = start >= 0 and b'(v2)' in buf[start:start + 80]
    if not v2 and a.disk:
        mark = len(buf)
        print('[load] the loader on the board is the old one: sending the kernel alone (it brings the new loader) ...', flush=True)
        send(b'MLDR', img)
        end = time.time() + 90
        while time.time() < end and b'(v2) for 400 ms' not in buf[mark:]:
            pump(0.001)
        if b'(v2) for 400 ms' not in buf[mark:]:
            print('\n[load] the new kernel did not offer a loader window'); sys.exit(4)
        pump(0.003)
        v2 = True
    if v2:
        import termios
        link = Link(fd)
        termios.tcflush(fd, termios.TCIFLUSH)  # (whatever the board printed meanwhile is not for the protocol)
        t0 = time.time()
        try:
            if a.disk:
                disk = open(a.disk, 'rb').read()
                print(f'[load] sending the disk image ({len(disk)} bytes; zero runs are sent as one frame) ...', flush=True)
                n = send_v2(link, KIND_DISK, disk, log=lambda m: print(m, flush=True))
                print(f'[load] disk image done in {time.time() - t0:.1f}s ({n} resend(s))', flush=True)
            t1 = time.time()
            n = send_v2(link, KIND_KERNEL, img, log=lambda m: print(m, flush=True))
            print(f'[load] kernel of {len(img)} bytes done in {time.time() - t1:.1f}s ({n} resend(s)); board says:')
        except V2Error as e:
            print(f'\n[load] giving up: {e}'); sys.exit(3)
        pump(a.watch)
        return
    dt = send(b'MLDR', img)
    print(f'\n[load] sent {len(img)} bytes in {dt:.1f}s ({len(img)/dt/1024:.0f} KiB/s); board says:')
    pump(a.watch)

if __name__ == '__main__':
    main()
