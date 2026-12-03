#!/bin/bash
# gate-selftest.sh: the gate scripts' own logic on small fixture files, no
# captures and no game: tools/scene-gate-lib.sh (the missing depth-stencil
# clear count, the tolerance rules as allow rules) and tools/compare-captures.py
# (hash records: equal, different, listed `#@ target`, following an allowed
# draw, the second original run, `any vs=`, `[scene]` sections). Prints one
# line per case and the count of failures; exit 1 when one fails.
#   tools/gate-selftest.sh            (FFX_PYTHON=python on Windows)
set -u
repo="$(cd "$(dirname "$0")/.." && pwd)"
. "$repo/tools/scene-gate-lib.sh"
py="${FFX_PYTHON:-python3}"
t="$(mktemp -d)"
trap 'rm -rf "$t"' EXIT
fails=0
check() { # check <name> <want> <got>
    if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: want [$2] got [$3]"; fails=$((fails + 1)); fi
}

# --- missing_clears: drawdiff --show-allowed lines as the real output has them
f44='  missing  A#0141 clear-depth target16 1280x720 f44 view [45, 3, 0, 0, 0, 0]  [allowed: rust.txt:19]'
f45='  missing  A#0142 clear-depth target17 1280x720 f45  [allowed: rust.txt:19]'
other='  missing  A#0143 clear-depth target18 640x360 f44  [allowed: rust.txt:19]'
draw='  missing  A#0001 draw Indexed count 6 vs 3ed98be438f1788c ps 89e9824ca0aad4a2  [allowed: rust.txt:20]'
unallowed='  missing  A#0142 clear-depth target17 1280x720 f45'
frame() { printf 'frame %s (scene bsil0300): A 195 items, B 141 items; 141 pairs, 141 equal\n' "$1"; }
mk() { # mk <file> then frames as "frame-number line..." groups separated by ---
    local file="$1"; shift
    : > "$file"
    local n=0
    for grp in "$@"; do
        frame "$n" >> "$file"
        [ -n "$grp" ] && printf '%s\n' "$grp" >> "$file"
        n=$((n + 1))
    done
}
pair="$f44"$'\n'"$f45"
mk "$t/two" "$pair" "$pair" "$pair"
check "clears: two a frame, wanted" ok "$(missing_clears 1 "$t/two")"
check "clears: two a frame, none wanted" "3 of 3 frames: frame 0: 1 f44, 1 f45, 0 other, wanted 0 and 0" "$(missing_clears 0 "$t/two")"
mk "$t/lack" "$pair" "$f44" "$pair"
check "clears: one frame lacks the f45 clear" "1 of 3 frames: frame 1: 1 f44, 0 f45, 0 other, wanted 1 and 1" "$(missing_clears 1 "$t/lack")"
mk "$t/none" "" "" ""
check "clears: none at all, two wanted (the upper bound alone passed this)" "3 of 3 frames: frame 0: 0 f44, 0 f45, 0 other, wanted 1 and 1" "$(missing_clears 1 "$t/none")"
check "clears: none at all, none wanted" ok "$(missing_clears 0 "$t/none")"
mk "$t/three" "$pair"$'\n'"$f44" "$pair"
check "clears: a third clear" "1 of 2 frames: frame 0: 2 f44, 1 f45, 0 other, wanted 1 and 1" "$(missing_clears 1 "$t/three")"
mk "$t/wrong" "$f44"$'\n'"$other" "$pair"
check "clears: the wrong two (another size)" "1 of 2 frames: frame 0: 1 f44, 0 f45, 1 other, wanted 1 and 1" "$(missing_clears 1 "$t/wrong")"
mk "$t/draws" "$pair"$'\n'"$draw"$'\n'"$unallowed"
check "clears: other missing items and unallowed ones are not counted" ok "$(missing_clears 1 "$t/draws")"
: > "$t/empty"
check "clears: no frames" "no frames in the drawdiff output" "$(missing_clears 0 "$t/empty")"
check "clears: table" "0 1 1 1 0 0" "$(for c in bsil0000 bsil0300 besaid-101 menu-esc battle-magic-1 title; do gdraw_clears $c; done | tr '\n' ' ' | sed 's/ $//')"

