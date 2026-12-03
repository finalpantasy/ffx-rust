#!/usr/bin/env python3
"""Where FFX.exe's memory is inside a running ffx-rust.exe (Windows, standard library only).

ffx-rust keeps the game's 32-bit address space as one 4 GB reservation (the
arena, docs/host.md "The arena"); a game address is a plain offset from its
base, and FFX.exe's image sits at its own 0x00400000, so a Cheat Engine
address `"FFX.exe"+0xD35C34` is the game address 0x00400000 + 0xD35C34 and
the process address base + that. This tool finds the base and translates:

    python -I tools/ce-addr.py [--pid PID | --name ffx-rust.exe] [ADDR ...]
    python -I tools/ce-addr.py --pid PID --read 0x0112ca90 4
    python -I tools/ce-addr.py --self-test

ADDR is a game address (0x0112ca90, the ones in symbols/ffx.sym) or
`FFX.exe+0xD35C34`, the way a Cheat Engine table writes it. It only reads
(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ); it never writes the game.
"""

import argparse
import ctypes
import ctypes.wintypes as wt
import re
import sys

ARENA = 1 << 32
IMAGE_BASE = 0x0040_0000
MEM_COMMIT, MEM_RESERVE, MEM_FREE = 0x1000, 0x2000, 0x10000
PROCESS_QUERY_INFORMATION, PROCESS_VM_READ = 0x0400, 0x0010
TH32CS_SNAPPROCESS = 0x2


class MBI(ctypes.Structure):
    _fields_ = [
        ("BaseAddress", ctypes.c_void_p),
        ("AllocationBase", ctypes.c_void_p),
        ("AllocationProtect", wt.DWORD),
        ("PartitionId", wt.WORD),
        ("RegionSize", ctypes.c_size_t),
        ("State", wt.DWORD),
        ("Protect", wt.DWORD),
        ("Type", wt.DWORD),
    ]


class PROCESSENTRY32W(ctypes.Structure):
    _fields_ = [
        ("dwSize", wt.DWORD), ("cntUsage", wt.DWORD), ("th32ProcessID", wt.DWORD),
        ("th32DefaultHeapID", ctypes.c_size_t), ("th32ModuleID", wt.DWORD),
        ("cntThreads", wt.DWORD), ("th32ParentProcessID", wt.DWORD),
        ("pcPriClassBase", wt.LONG), ("dwFlags", wt.DWORD), ("szExeFile", wt.WCHAR * 260),
    ]


