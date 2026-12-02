# Voice timing: are lines cut, do scenes run ahead? (2026-12-01)

Question: with Japanese voices and English text (and in the stock Japanese
game), is a voice line cut short, or does a scene move on before the voice
ends? This is an audit only: it changes no game code. It reads the game's own
files (`FFX_Data.vbf`, the event scripts) and the voice natives of
`FFX.exe`. The tools are `crates/ffx-sound/examples/voice-audit.rs`
(`voice-audit audit`, `voice-audit sync`) and
`crates/ffx-script/examples/voice_waits.rs` (which voice native each event
script waits with); both need `FFX_GAME_DIR`. Nothing here was heard in a
game run (see "Not shown in a run" at the end).

## 1. FEV length against sample length: no line is cut

The original clears a voice once the elapsed time exceeds `FmodVoice +0x6c`,
the `lengthms` of `Event::getInfo`, which is the wave's `length in ms` in
the `.fev` (`FmodVoice_updateState` 0x0070b750; `formats/sound.md`, "A voice
line is cut at its project's length"). So a cut needs an event whose wave
length is shorter than its FSB sample. All 18,112 voice events (every
`voice/us` and `voice/jp` project: `voice01`..`voice20`, `voice205`,
`voice270`, `voice_btl`, `voice_btl_iop`, `voice_nagisetsu`) were compared
with the sample's length. Every event holds exactly one wave (the tool
counts the waves over all layers of each event: none has more than one), so
auditing the first wave covers all of them.

The sample's "real length" is the frame count, except when the FSB loop
chunk is `(0, end)` in the last block and `end + 64 >= frames`, where it
is `end + 1`; rounded down to ms. That rule was fitted: it was chosen so the
FEV length and the sample agree, so "diff 0 on all events" partly restates
the rule. The independent evidence is the raw frame count (`frames / rate`):
the FEV length differs from it by at most 2.0 ms (US) and 2.6 ms (JP),
under a tenth of a 33.3 ms frame. Even with no loop rule, no event can lose
more than that to the FEV timeout.

| | events | FEV length = real length | FEV shorter than the real length | largest gap to the raw frame count |
| --- | --- | --- | --- | --- |
| US | 8,839 | 8,839 | 0 | 2.0 ms (`010213gb`) |
| JP | 9,273 | 9,273 | 0 | 2.6 ms (`210502wk`) |

Rates: US 48,000 Hz (8,733), 32,000 (100, the shout lines), 44,100 (6); JP
48,000 (9,171), 35,000 (90, rate chunk), 44,100 (12). The same holds for the
US and the JP battle projects (`voice_btl`: 1,141 events each).

## 2. The fixed countdowns (`VoiceTable_find` 0x006fb410)

`SyncVoiceList.txt` (`FFX_Data/GameData/PS3Data/SyncData/`, one list for
every language: the folder is `PS3Data`) has 29 rows `{k, sync event, voice
id, frames}`. `VoiceTable_find(voice id, k)` returns `frames` for the
current sync event. `0x0067a9d0(voice, k)`, which calls it, has three call
sites in `FFX.exe`, one per voice native (0x0085cd5c, 0x0085d6c4,
0x0085ded0); each loads a countdown and its flag:

| k | Called by | Loads | Read by |
| --- | --- | --- | --- |
| 1 | `Native_VoiceStandby` (0x0085cd00) | `0x01325ad0`/`ad4` | the standby wait |
| 2 | `Native_VoiceStart` (0x0085d6b0) | `0x01325ad8`/`adc` | the start wait |
| 3 | `Native_VoiceStart_End` (0x0085de80) | `0x01325ae8`/`aec` (SoundWait) | `Native_SoundWait_Poll` (0x00d9) only |
| 4 | none | none: no call site passes 4 | nothing |

`Native_VoiceStart_End` also copies `0x01325ae0` (the countdown of
`Native_VoiceIsPlaying`, 0x00d8) into its flag `0x01325ae4`, but nothing
loads `0x01325ae0` from the table: a scan of every code section of
`FFX.exe` finds it read once (0x0085dead, in `Native_VoiceStart_End`) and
written only by `Native_VoiceIsPlaying` itself (the decrement 0x0085e214
and the clear 0x0085e21c), which runs only with the flag set. The flag
starts 0, so `0x00d8` always follows `SndGetStreamState` (0x008864b0). The
k = 3 countdown therefore shortens `0x00d9` only; `0x00d8` is not affected
by any row.

