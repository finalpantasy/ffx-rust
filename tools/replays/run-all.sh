#!/bin/bash
# Runs every replay with the Rust replacements and compares it with the
# original's recorded run (docs/harness.md): events for the traces, pixels
# for the screenshots. The replays run side by side, each in its own game
# slot (instance, port, home, output folder). The original runs are recorded
# once with
#   tools/replays/run-all.sh --record [replay...]
# (twice: screenshots are compared outside what differs between them).
# Named replays (`--record boot`) are recorded alone; the others' recorded
# traces and screenshots stay as they are. boot.txt has no trace ranges
# (screenshots only) and runs at the game's own frame rate (`realtime`), as
# does event-cliff.txt (a voiced cut scene that keeps time with its voice).
#
# Each call writes into its own folder, %TEMP%\ffx-snap\runs\<id>\<tag>\
# (traces, screenshots, the replay's output), kept for inspection; the
# recorded originals stay where the comparisons find them:
# ~/ffx-work/replay-shots-nrt/traces/<replay>-orig.trace, -orig2.trace and
# ~/ffx-work/replay-shots-nrt/orig, orig2 (FFX_REPLAY_SHOTS). Only the newest
# KEEP_RUNS run folders are kept; %TEMP%\ffx-snap is otherwise disposable.
#
# FFX_REPLAY_SERIAL=1 runs the replays one after the other instead.
# `run-all.sh [--extra] [--hits] <replay>...` runs and compares only the
# named replays.
#
# --extra (the first argument) runs the extra list instead (settings-*,
# movie-fmv, iggy-menus, battle-ifrit, devsave-*; docs/harness.md, "Coverage
# replays"), whose recordings live in ~/ffx-work/replay-shots-extra-nrt
# (FFX_REPLAY_SHOTS_EXTRA): `run-all.sh --extra [--record [replay...]]`.
#
# The `eye` replays' screenshots are recorded into orig/eye and orig2/eye,
# out of shot-compare.py's sight: random effects (an overdrive's lightning,
# fireflies, the idle pose under a menu) differ in a few pixels between any
# two runs, and the exact comparison would fail every run. Look at them
# (docs/harness.md, battle-overdrive); the run prints where they are.
# Hook-hit mode (docs/harness.md, "Hook-hit mode"):
#   tools/replays/run-all.sh --hits
# runs and compares the replays as usual with FFX_HOOK_HITS set (one hits
# file per replay in the run folder's hits/), then plays
# tools/replays/coverage-session.txt on the Rust side for each save entry in
# FFX_HITS_SAVES (default "0 1 2 3 5", the sandbox's saves), merges every hits file into
# symbols/hook-hits.txt (tools/hook-hits.py) and writes the report to
# FFX_HITS_REPORT (default ~/ffx-work/agents/coverage/hook-hits-report.txt).
# The exit code is the comparison's; the session is not a parity replay.
# Iggy call log (crates/ffx-hook/src/iggy_log.rs, docs/formats/pc-ui.md
# "Iggy calls"):
#   tools/replays/run-all.sh [--extra] --iggy-log [replay...]
# runs and compares the replays as usual with FFX_IGGY_LOG set: every Iggy
# call, AS3 callback and screenshot of a replay goes to the run folder's
# iggy/<replay>-rust.iggy (the M5 SWF pilot replays them into Ruffle).
# Rust map mode (docs/draw.md, "The map path"):
#   tools/replays/run-all.sh --rust-map [--hits]
# runs and compares the replays as usual with the map world drawn through
# ffx-draw (FFX_RUST_MAP=1, which turns the graphics layer on too): the
# recorded originals are the same, so the run passes only where the Rust map
# draws what PhyreEngine draws. `--rust-map=build` has the scene builder draw
# the supported maps (FFX_RUST_MAP=build, docs/scene-builder.md, "In the game";
# the others are recorded and re-issued as with --rust-map).
# Audio mode (docs/harness.md, "Audio capture"):
#   tools/replays/run-all.sh --audio [replay...]
#   tools/replays/run-all.sh --audio --record [replay...]
# plays the audio list (event-besaid: voice, music and footsteps;
# battle-attack: sound effects and the victory fanfare; menu-browse: menu
# sounds; battle-ifrit: a summon; movie-fmv: a movie's user stream; battle-shout: the Shout channel and a 32 kHz battle voice) with FFX_AUDIO_WAV, FMOD's mix written
# to <run>/<tag>/<replay>-<tag>.wav (no sound reaches the speakers), and
# compares the captures between the replays' `audiomark start` and
# `audiomark end` with tools/wav-compare.py, sample for sample. --record
# runs the original code twice and, when the two agree (the determinism
# check), stores them in ~/ffx-work/replay-audio (FFX_REPLAY_AUDIO; never
# in git); without it the Rust replacements run and are compared with both
# references. Traces and screenshots are not compared in this mode.
# FFX_HARNESS_EXE=rust: ffx-rust.exe's own mixer writes the capture and the
# marks (crates/ffx-host/src/audio.rs), compared with the same references.
# With FFX_HARNESS_EXE=rust a replay whose ffx-rust.exe counted accesses
# outside the arena (`bad_accesses: N` in its log) fails (docs/harness.md,
# "Bad accesses in ffx-rust").
# Unicorn profile (docs/harness.md, "Unicorn coverage in ffx-rust"):
#   FFX_HARNESS_EXE=rust FFX_HOST_PROFILE=1 tools/replays/run-all.sh [--extra|--audio] [replay...]
# has each ffx-rust.exe write every function that ran in Unicorn
# (`--profile`, at the harness's quit), keeps it as
# <run>/rust/<replay>.profile.tsv and prints the summed report at the end
# (tools/unicorn-report.py, also written to <run>/rust/unicorn-report.txt
# and unicorn-summed.tsv). The exit code stays the comparison's.
# `run-all.sh [--extra|--audio] --list` prints the list's replays and exits.
# FFX_REPLAY_COMPARE_ONLY=<run folder>: no build and no game; the folder
# already holds the runs (<folder>/rust, or orig and orig2 with --record)
# in this script's layout, made elsewhere, and only the comparison (or,
# with --record, the storing of the references) happens. The Steam Deck's
# replays use it (tools/deck/deck-replays.sh, docs/m6.md "The Steam Deck").
set -u
repo="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$repo"
. tools/timing/timing.sh && timing_start run-all.sh "$@"  # ~/ffx-work/timing (docs/workflow.md)
export FFX_GAME_DIR="${FFX_GAME_DIR:-$HOME/steam-games/FFX-X2-HD}"
# The replays compare ffx-rust.exe with the original: a game fix
# (docs/fixes.md) must never show as a difference. The harness and replays
# start without fixes already; this also keeps an FFX_FIXES left in the shell
# out. FFX_REPLAY_FIXES=<list> runs them with those fixes on purpose.
export FFX_FIXES="${FFX_REPLAY_FIXES:-none}"
py="${FFX_PYTHON:-python3}"  # Git Bash on Windows: its python3 is the Store stub, set FFX_PYTHON=python
compare_only="${FFX_REPLAY_COMPARE_ONLY:-}"
if [[ -z "$compare_only" ]]; then
    if [[ -n "${FFX_SNAP_DIR:-}" ]]; then
        win="$FFX_SNAP_DIR"  # a Windows path for the run folders (default %TEMP%\ffx-snap)
    else
        temp_win="$(powershell.exe -NoProfile -Command '[IO.Path]::GetTempPath()' | tr -d '\r')"
        temp_win="${temp_win%\\}"
        win="$temp_win\\ffx-snap"
    fi
    lin="$(wslpath "$win")"
