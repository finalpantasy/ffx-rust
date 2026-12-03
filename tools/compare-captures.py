#!/usr/bin/env python3
"""Compares the hash records (hashes.txt) of two hash-mode gfxcaptures.

drawdiff compares the scene streams (order, states, decoded constants,
texture and ring keys); this compares what hash-mode streams carry only as
hashes in hashes.txt: render target and back buffer contents (`t`, `p`),
the held scene inputs (`held`), the files opened, and every draw line's
fields except the constant windows (`cb`, which drawdiff decodes).

    python3 -I tools/compare-captures.py <run A> <run B> --allow <file> [capture...] [-v]

Runs are folders of captures (`~/ffx-work/m4/captures/<run>/<capture>`);
docs/drawdiff.md, "Scene gates". Lines are compared in order, field by
field. frames.txt (tags, render-thread samples) is not compared: it races
the main thread.

The noise comes from the scene's drawdiff allow file, so one file holds
every allowance with its cause:
- `any vs=<hash>`: that shader's draws are dropped, with the target lines
  (t, c, z, x, xr) of targets only they draw into, and every target hash
  (t, p) after its first draw in a frame (what it draws is composed into
  later targets);
- `resource vs=<hash> field=vb<n>`: that draw's vertex slot n;
- `resource vs=<hash> field=ps.srv<n>` (or vs.srv<n>): that draw's
  texture slot n;
- constant rules: constant windows are skipped here anyway.
Other rules (state, missing, extra, moved) have no counterpart in the
hash text and are ignored here: drawdiff applies them.
A target or back buffer hash that differs after a draw with an allowed
difference is reported as "follows" and not counted.
"""
import difflib
import os
import re
import sys


class Noise:
    """The allowances of the allow files for one scene: a `[scene]` section
    applies to that scene only (`scene` None: every section does), `[*]` and
    lines before any section to all."""

    def __init__(self, paths, scene=None):
        self.drop_vs = set()
        self.vb = {}   # vs -> {slot}
        self.srv = {}  # vs -> {"p1", "v0", ...}
        self.targets = set()  # (draw, role): `#@ target` lines
        for path in paths:
            self.read(path, scene)

    def read(self, path, scene):
        section = '*'
        for raw in open(path):
            if raw.startswith('#@ target ') and (section == '*' or scene is None or section == scene):
                # a comment to drawdiff: this target's hash cannot match
                # (the cause is on the line): `#@ target draw=N role=R cause: ...`
                sel = dict(w.split('=', 1) for w in raw.split(' cause:', 1)[0].split()[2:] if '=' in w)
                self.targets.add((sel.get('draw'), sel.get('role')))
                continue
            line = raw.split('#', 1)[0].strip()
            if line.startswith('['):
                section = line.strip('[]')
                continue
            if not line or not (section == '*' or scene is None or section == scene):
                continue
            words = line.split(' cause:', 1)[0].split()
            sel = dict(w.split('=', 1) for w in words[1:] if '=' in w)
            vs = sel.get('vs')
            if not vs:
                continue
            if words[0] == 'any':
                self.drop_vs.add(vs)
            elif words[0] == 'resource':
                f = sel.get('field', '')
                m = re.fullmatch(r'vb(\d+)', f)
                if m:
                    self.vb.setdefault(vs, set()).add(m.group(1))
                m = re.fullmatch(r'(ps|vs)\.srv(\d+)', f)
                if m:
                    self.srv.setdefault(vs, set()).add(m.group(1)[0] + m.group(2))


def fields(line):
    """{name: value} of a d line (name = the token before the value)."""
    w = line.split(' ')
    out = {'head': ' '.join(w[:9])}
    i = 9
    while i < len(w) - 1:
        out[w[i]] = w[i + 1]
        i += 2
    return out


def drop_shaders(lines, drop):
    """The lines without the dropped shaders' draws and their targets' lines."""
    if not drop:
        return lines
    frames, cur = [], []
    for line in lines:
        if line.startswith('frame ') and cur:
            frames.append(cur)
            cur = []
        cur.append(line)
    frames.append(cur)
    out = []
    for fr in frames:
        mine, other = set(), set()
        for line in fr:
            if line.startswith('d '):
                f = fields(line)
                roles = {r.split(':', 1)[1] for r in f.get('rt', '').split(',') if ':' in r}
                (mine if f.get('vs') in drop else other).update(roles)
        only = mine - other
        started = False
        for line in fr:
            w = line.split(' ')
            if w[0] == 'd' and fields(line).get('vs') in drop:
                started = True
                continue
            if w[0] in ('t', 'p') and started:
                continue
            if w[0] in ('c', 'z', 'xr') and len(w) > 1 and w[1] in only:
                continue
            if w[0] == 't' and len(w) > 2 and w[2] in only:
                continue
            if w[0] == 'x' and len(w) > 2 and (w[1] in only or w[2] in only):
                continue
            out.append(line)
    return out


