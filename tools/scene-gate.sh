#!/bin/bash
# scene-gate.sh <scene> <run A> <run B>: the draw-diff gate of one scene
# (M4, docs/drawdiff.md "Scene gates"). A is the reference (the original),
# B the candidate; runs are folders under ${FFX_CAPTURES:-~/ffx-work/m4/captures}
# made by tools/scene-gate-capture.sh. Two checks, both against the
# scene's allow file crates/ffx-drawdiff/allow/gate/<scene>.txt (ALLOW=
# overrides it) and its tolerance file allow/gate/<scene>.tolerances.txt
# (`ulp <n>` rules: a bound, not a free pass), plus allow/gate/rust.txt when B
# is an ffx-rust.exe capture (its folder holds ffx-rust.log: what differs by
# design, GDraw):
# - drawdiff: the scene streams (order, states, decoded constants, ring
#   bytes, texture and buffer keys);
# - tools/compare-captures.py: the hashes.txt records (target and back
#   buffer contents, held scene inputs), with the allow file's noise; left
#   out (and said so, in the verdict line: "PASS (draw stream only)") when
#   a run has none (a replay whose gfxcapture line has no `hash`).
# Scenes: bsil0000, bsil0300 (replay besaid), kami0100 (replay kami),
# ui-menu, ui-dialogue, fx-magic, fx-overdrive (replays draw-ui-menu, draw-ui-dialogue,
# draw-fx-magic, draw-fx-overdrive; allow files hold only what a run showed),
# menu (replay deck), battle (replay battle), draw-field (fw-101, fw-459, besaid-101; as
# ~/ffx-work/m4/draw-field-gate.sh). References (original code, current
# harness pins and the cloth order): dg-<replay>-s1 (docs/drawdiff.md,
# "Scene gates"). Exit 0 when both pass, 3 when two battle runs loaded in other
# update counts (rerun).
set -u
repo="$(cd "$(dirname "$0")/.." && pwd)"
. "$repo/tools/scene-gate-lib.sh"
[ $# -ge 3 ] || { sed -n '2,24p' "$0"; exit 2; }
scene="$1"; a="$2"; b="$3"
case "$scene" in
    draw-field) caps=(fw-101 fw-459 besaid-101) ;;
    bsil0000 | bsil0300 | kami0100 | menu | battle) caps=("$scene") ;;
    ui-menu) caps=(menu-main menu-items menu-esc) ;;
    ui-dialogue) caps=(title choice) ;;
    fx-magic) caps=(battle-magic-1 battle-magic-2 battle-magic-3) ;;
    fx-overdrive) caps=(battle-overdrive-2 battle-overdrive-3 battle-overdrive-4 battle-overdrive-6 battle-overdrive-7) ;;
    *) echo "unknown scene $scene" >&2; exit 2 ;;
esac
c="${FFX_CAPTURES:-$HOME/ffx-work/m4/captures}"
allow="${ALLOW:-$repo/crates/ffx-drawdiff/allow/gate/$scene.txt}"
[ -f "$allow" ] || { echo "no allow file $allow" >&2; exit 2; }
allows=(--allow "$allow")
# a scene's tolerance file (allow/gate/<scene>.tolerances.txt: `ulp <n>` rules
# for what rounds differently between two runs, with a bound) goes to drawdiff
# as --tolerances; allow files hold no `ulp` rules
tol="$repo/crates/ffx-drawdiff/allow/gate/$scene.tolerances.txt"
tols=()
[ -f "$tol" ] && tols=(--tolerances "$tol")
if [ -f "$c/$b/ffx-rust.log" ]; then
    allows+=(--allow "$repo/crates/ffx-drawdiff/allow/gate/rust.txt")
    echo "B is an ffx-rust capture: allow/gate/rust.txt too"
fi
[ -x "${DRAWDIFF:-}" ] || DRAWDIFF="${CARGO_TARGET_DIR:-$repo/target}/release/drawdiff"
[ -x "$DRAWDIFF" ] || { [ -x "$DRAWDIFF.exe" ] && DRAWDIFF="$DRAWDIFF.exe"; } ||
    (cd "$repo" && cargo build -q --release -p ffx-drawdiff) || exit 2
# battle: the load's length (updates from `wait 10` to the phase byte)
# must match, or the runs show other moments of the intro
if [ "$scene" = battle ]; then
    load() {
        awk '/^wait 10 -> /{w=$NF} /^waitfor 0x0112a8e0:1 01 /{print $NF - w; exit}' "$c/$1/replay.out" 2>/dev/null
    }
    la="$(load "$a")"; lb="$(load "$b")"
    echo "battle load: $a ${la:-?} updates, $b ${lb:-?}"
    if [ -z "$la" ] || [ "$la" != "$lb" ]; then
        echo "gate $scene $a $b: NOT COMPARABLE (the battle loads took other update counts: rerun one)"
        exit 3
    fi
fi
out="$(mktemp -d)"
bad=0
for cap in "${caps[@]}"; do
    echo "=== $cap"
    "$DRAWDIFF" "$c/$a/$cap" "$c/$b/$cap" "${allows[@]}" "${tols[@]}" --limit "${LIMIT:-2}" > "$out/$cap.txt" 2>&1 || bad=1
    grep -E "^frame|^  (missing|extra|changed|moved) |^    |^result|^error" "$out/$cap.txt" | head -"${LINES_MAX:-30}"
