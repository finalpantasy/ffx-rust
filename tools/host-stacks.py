#!/usr/bin/env python3
"""Names and sums the Windows stack samples of ffx-rust.exe (docs/host.md, "Speed").

Usage: tools/host-stacks.py STACKS.tsv --pdb ffx_rust.pdb [--thread main|render|ID]
           [--top N] [--frames N] [--focus NAME] [--depth N] [--buckets]

STACKS.tsv is `<prefix>.<window>.stacks.tsv`, written by a run with
FFX_HOST_SAMPLE=<prefix> (crates/ffx-host/src/sample.rs): one line per sample
and game thread, weighted by the wall time since the tick before, so a
thread's weights add up to the window, waits included.

The executable's frames are named from the PDB's public symbols
(`llvm-pdbutil dump --publics`, demangled by `llvm-cxxfilt`), the DLLs' from
their export tables, read here. A frame outside every module is JIT code (a
managed mod): `[jit]`.

Output, per thread (--thread picks one): the wall time by where the thread
is (self), then by what is on the stack (inclusive, each name once a sample).
--frames N divides by a frame count, so the columns read ms per frame.
--focus NAME sums only the samples with NAME on the stack and names the
frames below it (--depth callees deep, default 1): where the time under NAME
goes. --buckets prints the frame-time buckets of docs/host.md instead.

Standard library only; llvm-pdbutil and llvm-cxxfilt must be on PATH.
"""
import argparse
import bisect
import collections
import re
import struct
import subprocess
import sys


def pdb_symbols(pdb):
    """Sorted [(rva, name)] of the PDB's function symbols."""
    out = subprocess.run(
        ["llvm-pdbutil", "dump", "--publics", "--section-headers", pdb],
        capture_output=True, text=True, errors="replace", check=True,
    ).stdout
    sections = {}
    number = None
    for line in out.splitlines():
        m = re.match(r"\s*SECTION HEADER #(\d+)", line)
        if m:
            number = int(m.group(1))
            continue
        m = re.match(r"\s*([0-9A-Fa-f]+) virtual address", line)
        if m and number is not None:
            sections[number] = int(m.group(1), 16)
            number = None
    syms = []
    name = None
    for line in out.splitlines():
        m = re.search(r"S_PUB32 \[size = \d+\] `(.*)`", line)
        if m:
            name = m.group(1)
            continue
        m = re.search(r"flags = ([a-z| ]+), addr = (\d+):(\d+)", line)
        if m and name is not None:
            if "function" in m.group(1) and int(m.group(2)) in sections:
                syms.append((sections[int(m.group(2))] + int(m.group(3)), name))
            name = None
    syms.sort()
    names = [s[1] for s in syms]
    try:
        shown = subprocess.run(
            ["llvm-cxxfilt"], input="\n".join(names), capture_output=True, text=True,
            errors="replace", check=True,
        ).stdout.splitlines()
        if len(shown) == len(names):
            names = shown
    except (OSError, subprocess.CalledProcessError):
        pass
    table = {rva: short(n) for (rva, _), n in zip(syms, names)}
    # A build with debug info (CARGO_PROFILE_RELEASE_DEBUG=1) also has a
    # procedure record for every function, the private ones included: without
    # them an address lands on the nearest exported name below it.
    proc = subprocess.Popen(
        ["llvm-pdbutil", "dump", "--symbols", pdb],
        stdout=subprocess.PIPE, text=True, errors="replace",
    )
    name = None
    for line in proc.stdout:
        if "PROC32" in line:
            m = re.search(r"S_[GL]PROC32 \[size = \d+\] `(.*)`", line)
            name = m.group(1) if m else None
        elif name is not None and "code size" in line:
            m = re.search(r"addr = (\d+):(\d+), code size = (\d+)", line)
            if m and int(m.group(1)) in sections and int(m.group(3)):
                table[sections[int(m.group(1))] + int(m.group(2))] = short(name)
            name = None
    proc.wait()
    return sorted(table.items())


def short(name):
    """A demangled Rust path without its hash and its generic arguments' paths."""
    name = re.sub(r"::h[0-9a-f]{16}$", "", name)
    name = re.sub(r"\[[0-9a-f]{16}\]", "", name)
    return name


