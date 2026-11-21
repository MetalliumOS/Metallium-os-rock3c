#!/usr/bin/env python3
"""Fault-injection test of the loader protocol: the real sender (`metallium-load.py`) against the kernel's real receiver source (`loadproto-test`, built for the host), over a link that
loses, flips, duplicates and delays bytes in both directions. Every transfer must arrive bit for bit; a transfer that cannot be completed must fail, never deliver wrong bytes."""
import importlib.util, os, random, select, subprocess, sys, tempfile, time

here = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("load", os.path.join(here, "metallium-load.py"))
load = importlib.util.module_from_spec(spec)
spec.loader.exec_module(load)
subprocess.run(["cargo", "build", "--release", "-q"], cwd=os.path.join(here, "loadproto-test"), check=True)
BIN = os.path.join(here, "loadproto-test", "target", "release", "loadproto-test")


class FaultyLink:
    """The sender's end of a pipe to the receiver, with faults on every byte in both directions."""
    def __init__(self, proc, rng, drop, flip, dup, stall):
        self.p, self.rng, self.drop, self.flip, self.dup, self.stall = proc, rng, drop, flip, dup, stall

    def _damage(self, data):
        out = bytearray()
        for b in data:
            r = self.rng.random()
            if r < self.drop:
                continue
            if r < self.drop + self.flip:
                b ^= 1 << self.rng.randrange(8)
            out.append(b)
            if self.rng.random() < self.dup:
                out.append(b)
        return bytes(out)

    def write(self, data):
        if self.stall and self.rng.random() < 0.002:
            time.sleep(self.rng.uniform(0.1, 0.9))  # (a hiccup of the adapter: nothing gets through for a while)
        try:
            self.p.stdin.write(self._damage(data))
            self.p.stdin.flush()
        except BrokenPipeError:
            pass

    def read(self, timeout):
        r, _, _ = select.select([self.p.stdout], [], [], timeout)
        if not r:
            return b""
        return self._damage(os.read(self.p.stdout.fileno(), 4096))


def transfer(data, kind, rng, **faults):
    with tempfile.NamedTemporaryFile() as out:
        p = subprocess.Popen([BIN, out.name], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        link = FaultyLink(p, rng, **faults)
        t0 = time.time()
        try:
            stalls = load.send_v2(link, kind, data, log=lambda *_: None, timeout=0.25, max_stalls=200)
            err = None
        except load.V2Error as e:
            stalls, err = -1, str(e)
        time.sleep(0.1)
        p.stdin.close()
        p.wait(timeout=5)
        got = open(out.name, "rb").read()
        return got, stalls, err, time.time() - t0, p.stderr.read().decode()


def sample(rng, n, zeros):
    """n bytes: random data with runs of zeros (a disk image), or all random."""
    out = bytearray()
    while len(out) < n:
        run = rng.choice([1, 100, 1024, 3000, 70000]) if zeros else 0
        if zeros and rng.random() < 0.5:
            out += bytes(run)
        else:
            out += bytes(rng.getrandbits(8) for _ in range(rng.choice([1, 500, 1024, 5000])))
    return bytes(out[:n])


rng = random.Random(7)
results = []


def check(what, ok):
    results.append(ok)
    print(f"[loadproto] TEST {what}: {'PASS' if ok else 'FAIL'}")


# sizes at the edges of a chunk, and sparse data
for n in (1, 1023, 1024, 1025, 2048, 10_000, 300_000):
    for zeros in (False, True):
        data = sample(rng, n, zeros)
        got, stalls, err, dt, log = transfer(data, 1, rng, drop=0, flip=0, dup=0, stall=False)
        check(f"a clean link: {n} bytes{' with zero runs' if zeros else ''} arrive intact (no resend)", got == data and err is None and stalls == 0 and "finished 1 1" in log)
data = bytes(5_000_000)
got, stalls, err, dt, log = transfer(data, 2, rng, drop=0, flip=0, dup=0, stall=False)
check(f"5 MB of zeros arrive as a handful of frames in {dt:.1f}s", got == data and err is None)

# lossy links
for drop, flip, dup in ((0.001, 0, 0), (0, 0.001, 0), (0, 0, 0.002), (0.001, 0.001, 0.001), (0.0004, 0.0004, 0.0004)):
    for trial in range(2):
        data = sample(rng, 60_000, True)
        got, stalls, err, dt, log = transfer(data, 1, rng, drop=drop, flip=flip, dup=dup, stall=True)
        check(f"drop {drop} flip {flip} dup {dup} and stalls: 60 KB intact after {stalls} resend(s) in {dt:.1f}s", got == data and err is None and "finished 1 1" in log)

# a link that is far too bad: the sender must give up, and nothing wrong may be reported as received
data = sample(rng, 30_000, False)
got, stalls, err, dt, log = transfer(data, 2, rng, drop=0.2, flip=0.2, dup=0.1, stall=False)
check("a hopeless link: the sender gives up with an error (and the receiver never reports a finished transfer with wrong bytes)", err is not None and ("finished" not in log or got == data))

# a refused transfer
got, stalls, err, dt, log = transfer(b"x" * 100, 9, rng, drop=0, flip=0, dup=0, stall=False)
check("an unknown kind is refused", err is not None and "refused" in err)

ok = all(results)
print("== LOAD PROTOCOL: ALL PASS ==" if ok else "== LOAD PROTOCOL: FAILED ==")
sys.exit(0 if ok else 1)
