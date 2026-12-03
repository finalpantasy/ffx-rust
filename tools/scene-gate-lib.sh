# Helpers of tools/scene-gate.sh, sourced by it and by tools/gate-selftest.sh
# (which runs them on fixture files). docs/drawdiff.md, "Scene gates".

# tolerance_as_allow <tolerances file> <out file>: the file's `ulp <n>` rules
# as `any` allow rules with the same selectors and cause (`resource` for a
# ring slot's, `field=vb<n>`, so that compare-captures.py, which gets this
# copy too, leaves out only that slot of the draw's hash line, as for an
# allowed ring, and not the shader's draws). drawdiff run with
# the tolerance drops a difference within <n> ulp without a trace; this copy,
# used WITHOUT the tolerance, lists those draws as allowed, which is how
# compare-captures.py finds the first draw of a frame whose constants differ
# (the hashes after it "follow"). The gate's own drawdiff run keeps the
# bound: a difference over it fails there.
tolerance_as_allow() {
    sed -E -e '/^ulp .* field=vb[0-9]+ /s/^ulp +[0-9]+ +/resource /'         -e 's/^ulp +[0-9]+ +/any /' "$1" > "$2"
}

# gdraw_clears <capture>: 1 when the original's frames of that capture hold
# GDraw's two depth-stencil clears (Iggy on the game's device, FFX.exe only;
# allow/gate/rust.txt), 0 when they hold none. The besaid replay's bsil0000
# capture holds none (g-besaid-orig, 2026-12-02: 0 clears in each of its 3
# frames, though rust.txt's [bsil0000] section covers them for draw-field's
# besaid-101), so a rust capture of it that lacks one is a difference.
gdraw_clears() {
    case "$1" in
        bsil0300 | besaid-101 | menu-esc) echo 1 ;;
        *) echo 0 ;;
    esac
}

# missing_clears <0|1> <drawdiff --show-allowed output>: "ok" when every frame
# lists exactly what <0|1> says of the allowed missing depth-stencil clears of
# A (1: one f44 clear, the depth buffer, and one f45 clear, the stencil view,
# like GDraw's pair; 0: none, and no clear of another format either), else
# what differs. A capture without frames is not ok.
missing_clears() {
    awk -v want="$1" '
        function check() {
            frames++
            if (a != want || b != want || o != 0) {
                bad++
                if (first == "") first = "frame " num ": " a " f44, " b " f45, " o " other, wanted " want " and " want
            }
        }
        /^frame [0-9]+ / { if (seen) check(); seen = 1; num = $2; a = b = o = 0; next }
        /^ +missing +A#[0-9]+ clear-depth .*\[allowed:/ {
            if ($0 ~ / clear-depth target[0-9]+ 1280x720 f44 /) a++
            else if ($0 ~ / clear-depth target[0-9]+ 1280x720 f45 /) b++
            else o++
        }
        END {
            if (seen) check()
            if (!frames) print "no frames in the drawdiff output"
            else if (bad) print bad " of " frames " frames: " first
            else print "ok"
        }' "$2"
}