fi
shots="${FFX_REPLAY_SHOTS:-$HOME/ffx-work/replay-shots-nrt}"  # outlives a WSL restart (/tmp does not)
# --extra: the extra list instead (below), recorded apart, so that their
# recordings never show up as missing shots in the main list's comparison
extra=""
if [ "${1:-}" = --extra ]; then
    extra=1
    shift
    shots="${FFX_REPLAY_SHOTS_EXTRA:-$HOME/ffx-work/replay-shots-extra-nrt}"
fi
id="$(date +%Y%m%d-%H%M%S)-$$"
if [[ -n "$compare_only" ]]; then
    runs="$compare_only"
    [[ -d "$runs" ]] || { echo "FFX_REPLAY_COMPARE_ONLY: no folder $runs" >&2; exit 2; }
else
    runs="$lin/runs/$id"
fi
traces="$shots/traces"
mkdir -p "$traces"
# older recordings lived in %TEMP%\ffx-snap: take them over once
[[ -z "$compare_only" ]] && for f in "$lin"/*-orig.trace "$lin"/*-orig2.trace; do
    [ -f "$f" ] && [ ! -f "$traces/$(basename "$f")" ] && cp "$f" "$traces/"
done
# keep the newest KEEP_RUNS run folders (each is ~30 MB of screenshots)
[[ -z "$compare_only" ]] && ls -1dt "$lin"/runs/*/ 2>/dev/null | tail -n +"$((${KEEP_RUNS:-20} + 1))" | while read -r d; do rm -rf "$d"; done
replays=(field-walk battle-attack menu-browse boot battle-magic battle-overdrive event-besaid event-cliff menu-shop menu-grid menu-save pause-menu)
eye=(battle-overdrive event-cliff)
# rp-events2 (docs/harness.md): the Thunder Plains agency and the Besaid arrival
replays+=(event-agency event-arrival)
eye+=(event-arrival)  # voiced, real time
# The extra list (m4-coverage2, docs/harness.md "Coverage replays"): the
# graphics settings, a movie, the Iggy screens, another battle and summon.
# They reach platform code the main list does not; they stay apart until
# the Rust replacements pass them (`run-all.sh --extra`, `--extra
# --record [replay...]`).
if [ -n "$extra" ]; then
    replays=(settings-hdao settings-msaa settings-fxaa settings-smaa settings-shadow settings-texhigh movie-fmv iggy-menus battle-ifrit)
    # the Flash screens no other replay reaches (WP12): HUD icons and tips, Korean and Chinese
    replays+=(iggy-hud iggy-lang-kr iggy-lang-ch)
    # later story points from the developer saves (docs/harness.md, "Coverage replays")
    replays+=(devsave-12-liki devsave-22-luca devsave-51-thunder devsave-73-bevelle devsave-92-gagazet devsave-109-sin)
    # minigames (docs/harness.md, "Minigame coverage"): lightning dodging from developer
    # save 51; the Sphere Grid on save slot 5 holding a copy of the player's save 88, which
    # is on the list only where FFX_SAVES_FROM holds that copy (the save is never committed)
    replays+=(minigame-lightning)
    [ -f "${FFX_SAVES_FROM:-/nonexistent}/FINAL FANTASY X/ffx_005" ] && replays+=(sphere-grid-save88)
    # blitzball through the developer warp on save slot 29 (Mi'ihen Highroad), on the list
    # only where FFX_SAVES_FROM holds that slot (docs/harness.md, "Minigame coverage")
    [ -f "${FFX_SAVES_FROM:-/nonexistent}/FINAL FANTASY X/ffx_029" ] && replays+=(minigame-blitzball)
    # the Remiem race finish and Belgemine's aeon battle through script requests on
    # developer save 84 (docs/harness.md, "Minigame coverage")
    replays+=(minigame-remiem-finish minigame-remiem-race minigame-belgemine)
    # the story tour: all 110 developer saves, loaded one after another from the field
    # (docs/harness.md, "Story tour")
    replays+=(story-tour-a1 story-tour-a2 story-tour-b story-tour-c story-tour-d)
    # the Macalania butterfly hunt from developer save 80
    replays+=(minigame-butterfly)
    eye=(iggy-menus iggy-hud iggy-lang-kr iggy-lang-ch)  # Flash fades follow the wall clock: 21,746 px in one of three original runs
    # Tidus's idle pose in the battle started from inside Luca's cut scene: 1,090 px
    # in one of three original runs (docs/harness.md, devsave-22-luca)
    eye+=(devsave-22-luca)
