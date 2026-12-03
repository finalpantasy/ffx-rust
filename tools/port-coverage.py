#!/usr/bin/env python3
"""Ported hooks that run in play but that no oracle test executes.

Two measurements, one join (docs/porting.md, "Coverage"):

  oracle   FFX_ORACLE_COVERAGE=<file> cargo test -p ffx-oracle ...
           (crates/ffx-oracle/src/coverage.rs): D/C/E lines of the original
           addresses the tests called (D), the harvest host called for a
           port (C), or whose code ran as a callee (E, needs
           FFX_ORACLE_COVERAGE_ENTRY=<file from `entries`>).
  play     FFX_HOST_HOOK_HITS=<file> ffx-rust ...
           (crates/ffx-host/src/hook_hits.rs): `address name calls` lines of
           the ported functions the game entered.

  tools/port-coverage.py entries                       > ENTRY_FILE
  tools/port-coverage.py report --oracle F... --play F... [--tsv OUT] [--top N]

`report` prints a Markdown summary. With --tsv it writes every port that ran
in play, has no direct oracle call and is not `thunk` (the original entered it in the binary of a test file
that writes thunks with a `check_deep*` helper and names the address outside a stub list or seed:
`check_deep_n` in tests/vfx.rs calls the address by machine code, so no `Oracle::call` names it), most-called
first. The `evidence` column says which of thunk/callee/named/none the port has. A `D` line whose
call site lies inside an `impl ... Host for ...` block of a test file is a
callback the test's host makes for a port under test, not a test of the
callee: it is counted as C. The ported list is `tools/hook-map.py`'s
(`ported!` lines), so hand-written hooks are outside it.
"""
import argparse
import importlib.util
import pathlib
import re
import sys
from collections import Counter, defaultdict

REPO = pathlib.Path(__file__).resolve().parent.parent
TESTS = REPO / "crates/ffx-oracle/tests"