A frame is 1/30 s. The evidence is the table itself: 10 of the 26 k = 3
rows sit at the English line length plus 3.3 to 4.9 frames (+110 to +164 ms)
when a frame is 1/30 s; at 1/60 s the same counts would be half the line
(`143702sm`: 146 frames, 4,732 ms line). That the poll runs once per 30 Hz
game tick follows from `docs/fps-unlock.md` (scripts tick at 30 a second);
a run did not show the poll rate. The `SyncData` step tables were not
decoded here and their word unit is not established, so no timing is taken
from them.

With no row, the stream state decides and the line plays to its end. The 29
rows belong to two sync events, 80 and 280; event 270 has none. `cd` is the
countdown in ms; the last two columns are `cd - length` (a negative value:
the countdown ends before that line does):

| event | k | voice | frames | cd | EN line | JP line | cd - EN | cd - JP |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 80 | 2 | 143701td | 9 | 300 | 1400 | 1042 | -1100 | -742 |
| 80 | 3 | 143701td | 46 | 1533 | 1400 | 1042 | +133 | +491 |
| 80 | 3 | 143702sm | 146 | 4867 | 4732 | 4437 | +135 | +430 |
| 80 | 3 | 143703td | 31 | 1033 | 1383 | 1072 | -350 | -39 |
| 80 | 3 | 143801td | 28 | 933 | 1233 | 866 | -300 | +67 |
| 80 | 3 | 143802yn | 89 | 2967 | 2803 | 2501 | +164 | +466 |
| 80 | 3 | 143803td | 45 | 1500 | 2063 | 1704 | -563 | -204 |
| 80 | 3 | 143804an | 56 | 1867 | 1733 | 1373 | +134 | +494 |
| 80 | 3 | 143805sm | 35 | 1167 | 1546 | 1701 | -379 | -534 |
| 80 | 3 | 143806sm | 97 | 3233 | 4641 | 4168 | -1408 | -935 |
| 80 | 3 | 143807yn | 35 | 1167 | 1032 | 682 | +135 | +485 |
| 80 | 3 | 143808sm | 91 | 3033 | 2869 | 3034 | +164 | -1 |
| 80 | 3 | 143809yn | 84 | 2800 | 2667 | 1893 | +133 | +907 |
| 80 | 3 | 143810yn | 87 | 2900 | 3941 | 3733 | -1041 | -833 |
| 80 | 3 | 143812sm | 32 | 1067 | 1443 | 1311 | -376 | -244 |
| 80 | 3 | 143813sm | 71 | 2367 | 2243 | 2770 | +124 | -403 |
| 80 | 3 | 143814sm | 49 | 1633 | 1470 | 1637 | +163 | -4 |
| 80 | 3 | 143815sm | 38 | 1267 | 1762 | 1370 | -495 | -103 |
| 80 | 3 | 143816sm | 349 | 11633 | 12545 | 12370 | -912 | -737 |
| 80 | 3 | 143819yn | 260 | 8667 | 12897 | 12541 | -4230 | -3874 |
| 80 | 3 | 143822td | 35 | 1167 | 1584 | 1240 | -417 | -73 |
| 80 | 3 | 143823wk | 54 | 1800 | 2384 | 2405 | -584 | -605 |
| 80 | 3 | 143824sm | 55 | 1833 | 1723 | 1784 | +110 | +49 |
| 280 | 3 | 152101wk | 52 | 1733 | 2250 | 2037 | -517 | -304 |
| 280 | 3 | 152102rk | 670 | 22333 | 33437 | 33315 | -11104 | -10982 |
| 280 | 1 | 152110wk | 2 | 67 | 1242 | 978 | -1175 | -911 |
| 280 | 3 | 152110wk | 28 | 933 | 1242 | 978 | -309 | -45 |
| 280 | 3 | 152111wk | 31 | 1033 | 1349 | 1194 | -316 | -161 |
| 280 | 4 | 152112wk | 67 | 2233 | 3163 | 5117 | -930 | -2884 |

### What the scripts wait with

`voice_waits` lists the voice natives of every event script (329 field
scripts). All 26 k = 3 voices are `0x00d5` standby constants of two
scripts: 22 in `mcyt0600` (`event/obj/mc/mcyt0600`, sync event 80, worker
23 except the standby of `143814sm`, which worker 21 issues) and 4 in
`azit0300` (`event/obj/az/azit0300`, sync event 280, worker 23). Each
standby is followed by `0x00d6` (start) and then `0x00d9`, so **all 26
k = 3 rows wait with `0x00d9`** (`Native_SoundWait_Poll`), the native the
k = 3 countdown feeds. The one k = 4 voice, `152112wk`, runs `0x00d6`,
`0x00d8`, `0x00d7`, `0x00d9`. Between a `0x00d9` and the next `0x00d5` the
scripts run only a few other natives (`0x006b`, `0x0084` and the like); that
the next standby or start then stops a line still playing was not shown
(below).

