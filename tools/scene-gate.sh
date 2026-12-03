#!/bin/bash
# scene-gate.sh <scene> <run A> <run B>: the draw-diff gate of one scene
# (M4, docs/drawdiff.md "Scene gates"). A is the reference (the original),
# B the candidate; runs are folders under ${FFX_CAPTURES:-~/ffx-work/m4/captures}
# made by tools/scene-gate-capture.sh. Two checks, both against the
# scene's allow file crates/ffx-drawdiff/allow/gate/<scene>.txt (ALLOW=
# overrides it), plus allow/gate/rust.txt when B is an ffx-rust.exe capture
# (its folder holds ffx-rust.log: what differs by design, GDraw):
# - drawdiff: the scene streams (order, states, decoded constants, ring
#   bytes, texture and buffer keys);
# - tools/compare-captures.py: the hashes.txt records (target and back
#   buffer contents, held scene inputs), with the allow file's noise; left
#   out (and said so, in the verdict line too) when a run has none
#   (ffx-rust.exe's captures).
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
[ $# -ge 3 ] || { sed -n '2,22p' "$0"; exit 2; }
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
    "$DRAWDIFF" "$c/$a/$cap" "$c/$b/$cap" "${allows[@]}" --limit "${LIMIT:-2}" > "$out/$cap.txt" 2>&1 || bad=1
    grep -E "^frame|^  (missing|extra|changed|moved) |^    |^result|^error" "$out/$cap.txt" | head -"${LINES_MAX:-30}"
done
# ffx-rust's captures (scene-gate-capture.sh ... rust) carry no hashes.txt
# (target contents need GPU read-backs): drawdiff alone then
hashes=1
for cap in "${caps[@]}"; do
    [ -f "$c/$a/$cap/hashes.txt" ] && [ -f "$c/$b/$cap/hashes.txt" ] || hashes=""
done
if [ -n "$hashes" ]; then
    "${FFX_PYTHON:-python3}" -I "$repo/tools/compare-captures.py" "$c/$a" "$c/$b" --allow "$allow" "${caps[@]}" || bad=1
else
    echo "=== no hashes.txt in both runs (an ffx-rust capture): target and back buffer hashes not compared"
fi
# What an ffx-rust verdict leaves unchecked (allow/gate/rust.txt):
# vertex buffers whose original ring is out of bounds in the hook's copy
# (not in the capture at all), and GDraw's missing depth-stencil clears, of
# which a capture may lack MAX_MISSING_CLEAR_DEPTH (2) a frame and no more
oob=0
if [ -f "$c/$b/ffx-rust.log" ]; then
    for cap in "${caps[@]}"; do
        "$DRAWDIFF" "$c/$a/$cap" "$c/$b/$cap" "${allows[@]}" --show-allowed --limit 1000000 > "$out/$cap.all" 2>&1
        oob=$((oob + $(grep -cE "ring out of bounds.*\[allowed:" "$out/$cap.all")))
        worst="$(awk '/^frame /{n=0} /missing +A#[0-9]+ clear-depth.*\[allowed:/{n++; if (n>m) m=n} END{print m+0}' "$out/$cap.all")"
        if [ "$worst" -gt "${MAX_MISSING_CLEAR_DEPTH:-2}" ]; then
            echo "$cap: $worst missing depth-stencil clears in a frame, more than the ${MAX_MISSING_CLEAR_DEPTH:-2} GDraw's (rust.txt)"
            bad=1
        fi
    done
fi
rm -rf "$out"
note=""
[ -z "$hashes" ] && note="draw stream only, target and back buffer hashes not compared"
[ "$oob" -gt 0 ] && note="${note:+$note; }$oob vertex-buffer fields not compared (the original's ring is out of bounds)"
verdict=PASS
[ $bad = 0 ] || verdict=FAIL
echo "gate $scene $a $b: $verdict${note:+ ($note)}"
exit $bad