def without(value, prefixes):
    return [x for x in value.split(',') if not any(x.startswith(p + ':') for p in prefixes)]


def noisy_draw(a, b, noise):
    """The differing fields of two d lines, minus the allowed noise."""
    fa, fb = fields(a), fields(b)
    vs = fa.get('vs')
    bad = []
    for k in sorted(set(fa) | set(fb)):
        if fa.get(k) == fb.get(k) or k == 'cb':
            continue
        if k == 'vb' and vs in noise.vb:
            if without(fa[k], noise.vb[vs]) == without(fb.get(k, ''), noise.vb[vs]):
                continue
        if k == 'srv' and vs in noise.srv:
            if without(fa[k], noise.srv[vs]) == without(fb.get(k, ''), noise.srv[vs]):
                continue
        bad.append(k)
    return bad


def key(line):
    """What two lines must share to be paired: a draw's head and shaders,
    a target line without its hash."""
    w = line.split(' ')
    if w[0] == 'd':
        f = fields(line)
        return ('d', f['head'].split(' ', 2)[2], f.get('vs'), f.get('ps'))
    if w[0] in ('t', 'p'):
        return tuple(w[:-1])
    return tuple(w)


def split_frames(lines):
    out = []
    for line in lines:
        if line.startswith('frame ') or not out:
            out.append([])
        out[-1].append(line)
    return out


def targets_only(lines):
    """The `frame`, `t` and `p` lines, a `t` line's role without the hook's
    `#n` (which counts every earlier use of that description)."""
    out = []
    for line in lines:
        w = line.split(' ')
        if w[0] == 't' and len(w) > 3:
            w[2] = re.sub(r'#[0-9]+$', '', w[2])
            out.append(' '.join(w))
        elif w[0] in ('frame', 'p'):
            out.append(line)
    return out


def hashless(line):
    return line.rsplit(' ', 1)[0] if line[0] in 'tp' else line


def without_dropped(full, kept, other):
    """`other` (one frame of B) minus the lines A's noisy shaders took out
    of `full` (one frame of A): by key, not by hash."""
    gone = {}
    for x in full:
        gone[hashless(x)] = gone.get(hashless(x), 0) + 1
    for x in kept:
        gone[hashless(x)] -= 1
    out = []
    for y in other:
        k = hashless(y)
        if not y.startswith('frame ') and gone.get(k, 0) > 0:
            gone[k] -= 1
            continue
        out.append(y)
    return out


UNSTABLE = [0]
EQUAL = [0]


def unstable(kept, other, noise):
    """(frame, index) of the `t` and `p` lines of A (`kept`: one list a
    frame) where the second original run `other`, filtered the same way, has
    another hash: no comparison with the port can tell there."""
    lo = split_frames(targets_only(drop_shaders(open(other).read().splitlines(), noise.drop_vs)))
    out = set()
    for f, (x, y) in enumerate(zip(kept, lo)):
        if len(x) != len(y):
            continue
        for i, (u, v) in enumerate(zip(x, y)):
            if u != v and u[0] in 'tp' and hashless(u) == hashless(v):
                out.add((f, i))
    return out


def first_noisy_draws(shown, text_a):
    """{frame: the number of the first draw of A with an allowed difference}
    from drawdiff's `--show-allowed` output (`changed A#n` items with an
    `[allowed:` line; n counts A's draws, clears and copies from 0)."""
    frames = split_frames(text_a)
    out, frame, item = {}, -1, None
    for line in open(shown).read().splitlines():
        m = re.match(r'frame (\d+) ', line)
        if m:
            frame, item = int(m.group(1)), None
            continue
        m = re.match(r'\s+(?:changed|moved)\s+A#(\d+) ', line)
        if m:
            item = int(m.group(1))
            continue
        if item is not None and '[allowed:' in line and frame not in out and frame < len(frames):
            kinds = [x.split(' ', 1)[0] for x in frames[frame] if x.split(' ', 1)[0] in ('d', 'c', 'z', 'x')]
            out[frame] = sum(1 for k in kinds[:item + 1] if k == 'd')
            item = None
    return out