def exports(path):
    """Sorted [(rva, name)] of a DLL's exported functions."""
    try:
        with open(path, "rb") as f:
            data = f.read()
    except OSError:
        return []
    try:
        pe = struct.unpack_from("<I", data, 0x3c)[0]
        nsec, = struct.unpack_from("<H", data, pe + 6)
        optsize, = struct.unpack_from("<H", data, pe + 20)
        opt = pe + 24
        magic, = struct.unpack_from("<H", data, opt)
        dirs = opt + (112 if magic == 0x20b else 96)
        erva, esize = struct.unpack_from("<II", data, dirs)
        secs = []
        for i in range(nsec):
            at = opt + optsize + 40 * i
            vsize, vaddr, rsize, raw = struct.unpack_from("<IIII", data, at + 8)
            secs.append((vaddr, max(vsize, rsize), raw))

        def off(rva):
            for vaddr, size, raw in secs:
                if vaddr <= rva < vaddr + size:
                    return rva - vaddr + raw
            return None

        e = off(erva)
        if e is None:
            return []
        nfuncs, nnames, funcs, names, ords = struct.unpack_from("<IIIII", data, e + 20)
        funcs, names, ords = off(funcs), off(names), off(ords)
        out = []
        for i in range(nnames):
            nrva, = struct.unpack_from("<I", data, names + 4 * i)
            o, = struct.unpack_from("<H", data, ords + 2 * i)
            frva, = struct.unpack_from("<I", data, funcs + 4 * o)
            n = off(nrva)
            if n is None or erva <= frva < erva + esize:  # a forwarder
                continue
            end = data.index(b"\0", n)
            out.append((frva, data[n:end].decode("ascii", "replace")))
        out.sort()
        return out
    except (struct.error, ValueError, TypeError):
        return []


class Names:
    """Frame tokens (`module+offset`, `?address`) to names."""

    def __init__(self, modules, pdb):
        self.modules = modules  # index -> path
        self.tables = {}
        self.cache = {}
        self.pdb = pdb
        self.exe = next((i for i, p in modules.items() if p.lower().endswith(".exe")), None)

    def table(self, m):
        if m not in self.tables:
            syms = pdb_symbols(self.pdb) if m == self.exe and self.pdb else exports(self.modules[m])
            self.tables[m] = ([s[0] for s in syms], [s[1] for s in syms])
        return self.tables[m]

    def __call__(self, token):
        got = self.cache.get(token)
        if got is not None:
            return got
        if token.startswith("?"):
            got = "[jit]"
        else:
            m, _, off = token.partition("+")
            m, off = int(m), int(off, 16)
            base = self.modules.get(m, "?").replace("\\", "/").rsplit("/", 1)[-1]
            rvas, names = self.table(m)
            i = bisect.bisect_right(rvas, off) - 1
            if m == self.exe:
                got = names[i] if i >= 0 else f"{base}+{off:#x}"
            else:
                got = f"{base}!{names[i]}" if i >= 0 else f"{base}!?"
        self.cache[token] = got
        return got


def load(path):
    modules, roles, samples = {}, {}, []
    with open(path, encoding="utf-8", errors="replace") as f:
        for line in f:
            if line.startswith("# main "):
                w = line.split()
                roles = {int(w[2], 16): "main", int(w[4], 16): "render"}
            elif line.startswith("m\t"):
                _, i, _, p = line.rstrip("\n").split("\t", 3)
                modules[int(i)] = p
            elif line.startswith("s\t"):
                _, thread, us, frames = line.rstrip("\n").split("\t", 3)
                samples.append((int(thread, 16), int(us), frames.split(" ")))
    return modules, roles, samples


# The frame-time buckets (docs/host.md, "Frame time"): the first rule that
# matches a sample names its bucket. A rule is (bucket, where, pattern):
# `leaf` looks at the innermost named frames below the executor's own
# plumbing, `any` at the whole stack.
WAITS = re.compile(
    r"ntdll\.dll!(Nt|Zw)(Wait|Delay|YieldExecution|SignalAndWait|RemoveIoCompletion)"
    r"|WaitOnAddress|SleepEx|Parker|Condvar"
)