def load_hook_map():
    spec = importlib.util.spec_from_file_location("hook_map", REPO / "tools/hook-map.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    tests = mod.test_index()
    rows = {}
    for e in mod.entries():
        e["tests"] = sorted(tests.get(e["address"], ()))
        rows[int(e["address"], 16)] = e
    return rows


def host_impl_ranges(path):
    """Line ranges (1-based, inclusive) of `impl ... Host for ...` blocks."""
    try:
        lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError:
        return []
    out = []
    i = 0
    while i < len(lines):
        if re.match(r"\s*impl\b.*\bHost\s+for\b", lines[i]):
            depth, j, opened = 0, i, False
            while j < len(lines):
                depth += lines[j].count("{") - lines[j].count("}")
                opened = opened or "{" in lines[j]
                if opened and depth <= 0:
                    break
                j += 1
            out.append((i + 1, j + 1))
            i = j
        i += 1
    return out


class Oracle:
    """What the oracle coverage files say."""

    def __init__(self, files):
        self.direct = defaultdict(set)    # address -> test binaries
        self.callback = defaultdict(set)
        self.entered = defaultdict(set)
        self.bins = set()
        ranges = {}
        for f in files:
            for line in pathlib.Path(f).read_text(encoding="utf-8", errors="replace").splitlines():
                p = line.split("\t")
                if len(p) < 4 or p[0] not in "DCE":
                    continue
                kind, binary, addr, at = p[0], re.sub(r"-[0-9a-f]{16}$", "", p[1]), int(p[2], 16), p[3]
                self.bins.add(binary)
                if kind == "D":
                    name, _, num = at.rpartition(":")
                    base = pathlib.PurePosixPath(name.replace("\\", "/")).name
                    if base not in ranges:
                        ranges[base] = host_impl_ranges(TESTS / base)
                    if num.isdigit() and any(a <= int(num) <= b for a, b in ranges[base]):
                        kind = "C"
                (self.direct if kind == "D" else self.callback if kind == "C" else self.entered)[addr].add(binary)


def read_play(files):
    """address -> (name, total calls, runs that entered it)."""
    out = {}
    for f in files:
        for line in pathlib.Path(f).read_text(encoding="utf-8", errors="replace").splitlines():
            p = line.split("\t")
            if len(p) < 3 or not p[0].startswith("0x"):
                continue
            try:
                addr, n = int(p[0], 16), int(p[2])
            except ValueError:
                continue
            name, calls, runs = out.get(addr, (p[1], 0, 0))
            out[addr] = (name, calls + n, runs + (n > 0))
    return out


def module_of(entry):
    return pathlib.PurePosixPath(entry["shim"].replace("\\", "/").rsplit(":", 1)[0]).stem


def crate_of(entry):
    return entry["port"].split("::")[0].replace("_", "-") if "::" in entry["port"] else "(in the shim)"


def note(addr, e, hook_rows, oracle):
    """One line on what would cover the port."""
    mod = module_of(e)
    name = e["name"]
    sibs = [a for a, r in hook_rows.items() if module_of(r) == mod and a != addr]
    covered = [a for a in sibs if oracle.direct.get(a)]
    bins = Counter(b for a in covered for b in oracle.direct[a])
    if re.match(r"ppp\w*Draw|pppPartLoop|opu_|op_init", name):
        what = ("an effect-instance state (harvest it from a battle or field snapshot with the effect running), "
                "call the original, and compare the draw list and the instance words it leaves")
        if e["tests"]:
            return (f"named in {', '.join(e['tests'][:2])} but no run called it, even with the field and battle "
                    f"snapshots: the case is gated on a state that never appears; needs {what}")
        return f"needs {what}"
    if re.match(r"(mkvparser|vorbis|PVideoPlayback)", name):
        return ("movie container port: the movie_codecs cases cover a part of the family; add this call to a "
                "tiny mkv or ogg sample run and compare the parsed fields")
    if re.match(r"VirtualAlloc", name):
        return ("heap primitive over the host's VirtualAlloc: not callable inside Unicorn; cover it with the "
                "hook-smoke run (docs/hooking.md), not an oracle case")
    if e["tests"] and oracle.entered.get(addr):
        return (f"named in {', '.join(e['tests'][:2])} (a stub list or a seed, or another binary than the one that "
                f"entered it: {', '.join(sorted(oracle.entered[addr])[:2])}); no test calls it: add a direct case")
    if e["tests"]:
        return (f"a test file names it ({', '.join(e['tests'][:3])}) but no run called it, even with the field and "
                "battle snapshots: check what gates the case")
    if oracle.entered.get(addr):
        return (f"the original reaches it as a callee in {', '.join(sorted(oracle.entered[addr])[:2])}; "
                "add a direct case beside it")
    if covered:
        top = ", ".join(b for b, _ in bins.most_common(2))
        return (f"extend the {mod} family: {len(covered)} of {len(sibs)} siblings are called "
                f"directly (in {top}); add this address to that table")
    return f"new test: no oracle binary calls any of the {len(sibs) + 1} hooks of ported/{mod}.rs"


def binary_stem(binary):
    """`vfx-1a2b3c` (a cargo test binary) -> `vfx`: the test file it was built from."""
    return re.sub(r"-[0-9a-f]{16}$", "", binary)


# a call whose name says it replaces the function (a recording stub) or seeds a generator is not a test
# of the address it carries
NOT_A_TEST_CALL = re.compile(r"stub|recorder|Xorshift|seed", re.I)


def enclosing_call(text, pos):
    """The name of the innermost call whose argument list holds `pos` ('' for none). Bare tuples are looked
    through (`f(a, &[(0x1, 2), (0x3, 4)])` names `f` for the second tuple); a `{` ends the search."""
    parens = braces = 0
    for i in range(pos - 1, max(pos - 4000, 0) - 1, -1):
        ch = text[i]
        if ch == ")":
            parens += 1
        elif ch == "}":
            braces += 1
        elif ch == "{":
            if braces == 0:
                return ""
            braces -= 1
        elif ch == "(":
            if parens:
                parens -= 1
                continue
            m = re.search(r"([A-Za-z_][A-Za-z0-9_]*)\s*$", text[:i])
            if m:
                return m.group(1)
    return ""


def thunk_evidence(addr, e, oracle):
    """The test file that calls `addr` through machine code it wrote (a thunk), or None.

    All three must hold: the original's code entered the address (E) in the binary built from that same
    test file; the file defines a `check_deep*` thunk writer; and it names the address somewhere other
    than a stub list or a generator seed (`r24_log_stubs(.., &[(0x0086_39e0, 2)])` replaces the function on
    both sides, it compares nothing)."""
    stems = {binary_stem(b) for b in oracle.entered.get(addr, ())}
    lit = re.compile(r"0x%04x_?%04x(?![0-9a-fA-F_])" % (addr >> 16, addr & 0xFFFF), re.I)
    for t in e["tests"]:
        if pathlib.PurePosixPath(t).stem not in stems:
            continue
        try:
            text = (TESTS / t).read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        if "fn check_deep" not in text:
            continue
        if any(not NOT_A_TEST_CALL.search(enclosing_call(text, m.start())) for m in lit.finditer(text)):
            return t
    return None


def status(addr, e, oracle):
    """How an address with no direct call stands: `thunk` (see `thunk_evidence`), `callee` (the original
    ran it, in some other function or binary), `named` (a test names it, no run reached it), `none`."""
    if oracle.entered.get(addr) and thunk_evidence(addr, e, oracle):
        return "thunk"
    if oracle.entered.get(addr):
        return "callee"
    return "named" if e["tests"] else "none"


def cmd_entries(_args):
    for a in sorted(load_hook_map()):
        print(f"{a:#010x}")


def cmd_report(args):
    hook_rows = load_hook_map()
    oracle = Oracle(args.oracle)
    play = read_play(args.play)
    ported = set(hook_rows)
    d = {a for a in ported if oracle.direct.get(a)}
    c = {a for a in ported if oracle.callback.get(a)}
    ent = {a for a in ported if oracle.entered.get(a)}
    refs = {a for a in ported if hook_rows[a]["tests"]}
    ran = {a for a in play if a in ported and play[a][1] > 0}
    out_of_map = {a for a in play if a not in ported and play[a][1] > 0}
    untested = sorted(ran - d, key=lambda a: -play[a][1])
    st = {a: status(a, hook_rows[a], oracle) for a in untested}
    strict = [a for a in untested if st[a] != "thunk"]

    def pct(n, m):
        return f"{n:,} ({100 * n / m:.1f}%)" if m else f"{n:,}"

    p = print
    p(f"- oracle test binaries seen: {len(oracle.bins)}")
    p(f"- ported hooks (ported! lines): {len(ported):,}")
    p(f"- called directly by an oracle test (D): {pct(len(d), len(ported))}")
    p(f"- called only as a harness callback (C, not D): {pct(len(c - d), len(ported))}")
    p(f"- entered as a callee inside the original (E, not D): {pct(len(ent - d), len(ported))}")
    p(f"- named by a test file as a literal (textual): {pct(len(refs), len(ported))}")
    p(f"- no D, no C, no E: {pct(len(ported - d - c - ent), len(ported))}")
    p(f"- ran in play: {pct(len(ran), len(ported))}; entered through the table but not a `ported!` line: {len(out_of_map):,}")
    p(f"- ran in play and have a D: {pct(len(ran & d), len(ran))}")
    p(f"- ran in play, no D: {pct(len(untested), len(ran))}; of those, E: {len([a for a in untested if a in ent])}, "
      f"textual reference but no D: {len([a for a in untested if a in refs])}, "
      f"none of D/E/text: {len([a for a in untested if a not in ent and a not in refs])}")
    p(f"- of those, by evidence: " + ", ".join(
        f"{k} {sum(1 for a in untested if st[a] == k)}" for k in ("thunk", "callee", "named", "none")))
    p(f"- strictly untested (no D, and not `thunk`): {len(strict)}")
    total = sum(play[a][1] for a in ran) or 1
    p(f"- play entries on ports with no D: {sum(play[a][1] for a in untested):,} of {total:,} "
      f"({100 * sum(play[a][1] for a in untested) / total:.1f}%)")
    p("")
    by_mod = defaultdict(lambda: [0, 0, 0, 0])
    for a in untested:
        m = by_mod[module_of(hook_rows[a])]
        m[0] += 1
        m[1] += play[a][1]
    for a in ran:
        by_mod[module_of(hook_rows[a])][2] += 1
    for a in ported:
        by_mod[module_of(hook_rows[a])][3] += 1
    p("| module (ported/NAME.rs) | hooks | ran in play | ran, no D | entries of those |")
    p("|---|---|---|---|---|")
    for m, (u, hits, r, n) in sorted(by_mod.items(), key=lambda kv: -kv[1][1])[: args.top]:
        if u:
            p(f"| {m} | {n} | {r} | {u} | {hits:,} |")
    if args.tsv:
        with open(args.tsv, "w", encoding="utf-8", newline="\n") as f:
            f.write("rank\taddress\tname\tplay_calls\tplay_runs\tmodule\tcrate\tport\toracle_E\ttext_refs\tnote\n")
            for i, a in enumerate(strict, 1):
                e = hook_rows[a]
                nm, calls, runs = play[a]
                f.write("\t".join([
                    str(i), f"{a:#010x}", e["name"], str(calls), str(runs), module_of(e), crate_of(e),
                    e["port"], st[a], " ".join(e["tests"]),
                    note(a, e, hook_rows, oracle) if i <= args.notes else "",
                ]) + "\n")
    return untested, hook_rows, play


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("entries")
    r = sub.add_parser("report")
    r.add_argument("--oracle", nargs="+", required=True)
    r.add_argument("--play", nargs="+", required=True)
    r.add_argument("--tsv")
    r.add_argument("--top", type=int, default=25)
    r.add_argument("--notes", type=int, default=50)
    args = ap.parse_args()
    {"entries": cmd_entries, "report": cmd_report}[args.cmd](args)


if __name__ == "__main__":
    sys.exit(main())