def compare(a, b, noise, verbose, other=None, shown=None):
    text_a = open(a).read().splitlines()
    la = drop_shaders(text_a, noise.drop_vs)
    lb = open(b).read().splitlines()
    if not any(x.startswith('d ') for x in lb):
        # ffx-rust.exe's hashes.txt (crates/ffx-host/src/gfx/gate.rs): only
        # `frame`, `t` and `p` lines. Draws, clears, copies and the held
        # scene inputs are the stream's (drawdiff). What A's noisy shaders
        # take out of A is taken out of B by key.
        full = split_frames(targets_only(text_a))
        kept = split_frames(targets_only(la))
        lbf = split_frames(targets_only(lb))
        if not (len(full) == len(kept) == len(lbf)):
            return [f'{len(kept)} against {len(lbf)} frames'], 0
        lb = [x for f, k, o in zip(full, kept, lbf) for x in without_dropped(f, k, o)]
        la = [x for f in kept for x in f]
        skip = unstable(kept, other, noise) if other else set()
        noisy_at = first_noisy_draws(shown, text_a) if shown else {}
    else:
        skip = set()
        noisy_at = {}
        lb = drop_shaders(lb, noise.drop_vs)
    fa, fb = split_frames(la), split_frames(lb)
    if len(fa) != len(fb):
        return [f'{len(fa)} against {len(fb)} frames'], 0
    bad, follows = [], 0
    for f, (xa, xb) in enumerate(zip(fa, fb)):
        r = compare_frame(xa, xb, noise, verbose, {i for g, i in skip if g == f}, noisy_at.get(f))
        bad += r[0]
        follows += r[1]
    return bad, follows


def compare_frame(la, lb, noise, verbose, skip=frozenset(), noisy_from=None):
    listed = noise.targets
    ka, kb = [key(x) for x in la], [key(x) for x in lb]
    bad, follows = [], 0
    noisy = False
    for op, i1, i2, j1, j2 in difflib.SequenceMatcher(None, ka, kb, autojunk=False).get_opcodes():
        if op != 'equal':
            for x in la[i1:i2]:
                bad.append('only A: ' + x[:160])
            for y in lb[j1:j2]:
                bad.append('only B: ' + y[:160])
            continue
        for n, (x, y) in enumerate(zip(la[i1:i2], lb[j1:j2])):
            if x == y:
                if x[0] in 'tp':
                    EQUAL[0] += 1
                continue
            kind = x.split(' ', 1)[0]
            w = x.split(' ')
            if i1 + n in skip or (w[0] == 't' and (w[1], w[2]) in listed):
                UNSTABLE[0] += 1
                continue
            if kind == 'd':
                diff = noisy_draw(x, y, noise)
                noisy = True
                if diff:
                    bad.append(f'{x[:40]}: {diff}')
                continue
            if kind in ('t', 'p') and noisy_from is not None and (
                    kind == 'p' or int(x.split(' ')[1]) >= noisy_from):
                # ffx-rust.exe's capture: a draw of A with an allowed
                # difference (drawdiff) came before this target hash
                follows += 1
                if verbose:
                    print('   follows:', x, '|', y.rsplit(' ', 1)[-1])
                continue
            if kind in ('t', 'p') and noisy:
                follows += 1
                if verbose:
                    print('   follows:', x, '|', y.rsplit(' ', 1)[-1])
                continue
            bad.append(f'{x[:200]} | {y[:200]}')
    return bad, follows


def main():
    argv = sys.argv[1:]
    verbose = '-v' in argv
    allows, scene, second, shown = [], None, None, None
    for flag in ('--allow', '--scene', '--noise-run', '--noisy-from'):
        while flag in argv:
            i = argv.index(flag)
            if flag == '--allow':
                allows.append(argv[i + 1])
            elif flag == '--scene':
                scene = argv[i + 1]
            elif flag == '--noisy-from':
                shown = argv[i + 1]
            else:
                second = argv[i + 1]
            del argv[i:i + 2]
    args = [a for a in argv if not a.startswith('-')]
    if len(args) < 3:
        print(__doc__)
        return 2
    noise = Noise(allows, scene)
    status = 0
    for cap in args[2:]:
        try:
            other = f'{second}/{cap}/hashes.txt' if second else None
            bad, follows = compare(f'{args[0]}/{cap}/hashes.txt', f'{args[1]}/{cap}/hashes.txt', noise, verbose, other, shown)
        except OSError as e:
            print(f'== {cap}: missing ({e})')
            status = 1
            continue
        print(f'== {cap}: {len(bad)} differences beyond the noise; {EQUAL[0]} target hashes equal; {follows} target hashes follow a noisy draw'
              + (f'; {UNSTABLE[0]} unchecked: the two original runs differ there, or the allow files list it (`#@ target`)' if UNSTABLE[0] else ''))
        UNSTABLE[0] = 0
        EQUAL[0] = 0
        for line in bad[:int(os.environ.get("LINES_MAX", "20"))]:
            print('  ' + line)
        if bad:
            status = 1
    return status


if __name__ == '__main__':
    sys.exit(main())