fi

# the audio list (--audio, below)
audio_replays=(event-besaid battle-attack menu-browse battle-ifrit movie-fmv battle-shout)
if [[ "${1:-}" == --list || ( "${1:-}" == --audio && "${2:-}" == --list ) ]]; then
    [[ "$1" == --audio ]] && replays=("${audio_replays[@]}")
    printf '%s\n' "${replays[@]}"
    exit 0
fi

# ffx-rust.exe instead of FFX.exe with the hook (FFX_HARNESS_EXE=rust,
# docs/harness.md "Two processes"; the 64-bit build, x86_64-pc-windows-msvc):
# the Rust runs only, against the same recordings, which only the original
# code makes.
host=""
if [[ "${FFX_HARNESS_EXE:-}" == rust ]]; then
    host=1
    for a in "$@"; do
        [[ "$a" == --record ]] && { echo "--record runs the original code: unset FFX_HARNESS_EXE" >&2; exit 2; }
    done
fi
# The Unicorn profile, one per replay: each replay's ffx-rust.exe writes
# ffx-rust.profile.tsv in its slot's folder (tools/run-game.sh), copied out
# below; a path would be shared by the replays running side by side.
profile=""
if [[ -n "${FFX_HOST_PROFILE:-}" ]]; then
    if [[ -z "$host" ]]; then
        echo "FFX_HOST_PROFILE needs FFX_HARNESS_EXE=rust (FFX.exe has no Unicorn); ignored" >&2
        unset FFX_HOST_PROFILE
    else
        [[ "$FFX_HOST_PROFILE" != 1 ]] && echo "FFX_HOST_PROFILE=$FFX_HOST_PROFILE: one file per replay instead (<run>/rust/<replay>.profile.tsv)" >&2
        export FFX_HOST_PROFILE=1
        profile=1
    fi
