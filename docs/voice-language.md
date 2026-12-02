# Voice language

ffx-rust can play the Japanese voices, sound effects and movies with the
text in any language, English included: English text, Japanese voices.
The text language is the game's `Language` setting; the voice language is a
second, separate setting. The default, "same as text", is the original's
behavior and changes nothing.

## For players

- Launcher: SETTING has a **Voice** row below Text. "Same as text" (the
  default) or "日本語 (Japanese)".
- File: `VoiceLanguage=` in `GameSetting.ini` (beside `Language=`): `follow`
  (or no key, or an empty value) or `jp` (`ja` and `japanese` work too;
  case does not matter). The launcher writes the key only when you chose
  Japanese, or when the file already has it, so a default save is the
  original's six keys byte for byte. An unknown value means `follow`. The
  original game and its launcher ignore the key.
- Environment: `FFX_VOICE_LANGUAGE=jp` (or `follow`) wins over the file, in
  every kind of run.
- A player's run reads the file and the environment; every other run (unit
  and oracle tests, the harness, benchmarks, replays) reads the environment
  only, so the file never changes a test. The start logs one note
  (`FFX_HOST_NOTES=1` prints it).

A language change takes a new game start: the audio is set up once, at
`soundInit`.

## What follows the voice language

The game decides every audio and movie language from one byte of its
`LocalizationManager` (`g_LocalizationManager`, 0x00cded58):

| Field | Meaning | Read by |
| --- | --- | --- |
| `+0` | kind: 0 Japanese, 1 Western, 3 Asia (Korean, Chinese); `localization_initialize` never writes 2 or 4 | audio set-up, the movie list, three other callers (below) |
| `+4` | game language: 0 jp, 1 us, 2 fr, 3 sp, 4 de, 5 it, 9 kr, 10 ch | text |
| `+8` | Western flag | text |

With `VoiceLanguage=jp` the ports read the Japanese kind (`0`) where the
original read an English or Western one (`1` or `2`: `voice_set_lang` takes
both as English, though only `1` ever occurs), at the two sites that
choose a language for sound and movies, by the byte and never by path text
(`ffx_bridge::voice::audio_kind`):

| Site | What it chooses | With `jp` |
| --- | --- | --- |
| `FfxFmod_soundInit` 0x00707080 (`ffx_sound::ffxfmod::sound_init_with`) | `voice_set_lang` 0x0070b3f0 (the voice object's `+4` English byte and its own `+8` language word, a copy of the kind, not the manager's `+8` Western flag above: the `Voice/US` or `Voice/JP` folders, the Shout banks (init 0x70e2d0), the voice banks) and the SFX English byte (`SFX +2`: `SFX/US` or `SFX/JP` `%04d.fev`, and the battle stream `9999.fev`, which reads `SFX +2` too) | `Voice/JP`, `SFX/JP` (battle stream and Shout banks included) |
| `createVideoIndexMap` 0x006d82f0 (`ffx_glue_other::h4_l3::create_video_index_map_with`) | which of the three `FFX_VideoList` files the movie index map loads (JP, US, Asia) and so every FMV | the JP list: `*_jp` movies |

Not changed, on purpose:

- The text. `+4` and `+8` and the `Language` setting are untouched; menus,
  subtitles, fonts and the text files stay in the chosen language.
- `localization_initialize` and `GetWord0`'s other callers (0x6604d0,
  0x858210, 0x8ad4d0, `Game_InitFileSystem`): they use `+0` for things
  that are not audio (file system layout and text handling), so the
  override sits at the two audio sites, not at the source.
- `initSubtitleTimestamps` (0x6d98e0, which would load `Video/<lang>/timestamp_*.txt`),
  `readCreditsText` (0x6da550) and `initPauseMenuAssets` (0x6d9570) have no
  callers on the PC build, and nothing holds a pointer to them or to the
  `timestamp_` strings. No port exists for them and none is needed: the
  movie subtitles are drawn by the event scripts from the text-language
  files, so a Japanese movie with English text shows the English subtitles.
  The live runs below opened no `timestamp_*.txt`.
- Asia kind 3 keeps its own audio.

With Korean or Chinese text (kind 3) the setting does nothing: those
games already take the Japanese voice folder, the Japanese sound effects
and the Asia movie list, and `audio_kind` leaves kind 3 alone. A launcher
that offers Voice there changes no file the game opens.

Limits: only Japanese voices are an option for now (other languages are
out of scope). The Japanese files must exist in your copy (the Steam
release has both `US` and `JP` folders). Subtitles are the chosen text
language, and their timing is the movie's, so a Japanese movie shows the
English subtitles the US movie would (the same text files).

