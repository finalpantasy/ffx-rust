#!/bin/bash
# Writes tools/replays/jpvoice-<n>.txt: developer save <n> loaded in lockstep,
# its scene left to run by itself for 3,000 updates (100 s of game time),
# with the event count, scenario and map read every 150 updates and the
# mix captured (`run-all.sh --audio jpvoice-<n>`). Voiced scenes advance on
# their voice's end, so a scene that stalls under another voice language
# shows as a count that stops moving (docs/voice-language.md, "Scenes").
# Usage: tools/replays/jpvoice-gen.sh n...
cd "$(dirname "$0")" || exit 1
for n in "$@"; do
    {
        echo "# Developer save $n for the voice language check (tools/replays/jpvoice-gen.sh)."
        echo "load devsave $n lockstep"
        echo "lockstep on"
        echo "pin"
        echo "read 0x0112ca90 4"
        echo "audiomark start"
        for i in $(seq 20); do
            echo "wait 150"
            echo "read 0x01325d94 4"
            echo "read 0x0112d67c 2"
        done
        echo "audiomark end"
        echo "read 0x0112ca90 4"
        echo "read 0x00ccb9a8 12"
    } > "jpvoice-$n.txt"
done