fi
# The summed Unicorn report over this run's profiles (FFX_HOST_PROFILE).
profile_report() { # tag
    [[ -n "$profile" ]] || return 0
    local d="$runs/$1"
    local files=("$d"/*.profile.tsv)
    if [[ ! -f "${files[0]}" ]]; then
        echo "== unicorn profile: none written (the replays' ffx-rust.log say why)"
        return 0
    fi
    echo "== unicorn profile: ${#files[@]} of ${#replays[@]} replays ($d/unicorn-report.txt)"
    "$py" -I tools/unicorn-report.py "${files[@]}" --brief --top 20 --out "$d/unicorn-report.txt" \
        --tsv "$d/unicorn-summed.tsv" | sed 's/^/   /'
}

# ffx-rust.exe's accesses outside the arena (M5 stage 4's check: no host
# pointer built from an arena address without the base): each run's log
# ends with `bad_accesses: N` (the harness's `quit`, or the report); a
# replay with N > 0 fails (docs/harness.md, "Bad accesses in ffx-rust").
bad_access_report() { # tag; returns 1 when a run had any
    [[ -n "$host" ]] || return 0
    local rc=0 r log line n
    for r in "${replays[@]}"; do
        log="$runs/$1/$r.ffx-rust.log"
        line="$(grep -h '^bad_accesses:' "$log" 2>/dev/null | tail -1)"
        if [[ -z "$line" ]]; then
            echo "== $r: no bad_accesses line in $log (the run never reached quit or its report)"
            continue
        fi
        n="${line#bad_accesses: }"
        n="${n%% *}"
        if [[ "$n" =~ ^[0-9]+$ ]] && (( n > 0 )); then
            echo "== $r: FAIL, $line"
            rc=1
        fi
    done
    return $rc
}

# Build once, not three times side by side. With FFX_NO_BUILD=1 already set,
# ffx-rust.exe is the one in target/ (built elsewhere and copied in: PC2 has
# no Java, which Ruffle's build needs).
if [[ -n "$compare_only" ]]; then
    :  # the runs are made already
elif [[ -n "$host" ]]; then
    [[ "${FFX_NO_BUILD:-}" == 1 ]] || tools/build-host.sh >/dev/null || exit 1
    export FFX_NO_BUILD=1  # run-game.sh installs the build above
else
    [[ "${FFX_NO_BUILD:-}" == 1 ]] || tools/build-hook.sh >/dev/null || exit 1
    export FFX_NO_BUILD=1  # run-game.sh installs the build above (FFX_HOOK_DLL, or target/)
fi
# The replay player is built on every run (as before). FFX_REPLAY_BIN (already
# built elsewhere) or FFX_NO_REPLAY_BUILD=1 skips it. FFX_NO_BUILD covers only
# the host/hook build above, which exports it, so it must not gate this build.
if [[ -z "$compare_only" && -z "${FFX_REPLAY_BIN:-}" && "${FFX_NO_REPLAY_BUILD:-}" != 1 ]]; then
    cargo build -q --release -p ffx-harness --example replay || exit 1
fi
replay="${FFX_REPLAY_BIN:-${CARGO_TARGET_DIR:-$repo/target}/release/examples/replay}"
[[ -x "$replay" || ! -x "$replay.exe" ]] || replay="$replay.exe"

# Each replay gets 900 s from its game's start (FFX_REPLAY_TIMEOUT, counted
# by the replay itself once it holds a game slot); the outer `timeout` only
# bounds the wait for a slot as well (4 h), so a queue doesn't kill replays.
# ffx-rust.exe's emulated updates are slower: 3,600 s there, and a command's
# reply may take as long (FFX_HARNESS_REPLY_TIMEOUT). Either can be set.
replay_timeout="${FFX_REPLAY_TIMEOUT:-${host:+3600}}"
replay_timeout="${replay_timeout:-900}"
[[ -n "$host" ]] && export FFX_HARNESS_REPLY_TIMEOUT="${FFX_HARNESS_REPLY_TIMEOUT:-3600}"
run() { # replay, tag, [original]
    local dir="$runs/$2"
    mkdir -p "$dir"
    ${audio:+env FFX_AUDIO_WAV="$dir/$1-$2.wav" FFX_AUDIO_HOLD=1} \
    ${hits:+env FFX_HOOK_HITS="$hits/$1-$2.hits"} \
    ${iggy:+env FFX_IGGY_LOG="$iggy/$1-$2.iggy"} \
        env FFX_REPLAY_TIMEOUT="$replay_timeout" timeout 14400 "$replay" "tools/replays/$1.txt" "$win\\runs\\$id\\$2\\$1-$2.trace" ${3:-} \
        > "$dir/$1.out" 2>&1
    echo "$1 $2: exit $?" >> "$dir/$1.out"
    grep '^hook log:' "$dir/$1.out" | head -6
    if [[ -n "$host" ]]; then
        # ffx-rust.exe's log (notes, the overlays' Rust/Unicorn calls) from
        # its slot's folder, before the slot's next game replaces it
        local slot
        slot="$(sed -n 's/^replay: slot \([0-9]*\),.*/\1/p' "$dir/$1.out" | head -1)"
        [[ -n "$slot" ]] && cp "${FFX_INSTANCES_DIR:-$HOME/ffx-work/instances}/$slot/ffx-rust.log" "$dir/$1.ffx-rust.log" 2>/dev/null
        grep -h '^overlay calls in all' "$dir/$1.ffx-rust.log" 2>/dev/null | sed "s/^/$1: /"
        # updates and flips over FFX_HOST_HITCH_MS (100 ms), the longest
        # with where the time went (docs/host.md, "Hitches")
        grep -h '^hitches:' "$dir/$1.ffx-rust.log" 2>/dev/null | tail -1 | sed "s/^/$1: /"
        if [[ "${FFX_HOST_HOOK_HITS:-}" == 1 && -n "$slot" ]]; then
            # the ported functions this replay entered (docs/porting.md, "Coverage")
            cp "${FFX_INSTANCES_DIR:-$HOME/ffx-work/instances}/$slot/ffx-rust.hits.tsv" "$dir/$1.hits.tsv" 2>/dev/null ||
                echo "$1: no hook-hit counts (ended before the harness's quit?)"
        fi
        if [[ -n "$profile" && -n "$slot" ]]; then
            cp "${FFX_INSTANCES_DIR:-$HOME/ffx-work/instances}/$slot/ffx-rust.profile.tsv" "$dir/$1.profile.tsv" 2>/dev/null ||
                echo "$1: no Unicorn profile (ended before the harness's quit?)"
            # the calls from Rust into Unicorn by target, beside it
            cp "${FFX_INSTANCES_DIR:-$HOME/ffx-work/instances}/$slot/ffx-rust.entries.tsv" "$dir/$1.entries.tsv" 2>/dev/null || true
        fi
    fi
}
# Runs `run` for each replay with these arguments, side by side unless
# FFX_REPLAY_SERIAL=1.
each() {
    [[ -n "$compare_only" ]] && return 0
    for r in "${replays[@]}"; do
        if [[ "${FFX_REPLAY_SERIAL:-}" == 1 ]]; then
            run "$r" "$@"
        else
            run "$r" "$@" &
        fi
    done
    wait
}
start=$SECONDS
hits=""
iggy=""
rust_map=""
audio=""
if [ "${1:-}" = --audio ]; then
    audio=1
    shift
    replays=("${audio_replays[@]}")
    audio_dir="${FFX_REPLAY_AUDIO:-$HOME/ffx-work/replay-audio}"  # never in git
    mkdir -p "$audio_dir"
    wavcmp() { # label, a, b
        local res
        res="$("$py" -I tools/wav-compare.py "$2" "$3" 2>&1)"
        local rc=$?
        echo "== $1: $(echo "$res" | tail -1)"
        echo "$res" | sed -n '1,/^level/p' | sed 's/^/   /'
        return $rc
    }
    if [ "${1:-}" = --record ]; then
        shift
        [ $# -gt 0 ] && replays=("$@")
        each orig original
        each orig2 original
        bad=0
        for r in "${replays[@]}"; do
            if [ ! -f "$runs/orig/$r-orig.wav" ] || [ ! -f "$runs/orig2/$r-orig2.wav" ]; then
                echo "== $r: no capture ($runs/orig/$r.out, $runs/orig2/$r.out)"; bad=1; continue
            fi
            # only two runs that agree become the references
            if wavcmp "$r original against original" "$runs/orig/$r-orig.wav" "$runs/orig2/$r-orig2.wav"; then
                # the start timing (docs/harness.md, "Where the original's
                # mixer starts") is not pinned for every replay: say when the
                # new pair's start sample is not the stored reference's
                new_start="$(sed -n 's/^mark start .* sample \([0-9]*\) updates \([0-9]*\) .*/\1 \2/p' "$runs/orig/$r-orig.wav.marks")"
                old_start="$(sed -n 's/^mark start .* sample \([0-9]*\) updates \([0-9]*\) .*/\1 \2/p' "$audio_dir/$r-orig.wav.marks" 2>/dev/null)"
                echo "   start mark (sample updates): $new_start"
                [ -n "$old_start" ] && [ "$old_start" != "$new_start" ] &&
                    echo "   WARNING: the stored reference started at '$old_start'; a Rust run that starts differently will not match this pair"
                for tag in orig orig2; do
                    cp "$runs/$tag/$r-$tag.wav" "$runs/$tag/$r-$tag.wav.marks" "$audio_dir/"
                done
            else
                echo "   not stored: the original code did not repeat ($audio_dir keeps the old references)"
                bad=1
            fi
        done
        echo "recorded in $((SECONDS - start)) s ($runs)"
        exit $bad
    fi
    [ $# -gt 0 ] && replays=("$@")
    each rust
    echo "replays took $((SECONDS - start)) s ($runs)"
    bad=0
    for r in "${replays[@]}"; do
        if [ ! -f "$audio_dir/$r-orig.wav" ]; then
            echo "== $r: no recorded capture (tools/replays/run-all.sh --audio --record $r)"; bad=1; continue
        fi
        [ -f "$runs/rust/$r-rust.wav" ] || { echo "== $r: no capture ($runs/rust/$r.out)"; bad=1; continue; }
        wavcmp "$r Rust against original" "$audio_dir/$r-orig.wav" "$runs/rust/$r-rust.wav" || bad=1
        [ -f "$audio_dir/$r-orig2.wav" ] && { wavcmp "$r Rust against original 2" "$audio_dir/$r-orig2.wav" "$runs/rust/$r-rust.wav" || bad=1; }
    done
    profile_report rust
    bad_access_report rust || bad=1
    exit $bad
fi
while [ "${1:-}" = --hits ] || [ "${1:-}" = --iggy-log ] || [ "${1:-}" = --rust-map ] || [ "${1:-}" = --rust-map=build ]; do
    case $1 in
        --hits) hits="$runs/hits"; mkdir -p "$hits" ;;
        --iggy-log) iggy="$runs/iggy"; mkdir -p "$iggy" ;;
        --rust-map) rust_map=1; export FFX_RUST_MAP=1 ;;
        --rust-map=build) rust_map=1; export FFX_RUST_MAP=build ;;
    esac
    shift
