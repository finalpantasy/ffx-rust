# Source from Git Bash to run the replay scripts (tools/replays/run-all.sh,
# tools/scene-gate*.sh, tools/run-game.sh) natively on Windows against
# Windows paths (docs/harness.md, "Replays on Windows"). It sets only what
# is not set already:
#   FFX_BASH     Git Bash's bash.exe, which ffx-harness runs run-game.sh with
#                (a bare `bash` may be WSL's)
#   FFX_PYTHON   `python` (the Store's python3 stub does nothing)
#   PATH         tools/windows first, for the wslpath shim
# The rest is the scripts' own environment: FFX_GAME_DIR, FFX_INSTANCES_DIR
# (on the game's drive: instances are hard links), FFX_HARNESS_DIR,
# FFX_GAME_SLOT_DIR, FFX_SNAP_DIR (Windows form), FFX_REPLAY_SHOTS,
# FFX_REPLAY_SHOTS_EXTRA, FFX_REPLAY_AUDIO, FFX_CAPTURES, FFX_HOOK_DLL,
# FFX_HOST_EXE, FFX_LAUNCH_EXE, FFX_REPLAY_BIN and FFX_NO_BUILD=1.
_ffx_repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="$_ffx_repo/tools/windows:$PATH"
export FFX_BASH="${FFX_BASH:-$(cygpath -w "$(command -v bash)")}"
export FFX_PYTHON="${FFX_PYTHON:-python}"
unset _ffx_repo