Readings of the 26 k = 3 rows:

- 10 rows are the English line plus 3.3 to 4.9 frames (+110 to +164 ms): the
  table was timed on the English audio.
- 16 rows end before the English line does (down to -11,104 ms for
  `152102rk`, Rikku's 33 s line, which the script leaves after 22.3 s). With
  `0x00d9` and an armed countdown the wait ends when the countdown does,
  whatever the stream says, so the worker moves on while the line is still
  in the stream. Nothing in the audio engine cuts the line itself (it is cut
  only by the FEV timeout of part 1 or by a following `FmodVoice_read`, which
  stops a playing event, 0x0070add0). Whether a following read comes before
  the line ends was not seen in a run.
- 16 rows end before the Japanese line does; 15 of them are among the 16
  English ones. Only `143813sm` is new with Japanese voices (JP 2,770 ms,
  EN 2,243 ms, countdown 2,367 ms: 403 ms, 12 frames, past the countdown).
  `143801td` is the reverse (EN 300 ms past, JP 67 ms inside).
- The Japanese line is shorter than the countdown by 0.43 to 0.91 s on six of
  the ten English-timed rows (largest `143809yn`: 907 ms): the scene waits in
  silence after the line; nothing is cut. Three more are within 49 ms and one
  (`143813sm`) is 403 ms longer.

## 3. The three sync scenes, English against Japanese

- Events 80 and 280: the voices of part 2 (the only ones the tables name).
  Sums over the 26 k = 3 rows: EN 108.4 s, JP 103.2 s; the longest differences are
  `143805sm` (+155 ms JP), `143813sm` (+527 ms JP) and `143809yn` (-774 ms
  JP).
- Event 270 (`ffx_us_voice270` / `ffx_jp_voice270`, 67 lines, `191701yr` to
  `191790td`): no countdown rows. Its voices are standby constants of
  `dome0500` and `dome0600` (`event/obj/do`): 68 standbys, 25 followed by
  `0x00d6`, `0x00d9` and 43 by `0x00d6`, `0x00d8`, `0x00d7`, `0x00d9`. With
  no row both waits follow the stream state (`SndGetStreamState`), so the
  script waits until the stream reports the line done. All 67 lines exist in
  both languages: JP is longer than EN by more than a frame in 28, shorter in
  36; the whole set is 289.8 s in EN and 295.1 s in JP. The longest
  differences: `191756yr` +1,672 ms JP, `191730yr` +1,669 ms, `191706yr`
  +1,119 ms.
- Across both voice sets (8,667 lines in both languages): JP is longer than EN by
  more than 33 ms in 3,582 and shorter in 4,311; all lines together 24,993 s
  JP against 24,270 s EN.

## Decision

| Finding | Evidence | Action |
| --- | --- | --- |
| FEV length against sample, 18,112 events | the files (part 1) | none: no line is cut by its FEV length |
| All 26 k = 3 rows wait with `0x00d9` | the scripts and a scan of `FFX.exe` (part 2) | none; `0x00d8` never uses a row |
| 16 of 26 k = 3 countdowns end before the English line; 16 before the Japanese one | the table and the scripts | none: identical in stock EN and stock JP (one table for both). The worker moves on early; a cut of the playing line is not shown, it needs the next voice read before the line ends |
| `143813sm`, 403 ms past its countdown only in JP | the table | none: the same condition as above, not shown to cut |
| JP lines shorter than their countdown (up to 907 ms of silence) | the table | none: a pause, no cut |
| Event 270 and every line without a row | the scripts (`0x00d9` or `0x00d8`, no row) | none: both follow the stream state |

## Not shown in a run

Slot 101 of the player's saves (map 280, story 1885, the sync file's own
key `0280_1885`) loads in the corridor of Home before the scene; scripted
inputs on the hidden desktop did not walk it to the scene in the time given,
and event 80 has no nearby save, so no mix capture of a sync line was made
(the harness's `FFX_AUDIO_WAV` capture and the memory polls of the voice
globals `0x01325ac0` and `0x0132ff10` worked, and showed no voice activity
before the trigger). So the findings above come from the files, the scripts
and the code, not from a run. Not shown: whether the next `0x00d5` or
`0x00d6` stops a line still playing in the 16 early-ending rows; the poll
rate of `0x00d9`; whether `143813sm` is cut. If a cut is ever heard in one
of the lines of part 2, the rows above name it; the fix would be to raise the
k = 3 countdown to the sample's frames only when the Japanese voices are on.
