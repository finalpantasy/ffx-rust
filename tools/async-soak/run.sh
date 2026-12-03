#!/bin/sh
# One soak run through the slot queue (tools/async-soak/README.md).
#   run.sh TAG BACKEND(vulkan|dx12) ASYNC(0|1|-) PHASES SLOT [extra soak_run.py args]
#   ASYNC: 1 or 0 sets FFX_HOST_ASYNC_BACKEND; - leaves it unset (the game's default, on).
# Env: ASYNCSOAK_STAGE (a built stage: ffx-rust.exe, play-*.cmd, tools/; default asyncsoak-stage),
#      EXE (default $ASYNCSOAK_STAGE/ffx-rust.exe), RUNS (output dir), SOAK_SLOTS, QUIET=1.
HERE=$(cd "$(dirname "$0")" && pwd)
WS=${WS:-A:/dev/ffx-rust-claude}
export ASYNCSOAK_STAGE=${ASYNCSOAK_STAGE:-$WS/asyncsoak-stage}
EXE=${EXE:-$ASYNCSOAK_STAGE/ffx-rust.exe}
RUNS=${RUNS:-$WS/asyncfix-runs}; mkdir -p "$RUNS"
T=$1; B=$2; A=$3; PH=$4; S=${5:-29}; shift 5
CMD=play-vulkan.cmd; [ "$B" = dx12 ] && CMD=play-dx12.cmd
Q=""; [ "${QUIET:-0}" = 1 ] && Q="--quiet"
E=""; [ "$A" = 1 ] && E="--env FFX_HOST_ASYNC_BACKEND=1"
[ "$A" = 0 ] && E="--env FFX_HOST_ASYNC_BACKEND=0"
while :; do python -I $WS/slot.py run $Q --label asyncsoak-$T --wait 2700 --timeout 600 --log "$RUNS/$T.slotlog" -- \
  python -I "$HERE/soak_run.py" --cmd $CMD --slot $S --map 18 --out "$RUNS/$T" --budget 300 --window 10 --phases $PH --set PLAY_EXE=$EXE --set PLAY_RES=3840x2160 $E "$@" > "$RUNS/$T.out" 2>&1
[ $? -eq 75 ] || break; done
head -20 "$RUNS/$T.out"