def kernel32():
    k = ctypes.WinDLL("kernel32", use_last_error=True)
    k.OpenProcess.restype = wt.HANDLE
    k.OpenProcess.argtypes = [wt.DWORD, wt.BOOL, wt.DWORD]
    k.VirtualQueryEx.restype = ctypes.c_size_t
    k.VirtualQueryEx.argtypes = [wt.HANDLE, ctypes.c_void_p, ctypes.POINTER(MBI), ctypes.c_size_t]
    k.ReadProcessMemory.argtypes = [wt.HANDLE, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t,
                                    ctypes.POINTER(ctypes.c_size_t)]
    k.CreateToolhelp32Snapshot.restype = wt.HANDLE
    k.CreateToolhelp32Snapshot.argtypes = [wt.DWORD, wt.DWORD]
    k.Process32FirstW.argtypes = [wt.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
    k.Process32NextW.argtypes = [wt.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
    k.CloseHandle.argtypes = [wt.HANDLE]
    k.VirtualAlloc.restype = ctypes.c_void_p
    k.VirtualAlloc.argtypes = [ctypes.c_void_p, ctypes.c_size_t, wt.DWORD, wt.DWORD]
    k.GetCurrentProcess.restype = wt.HANDLE
    return k


def pids_named(k, name):
    snap = k.CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
    out = []
    entry = PROCESSENTRY32W()
    entry.dwSize = ctypes.sizeof(entry)
    ok = k.Process32FirstW(snap, ctypes.byref(entry))
    while ok:
        if entry.szExeFile.lower() == name.lower():
            out.append(entry.th32ProcessID)
        ok = k.Process32NextW(snap, ctypes.byref(entry))
    k.CloseHandle(snap)
    return out


def find_arena(k, handle):
    """The base of the one allocation that spans exactly 4 GB (reserved plus committed), or None."""
    addr = 0
    group_base, group_size = None, 0
    found = []
    mbi = MBI()
    while addr < (1 << 47):
        if not k.VirtualQueryEx(handle, ctypes.c_void_p(addr), ctypes.byref(mbi), ctypes.sizeof(mbi)):
            break
        base, size = mbi.BaseAddress or 0, mbi.RegionSize
        if mbi.State != MEM_FREE:
            alloc = mbi.AllocationBase or 0
            if alloc == group_base:
                group_size += size
            else:
                if group_size == ARENA:
                    found.append(group_base)
                group_base, group_size = alloc, size
        else:
            if group_size == ARENA:
                found.append(group_base)
            group_base, group_size = None, 0
        addr = base + size
    if group_size == ARENA:
        found.append(group_base)
    return found[0] if len(found) == 1 else None


def parse_addr(text):
    m = re.fullmatch(r"\s*(?:\"?FFX\.exe\"?\s*\+\s*)?(0x[0-9a-fA-F]+|[0-9a-fA-F]+)\s*", text)
    if not m:
        raise SystemExit(f"cannot read the address {text!r}")
    value = int(m.group(1), 16)
    return IMAGE_BASE + value if "FFX.exe" in text else value


def read(k, handle, address, length):
    buf = (ctypes.c_ubyte * length)()
    got = ctypes.c_size_t()
    if not k.ReadProcessMemory(handle, ctypes.c_void_p(address), buf, length, ctypes.byref(got)):
        raise SystemExit(f"cannot read {length} bytes at {address:#x}: error {ctypes.get_last_error()}")
    return bytes(buf[: got.value])


def self_test():
    """A 4 GB reservation with one committed page, found and read back through the same calls."""
    k = kernel32()
    base = k.VirtualAlloc(None, ARENA, MEM_RESERVE, 0x01)
    assert base, "cannot reserve 4 GB"
    page = k.VirtualAlloc(base + IMAGE_BASE, 0x1000, MEM_COMMIT, 0x04)
    assert page == base + IMAGE_BASE
    ctypes.memmove(page, b"MZ\x90\x00", 4)
    handle = k.OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, False, ctypes.windll.kernel32.GetCurrentProcessId())
    found = find_arena(k, handle)
    assert found == base, f"found {found} for {base}"
    assert read(k, handle, found + IMAGE_BASE, 2) == b"MZ"
    print(f"self-test ok: arena {found:#x}, game 0x00400000 reads MZ")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--pid", type=int)
    ap.add_argument("--name", default="ffx-rust.exe")
    ap.add_argument("--read", nargs=2, metavar=("ADDR", "LEN"))
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument("addr", nargs="*")
    args = ap.parse_args()
    if sys.platform != "win32":
        raise SystemExit("Windows only (it reads another process's memory map)")
    if args.self_test:
        return self_test()
    k = kernel32()
    pid = args.pid
    if pid is None:
        pids = pids_named(k, args.name)
        if len(pids) != 1:
            raise SystemExit(f"{len(pids)} processes named {args.name}; pass --pid")
        pid = pids[0]
    handle = k.OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, False, pid)
    if not handle:
        raise SystemExit(f"cannot open process {pid}: error {ctypes.get_last_error()}")
    base = find_arena(k, handle)
    if base is None:
        raise SystemExit("no single 4 GB allocation in that process (is it ffx-rust before its boot?)")
    print(f"pid {pid}  arena base {base:#x}  FFX.exe image {base + IMAGE_BASE:#x}")
    for text in args.addr:
        game = parse_addr(text)
        print(f"{text.strip()}  game {game:#010x}  process {base + game:#x}")
    if args.read:
        game, length = parse_addr(args.read[0]), int(args.read[1], 0)
        data = read(k, handle, base + game, length)
        print(f"{game:#010x}: {data.hex(' ')}")


if __name__ == "__main__":
    main()