done
if [[ -n "$compare_only" && -n "$hits" ]]; then
    echo "FFX_REPLAY_COMPARE_ONLY: no --hits (its session starts games)" >&2
    exit 2
fi
if [ -z "$rust_map" ]; then
    unset FFX_RUST_MAP  # only through --rust-map
fi
if [ "${1:-}" = --record ] && [ -n "$rust_map" ]; then
    echo "--record runs the original code: no --rust-map" >&2
    exit 2
fi
if [ "${1:-}" = --record ]; then
    shift
    [ $# -gt 0 ] && replays=("$@")
    for tag in orig orig2; do
        each "$tag" original
        mkdir -p "$shots/$tag/eye"
        for r in "${replays[@]}"; do
            dest="$shots/$tag"
            [[ " ${eye[*]} " == *" $r "* ]] && dest="$shots/$tag/eye"
            rm -f "${dest:?}/$r"-[0-9]*.bmp
            [ -f "$runs/$tag/$r-$tag.trace" ] && cp "$runs/$tag/$r-$tag.trace" "$traces/$r-$tag.trace"
            cp "$runs/$tag/$r"-*.bmp "$dest/" 2>/dev/null
        done
    done
    echo "recorded in $((SECONDS - start)) s ($runs)"
    exit 0
fi
# Named replays (`run-all.sh [--extra] <replay>...`) run alone, and only
# their traces and screenshots are compared.
only=()
if [ $# -gt 0 ]; then
    for r in "$@"; do
        [[ " ${replays[*]} " == *" $r "* ]] || { echo "run-all.sh: $r is not on this list (${replays[*]})" >&2; exit 2; }
    done
    replays=("$@")
    only=(--only "$(IFS=,; echo "${replays[*]}")")
fi
each rust
echo "replays took $((SECONDS - start)) s ($runs)${rust_map:+, rust map}"
bad=0
for r in "${replays[@]}"; do
    [ "$r" = boot ] && continue  # screenshots only
    if [ ! -f "$traces/$r-orig.trace" ]; then
        echo "== $r: not recorded (tools/replays/run-all.sh --record $r)"; bad=1; continue
    fi
    # The player position in event-besaid (2) differs between original runs
    # (three of three pairs on 2026-10-24, sampled between two updates).
    # The rest that was left out here (the pad words of field-walk and
    # menu-browse, menu-save's ranges and, in hook-hit mode, its 0, 4 and
    # 7) were one-frame in-between values the trace caught while it sampled
    # on the render thread; three original runs, three Rust runs and a
    # hook-hit run agree on all of them now (docs/harness.md, "Frames and
    # threads", the replays' sections).
    # event-cliff runs at the game's own rate: Wakka's position and rotation
    # (6, 7) change every frame, and a frame that falls behind runs more
    # ticks, so the trace can miss values in between (a Rust run of
    # 2026-10-24 missed 4 of 197): compared by order (--sampled).
    # event-agency's player position (2) skipped a value in one of six
    # original runs (lockstep too): compared by order.
    # The developer-save replays' monster HP (*0x011334d4+0x13d10.., the
    # last four ranges) is read through a pointer still 0 on the field:
    # FFX.exe's process maps that low memory, ffx-rust.exe's arena does not
    # (replay-compare.py --null-first).
    case $r in
        devsave-22-luca) ign=(--null-first 15,16,17,18) ;;
        devsave-*) ign=(--null-first 16,17,18,19) ;;
        event-besaid) ign=(--ignore 2) ;;
        event-cliff) ign=(--sampled 6,7) ;;
        event-agency) ign=(--sampled 2) ;;
        *) ign=() ;;
    esac
    cmp=("$py" tools/replay-compare.py "$traces/$r-orig.trace" "$runs/rust/$r-rust.trace" --also "$traces/$r-orig2.trace" "${ign[@]}")
    echo "== $r: $("${cmp[@]}" 2>&1 | tail -1)"
    "${cmp[@]}" >/dev/null 2>&1 || bad=1