## Proof

- Unit tests: `ffx_bridge::voice` (the mapping touches only kinds 1 and 2,
  the ids round-trip), `ffx_host::voice` (precedence: environment, then the
  file in a player's run, then follow; values), the launcher's
  `settings` (the key is parsed and written only when it matters).
- Oracle (against the original machine code, `cargo test -p ffx-oracle`):
  `sound::sound_init_with_a_japanese_voice` and
  `h4_glue_other_f::l3_create_video_index_map_japanese_voice` run the port
  with the Japanese voice and the original on the equivalent Japanese
  language, whole memory compared; the existing `soundInit` and
  `createVideoIndexMap` tests run the port with the default and the
  original unchanged.
- File-open census (`FFX_HOST_OPEN_LOG=<file>` lists every file the game
  opens, `r PATH` or `w PATH`, in any run), `ffx-rust --gfx-null --documents <copy> --replay <script>`
  with `Language=en` in the copied `GameSetting.ini` (2026-12-01, a new game
  from the title through the first Zanarkand scenes, 8,000 updates):
  `FFX_VOICE_LANGUAGE=jp` opened `Voice/JP/ffx_jp_voice02.fev`, `voice19`,
  `ffx_jp_voice_btl.fev` and its bank, `Voice/JP/VoiceFevMapper.txt`,
  `Video/JP/FFX_VideoList.txt` and 17 `SFX/JP/NNNN.fev` (with their
  banks); no `Voice/US`, `SFX/US` or `Video/US` file. The text and menu
  files stayed `us` (`LocKit/FFX_LOC_KIT_PS3_US.BIN`, `menu_us`, `help_us`).
  The default run (`follow`) of the same script opened the same set with
  `US` in every one of those paths and no `JP` voice, SFX or video path.
- Not switched, in both runs alike: two PS2-layer files under
  `ffx_ps2/ffx/proj/sound/us/` (`voice/shout/shout.dat`,
  `save/block/se000.seb`). Their folder is a constant of `FFX.exe`
  (`"/ffx/proj/sound/us"`, 0x00b5ea78), not a language byte, so the original
  opens them under Japanese text too; the Shout voice itself is the FMOD
  bank above (`Voice/JP`).
- `createVideoIndexMap` has one caller, and it passes `english = 0`, so the
  original reads only the first filename column and the Asia and English
  columns of the list are never used by the game. The port keeps that.
- Live runs (2026-12-01, the release build on copies of a real settings
  folder and saves, `Language=en`, headless, `FFX_RUST_AUDIO_OUT=0`, a
  mix WAV captured with `FFX_AUDIO_WAV`; the real folder's hashes were
  the same before and after):
  - Movie 2 (`IWK`) started with `graphicInitFMVPlayer(2, 0)` and
    `graphicPlayVideo`: `jp` opened `Video/JP/FFX_VideoList.txt` and
    `Video/IWK_jp.webm`; `follow` opened `Video/US/FFX_VideoList.txt` and
    `Video/IWK_us.webm`. Neither opened a `timestamp_*.txt`. The mix over
    the movie window was non-silent in both (peak about 1.0). The
    screenshots show the field, not a movie frame, so the picture and the
    subtitles of an FMV were not seen.
  - A salvage-ship battle with a Shout and a battle voice: `jp` opened
    `Sound_PC/voice/jp/ffx_jp_voice01.fev`, `ffx_jp_voice_btl.fev` and
    its banks, `Voice/JP/VoiceFevMapper.txt` and `SFX/JP/*` text files;
    `follow` opened the same under `us`. No hard stop in either run; the
    mix over the battle window was non-silent in both (peak 0.84 for `jp`,
    0.87 for `follow`). That the audible line is Japanese is shown by the
    file names the game opened, not by listening.
- Preload quirk: the original's preload table (`h4_l1` `PRELOAD`, data
  change 0x7f) names only `ffx_us_voice08`. `Voice/JP` does hold
  `ffx_jp_voice08.fev` and the Japanese mapper maps that data to it, but
  the original never preloads it, so under `jp` that one preload is
  skipped, as in the original under Japanese text. This is the original's
  behavior, kept; the bank loads when a line needs it.
- Verified by the oracle only (the port against the original's machine
  code, not in a running game): the `soundInit` and `createVideoIndexMap`
  results with the Japanese byte, and the default staying identical.
  Verified in the game: the file-open census, the movie, the battle and
  the settings round trip above. Not verified anywhere: listening to the
  voices, an FMV's picture and subtitles, the other languages.