# --- tolerance_as_allow
cat > "$t/tol" <<'EOT'
# comment
[*]
ulp 8 var=scene field=*.cb0.scene.GlobalTime cause: clock
ulp   320000000 var=ffxLcMatrix field=*.ffxLcMatrix[3].* cause: junk
ulp 16 kind=draw vs=bb9bf1c768e1480f field=vb5 cause: cloth
EOT
tolerance_as_allow "$t/tol" "$t/as-allow"
check "tolerance as allow: rules (a ring slot's as resource)" "any var=scene field=*.cb0.scene.GlobalTime cause: clock|any var=ffxLcMatrix field=*.ffxLcMatrix[3].* cause: junk|resource kind=draw vs=bb9bf1c768e1480f field=vb5 cause: cloth" "$(grep -v '^[#\[]' "$t/as-allow" | tr '\n' '|' | sed 's/|$//')"
check "tolerance as allow: header lines stay" "# comment|[*]" "$(grep '^[#\[]' "$t/as-allow" | tr '\n' '|' | sed 's/|$//')"

# --- compare-captures.py: A is an original hash-mode capture, B an ffx-rust one
# (frame, t and p lines only)
mkrun() { # mkrun <dir> <t1 hash> <t2 hash> <p hash> [d-line vs]
    mkdir -p "$1/cap"
    {
        echo "frame 0"
        echo "d 1 Indexed n6 i1 s0 b0 f0 t4 vs ${5:-aaaa000000000000} ps bbbb000000000000 il 1 vb 0:8:1,"
        echo "t 1 backbuffer $2"
        echo "t 1 1280x720f44b48#0 $3"
        echo "d 2 Indexed n6 i1 s0 b0 f0 t4 vs cccc000000000000 ps dddd000000000000 il 1 vb 0:8:1,"
        echo "t 2 backbuffer 7777"
        echo "p backbuffer $4"
    } > "$1/cap/hashes.txt"
}
strip_d() { grep -v '^d ' "$1/cap/hashes.txt" > "$1/cap/h.tmp" && mv "$1/cap/h.tmp" "$1/cap/hashes.txt"; }
mkrun "$t/A" 1111 2222 3333
mkrun "$t/B" 1111 2222 3333; strip_d "$t/B"
mkrun "$t/Bdiff" 1111 9999 3333; strip_d "$t/Bdiff"
mkrun "$t/A2" 1111 2223 3333
echo '[*]' > "$t/none.txt"
run() { "$py" -I "$repo/tools/compare-captures.py" "$@" 2>&1; }

out="$(run "$t/A" "$t/B" --allow "$t/none.txt" cap)"; st=$?
check "hashes: equal, counted (2 t lines, 1 more t, 1 p)" "4 0" "$(echo "$out" | sed -nE 's/^== cap: 0 differences beyond the noise; ([0-9]+) target hashes equal; ([0-9]+) target hashes follow.*/\1 \2/p')"
check "hashes: equal, exit" 0 "$st"
out="$(run "$t/A" "$t/Bdiff" --allow "$t/none.txt" cap)"; st=$?
check "hashes: one differs, exit" 1 "$st"
check "hashes: one differs, reported" "1" "$(echo "$out" | sed -nE 's/^== cap: ([0-9]+) differences.*/\1/p')"

printf '[*]\n#@ target draw=1 role=1280x720f44b48 cause: GDraw leftovers\n' > "$t/listed.txt"
out="$(run "$t/A" "$t/Bdiff" --allow "$t/listed.txt" cap)"; st=$?
check "hashes: a listed #@ target is not a difference, exit" 0 "$st"
check "hashes: a listed #@ target is counted unchecked" "1" "$(echo "$out" | sed -nE 's/.*; ([0-9]+) unchecked:.*/\1/p')"
printf '[other]\n#@ target draw=1 role=1280x720f44b48 cause: other scene\n' > "$t/listed-other.txt"
out="$(run "$t/A" "$t/Bdiff" --allow "$t/listed-other.txt" --scene cap cap)"; st=$?
check "hashes: another scene's #@ target does not apply, exit" 1 "$st"
out="$(run "$t/A" "$t/Bdiff" --allow "$t/listed-other.txt" --scene other cap)"; st=$?
check "hashes: its own scene's #@ target applies, exit" 0 "$st"