done
# The Thunder Plains' shots of event-agency (4-6) are compared coarsely, as
# field-walk's: the rain differs between original runs (about 1,000 pixels
# outside the masked chocobo icon in some pairs of five, 2026-10-24).
"$py" tools/shot-compare.py "$shots/orig" "$shots/orig2" "$runs/rust" "${only[@]}" \
    --coarse field-walk event-agency-4 event-agency-5 event-agency-6 || bad=1
for r in "${eye[@]}"; do
    [[ " ${replays[*]} " == *" $r "* ]] || continue
    echo "== $r screenshots, by eye: $runs/rust/$r-*.bmp against $shots/orig/eye and $shots/orig2/eye"
done
profile_report rust
bad_access_report rust || bad=1
if [ -n "$hits" ]; then
    # the coverage session on every save entry, one game at a time
    for e in ${FFX_HITS_SAVES:-0 1 2 3 5}; do
        dir="$runs/session-$e"
        mkdir -p "$dir"
        sed "s/^load direct 1\$/load direct $e/" tools/replays/coverage-session.txt > "$dir/session.txt"
        FFX_HOOK_HITS="$hits/session-$e.hits" timeout 1800 "$replay" "$dir/session.txt" \
            "$win\\runs\\$id\\session-$e\\session.trace" > "$dir/session.out" 2>&1
        echo "== session $e: exit $?, $(cat "$hits/session-$e.hits" 2>/dev/null | wc -l) hooks ran"
        grep '^hook log:' "$dir/session.out" | head -6
    done
    "$py" -I tools/hook-hits.py merge "$hits"/*.hits
    "$py" -I tools/hook-hits.py report --only "$hits"/*.hits \
        --out "${FFX_HITS_REPORT:-$HOME/ffx-work/agents/coverage/hook-hits-report.txt}" | head -24
fi
exit $bad