def bucket(names, role):
    stack = " <- ".join(names)

    def has(p):
        return re.search(p, stack) is not None

    leaf = names[0] if names else ""
    waiting = WAITS.search(" ".join(names[:6])) is not None
    if role == "render":
        if has(r"Wgpu.*::flush|wgpu::Wgpu::flush"):
            if has(r"Queue::submit|queue_submit"):
                return "render: wgpu submit"
            return "render: wgpu encode + arena upload"
        if has(r"Wgpu.*::present|::poll\b|device_poll"):
            return "render: wgpu present/poll"
        if has(r"wgpu::Wgpu::draw|Wgpu as .*Backend>::op"):
            if has(r"wgpu::Wgpu::draw"):
                return "render: back end draw recording (Wgpu::draw)"
            return "render: back end other ops"
        if has(r"gfx::method|gfx::Gfx::"):
            return "render: D3D11 layer (gfx.rs)"
        if waiting:
            return "render: waiting (for the main thread's work)"
        if has(r"\[jit\]|coreclr"):
            return "render: managed mod code"
        return "render: game render code + executor"
    if role == "main":
        if waiting:
            if has(r"limiter|real_sleep"):
                return "main: limiter sleep"
            if has(r"clock::animate"):
                return "main: update, waiting (jobs)"
            return "main: waiting for the render thread"
        managed = leaf == "[jit]" or leaf.startswith("coreclr") or leaf.startswith("System.")
        if managed or (has(r"\[jit\]") and not has(r"dotnet::api_(next|call)")):
            return "main: managed mod code (self)"
        # between the innermost managed frame and the leaf: the mod's bridge
        if has(r"clock::animate"):
            if has(r"dotnet::api_call") and names.index("[jit]") > 0 if "[jit]" in names else False:
                pass
            return "main: update (FFXApplication_animate)"
        if has(r"gfx::method|gfx::Gfx::"):
            return "main: D3D11 layer (gfx.rs)"
        return "main: between updates (render traversal)"
    return f"{role}: all"


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("stacks")
    ap.add_argument("--pdb")
    ap.add_argument("--thread", help="main, render or a game thread id (hex)")
    ap.add_argument("--top", type=int, default=30)
    ap.add_argument("--frames", type=float, help="frames in the window: print ms per frame")
    ap.add_argument("--focus", help="only samples with this (regex) on the stack; names what is below it")
    ap.add_argument("--depth", type=int, default=1)
    ap.add_argument("--callers", type=int, default=0,
                    help="with --focus: name this many frames above the match instead")
    ap.add_argument("--buckets", action="store_true")
    ap.add_argument("--width", type=int, default=110)
    args = ap.parse_args()

    modules, roles, samples = load(args.stacks)
    names = Names(modules, args.pdb)
    per = 1000.0 * (args.frames or 0)
    unit = "ms/frame" if args.frames else "ms"

    def show(us):
        return us / per if args.frames else us / 1000.0

    threads = collections.defaultdict(list)
    for thread, us, frames in samples:
        threads[thread].append((us, frames))
    want = None
    if args.thread:
        want = {v: k for k, v in roles.items()}.get(args.thread)
        if want is None:
            want = int(args.thread, 16)
    for thread, rows in sorted(threads.items(), key=lambda kv: roles.get(kv[0], "z") + f"{kv[0]:x}"):
        if want is not None and thread != want:
            continue
        role = roles.get(thread, f"{thread:#x}")
        total = sum(us for us, _ in rows)
        if args.buckets:
            if role not in ("main", "render"):
                continue
            b = collections.Counter()
            for us, frames in rows:
                b[bucket([names(t) for t in frames], role)] += us
            print(f"# {role}: {show(total):.3f} {unit} in {len(rows)} samples")
            for k, us in b.most_common():
                print(f"{show(us):10.3f}  {100 * us / total:5.1f}%  {k}")
            continue
        if args.focus:
            pat = re.compile(args.focus)
            below = collections.Counter()
            leafs = collections.Counter()
            hit = 0
            for us, frames in rows:
                ns = [names(t) for t in frames]
                idx = next((i for i, n in enumerate(ns) if pat.search(n)), None)
                if idx is None:
                    continue
                hit += us
                if args.callers:
                    callees = ns[idx + 1:idx + 1 + args.callers]
                else:
                    callees = ns[max(0, idx - args.depth):idx][::-1]
                below[" < ".join(callees) if args.callers else " > ".join(callees) if callees else "(self)"] += us
                leafs[ns[0]] += us
            if not hit:
                continue
            print(f"# {role}: {show(hit):.3f} {unit} under /{args.focus}/ ({100 * hit / total:.1f}% of the thread)")
            print("## its callers" if args.callers else "## below it")
            for k, us in below.most_common(args.top):
                print(f"{show(us):10.3f}  {100 * us / hit:5.1f}%  {k[:args.width]}")
            print("## innermost frames")
            for k, us in leafs.most_common(args.top):
                print(f"{show(us):10.3f}  {100 * us / hit:5.1f}%  {k[:args.width]}")
            continue
        own = collections.Counter()
        incl = collections.Counter()
        for us, frames in rows:
            ns = [names(t) for t in frames]
            own[ns[0]] += us
            for n in set(ns):
                incl[n] += us
        print(f"# {role}: {show(total):.3f} {unit} in {len(rows)} samples")
        print("## self")
        for k, us in own.most_common(args.top):
            print(f"{show(us):10.3f}  {100 * us / total:5.1f}%  {k[:args.width]}")
        print("## inclusive")
        for k, us in incl.most_common(args.top):
            print(f"{show(us):10.3f}  {100 * us / total:5.1f}%  {k[:args.width]}")


if __name__ == "__main__":
    sys.exit(main())