# the second original run: another hash at the same place marks it unchecked
out="$(run "$t/A" "$t/Bdiff" --allow "$t/none.txt" --noise-run "$t/A2" cap)"; st=$?
check "hashes: the two originals disagree, exit" 0 "$st"
check "hashes: the two originals disagree, unchecked" "1" "$(echo "$out" | sed -nE 's/.*; ([0-9]+) unchecked:.*/\1/p')"
out="$(run "$t/A" "$t/Bdiff" --allow "$t/none.txt" --noise-run "$t/A" cap)"; st=$?
check "hashes: the second original agrees with the first, exit" 1 "$st"

# a hash after a draw of A with an allowed difference (drawdiff --show-allowed:
# `changed A#n`, then an `[allowed:` line) follows it; one before it does not
printf 'frame 0 (scene s): A 5 items, B 5 items; 5 pairs, 4 equal\n  changed  A#0001 B#0001 draw Indexed count 6 vs cccc000000000000 ps dddd000000000000\n    constant vs.cb0.scene.GlobalTime: 1 | 2, 1 ulp  [allowed: x:1]\n' > "$t/shown1"
printf 'frame 0 (scene s): A 5 items, B 5 items; 5 pairs, 4 equal\n  changed  A#0000 B#0000 draw Indexed count 6 vs aaaa000000000000 ps bbbb000000000000\n    constant vs.cb0.scene.GlobalTime: 1 | 2, 1 ulp  [allowed: x:1]\n' > "$t/shown0"
mkrun "$t/Blate" 1111 2222 3333; strip_d "$t/Blate"
sed -i 's/^p backbuffer 3333$/p backbuffer 4444/' "$t/Blate/cap/hashes.txt"
out="$(run "$t/A" "$t/Blate" --allow "$t/none.txt" --noisy-from "$t/shown1" cap)"; st=$?
check "hashes: the back buffer after a noisy draw follows, exit" 0 "$st"
check "hashes: the back buffer after a noisy draw follows, counted" "1" "$(echo "$out" | sed -nE 's/.*; ([0-9]+) target hashes follow.*/\1/p')"
mkrun "$t/Bearly" 9999 2222 3333; strip_d "$t/Bearly"
out="$(run "$t/A" "$t/Bearly" --allow "$t/none.txt" --noisy-from "$t/shown1" cap)"; st=$?
check "hashes: a hash before the first noisy draw does not follow, exit" 1 "$st"
out="$(run "$t/A" "$t/Bearly" --allow "$t/none.txt" --noisy-from "$t/shown0" cap)"; st=$?
check "hashes: the same hash after an earlier noisy draw follows, exit" 0 "$st"
out="$(run "$t/A" "$t/Bdiff" --allow "$t/none.txt" --noisy-from "$t/empty" cap)"; st=$?
check "hashes: with no allowed draw nothing follows, exit" 1 "$st"

# `any vs=`: that shader's draws and the hashes after them leave both sides
printf '[*]\nany vs=aaaa000000000000 cause: noisy shader\n' > "$t/any.txt"
mkrun "$t/Bany" 5555 6666 7778; strip_d "$t/Bany"
out="$(run "$t/A" "$t/Bany" --allow "$t/any.txt" cap)"; st=$?
check "hashes: every hash after a dropped shader's draw is dropped, exit" 0 "$st"
printf '[other]\nany vs=aaaa000000000000 cause: noisy shader of another scene\n' > "$t/any-other.txt"
out="$(run "$t/A" "$t/Bany" --allow "$t/any-other.txt" --scene cap cap)"; st=$?
check "hashes: an entry of another scene's section does not apply, exit" 1 "$st"

echo "gate-selftest: $fails failed"
[ "$fails" = 0 ]