done
# every allowed difference of each capture (`--show-allowed`), the tolerance's
# rules as allow rules (tolerance_as_allow): what the hash step reads (the first
# draw of a frame with an allowed difference) and the clear count below.
# The runs above hold the bounds; this one only lists.
allows_all=("${allows[@]}")
if [ -f "$tol" ]; then
    tolerance_as_allow "$tol" "$out/tolerances.as-allow.txt"
    allows_all+=(--allow "$out/tolerances.as-allow.txt")
fi
for cap in "${caps[@]}"; do
    "$DRAWDIFF" "$c/$a/$cap" "$c/$b/$cap" "${allows_all[@]}" --show-allowed --limit 1000000 > "$out/$cap.all" 2>&1
done
# hashes.txt: a hash-mode capture of either program writes one (ffx-rust.exe's
# holds `frame`, `t` and `p` lines only: compare-captures.py compares what both
# have); a run without one (its replay's gfxcapture line has no `hash`) leaves
# the hash step out, and the verdict says "draw stream only"
hashes=1
unchecked=0
follow=0
equal=0
for cap in "${caps[@]}"; do
    [ -f "$c/$a/$cap/hashes.txt" ] && [ -f "$c/$b/$cap/hashes.txt" ] || hashes=""
done
if [ -n "$hashes" ]; then
    # per capture: a `[scene]` section of an allow file applies to its scene
    # only (the one drawdiff printed); REF2 (a second run of A) marks the
    # target hashes the two originals disagree on as unchecked
    cmp_allows=(--allow "$allow")
    # a tolerated ring slot (tolerance_as_allow: `resource ... field=vb<n>`)
    # is left out of the hash lines as an allowed one is (its bound holds
    # in the drawdiff run above); only those lines, so no `any` rule drops
    # a shader here
    if [ -f "$out/tolerances.as-allow.txt" ]; then
        grep -E '^(\[|resource )' "$out/tolerances.as-allow.txt" > "$out/tolerances.rings.txt"
        grep -q '^resource ' "$out/tolerances.rings.txt" && cmp_allows+=(--allow "$out/tolerances.rings.txt")
    fi
    [ -f "$c/$b/ffx-rust.log" ] && cmp_allows+=(--allow "$repo/crates/ffx-drawdiff/allow/gate/rust.txt")
    for cap in "${caps[@]}"; do
        scene_of="$(grep -m1 -oE '\(scene [A-Za-z0-9_-]+\)' "$out/$cap.txt" | head -1 | sed -E 's/^.scene ([A-Za-z0-9_-]+).$/\1/')"
        extra=(--noisy-from "$out/$cap.all")
        [ -n "$scene_of" ] && extra+=(--scene "$scene_of")
        [ -n "${REF2:-}" ] && extra+=(--noise-run "$c/$REF2")
        "${FFX_PYTHON:-python3}" -I "$repo/tools/compare-captures.py" "$c/$a" "$c/$b" "${cmp_allows[@]}" "${extra[@]}" "$cap" > "$out/$cap.hash" 2>&1 || bad=1
        cat "$out/$cap.hash"
        equal=$((equal + $(sed -nE 's/^== [^:]*: .*differences[^;]*; ([0-9]+) target hashes equal.*/\1/p' "$out/$cap.hash" | awk '{n += $1} END {print n + 0}')))
        follow=$((follow + $(sed -nE 's/^== [^:]*: .*; ([0-9]+) target hashes follow.*/\1/p' "$out/$cap.hash" | awk '{n += $1} END {print n + 0}')))
        unchecked=$((unchecked + $(awk '{for (i = 1; i < NF; i++) if ($(i + 1) == "unchecked:") n += $(i)} END {print n + 0}' "$out/$cap.hash")))
    done
else
    echo "=== no hashes.txt in both runs: target and back buffer hashes not compared (the capture's replay needs \`hash\` in its gfxcapture line, in the original run and the rust run)"
fi
# What an ffx-rust verdict leaves unchecked (allow/gate/rust.txt):
# vertex buffers whose original ring is out of bounds in the hook's copy
# (not in the capture at all), and GDraw's missing depth-stencil clears. Those
# are counted exactly (gdraw_clears, missing_clears in tools/scene-gate-lib.sh):
# every frame of bsil0300, besaid-101 and menu-esc lacks the pair
# (target 16/17 or 2/3: f44 and f45), every frame of any other capture lacks
# none. Too few or other clears fail too. There is no override.
oob=0
if [ -f "$c/$b/ffx-rust.log" ]; then
    for cap in "${caps[@]}"; do
        oob=$((oob + $(grep -cE "ring out of bounds.*\[allowed:" "$out/$cap.all")))
        res="$(missing_clears "$(gdraw_clears "$cap")" "$out/$cap.all")"
        if [ "$res" != ok ]; then
            echo "$cap: GDraw's missing depth-stencil clears are not what $(gdraw_clears "$cap") pair(s) a frame say (rust.txt): $res"
            bad=1
        fi
    done
fi
rm -rf "$out"
note=""
[ -z "$hashes" ] && note="draw stream only"
[ -n "$hashes" ] && note="${note:+$note; }$equal target and back buffer hashes equal"
[ "$follow" -gt 0 ] && note="${note:+$note; }$follow target hashes follow a draw with an allowed difference (they differ or not, the allowed difference explains it)"
[ "$unchecked" -gt 0 ] && note="${note:+$note; }$unchecked target hashes not checked (original-run noise, or listed #@ target in an allow file)"
[ "$oob" -gt 0 ] && note="${note:+$note; }$oob vertex-buffer fields not compared (the original's ring is out of bounds)"
verdict=PASS
[ $bad = 0 ] || verdict=FAIL
echo "gate $scene $a $b: $verdict${note:+ ($note)}"
exit $bad
