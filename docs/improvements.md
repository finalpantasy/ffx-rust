# Improvement backlog

Research of 2026-12-09: what PC players report about the Steam release of FINAL FANTASY X/X-2 HD
Remaster, what the community fixes do, and what ffx-rust already covers. Every new item is an
opt-in setting that is off by default, so a default run stays identical to the original.

How to read it: effort S is under a day, M is a few days, L is a week or more. Parity risk is the
chance that the item changes what the oracle tests or replays see with the setting off (none by
design) or on (what the option itself changes). Impact is a 1 to 5 guess from how often players
raise the issue; no player count was measured. Score is impact divided by effort (S 1, M 2, L 4).

Source limits: PCGamingWiki, the Nexus pages and the speedrun.com guide refused page fetches (HTTP
403), so those rows rest on search snippets and on the pages that did load (Special K wiki, UnX
release notes, wccftech, PCGamesN, GitHub, Steam threads, vaporlens review summary). Check the
PCGamingWiki page by hand before committing to any row marked "snippet".

## Do next (top 10, by score)

1. **Save backups** (`improve.save_backups`, score 4.0, S). Keep the last N copies of each save
   slot. Players report lost progress, and the original has no backup. Row A4.
2. **Cursor management** (`improve.cursor`, 3.0, S). Hide the pointer while a controller is in
   use or the mouse is idle; optionally keep it inside the window. UnX does this. Row C1.
3. **Anisotropic filtering** (`improve.anisotropy`, 3.0, S). Force 8x or 16x on the wgpu path.
   Floors and walls blur at an angle in the original. Row G3.
4. **Show the enhanced AA choices in the launcher** (`improve.aa_mode`, 3.0, S). TAA, FXAA and FSR
   3 exist in the enhanced renderer but have no switch a player can find. Row G2.
5. **Problem report bundle** (`improve.report_bundle`, 3.0, S). One button or command that zips
   `ffx-rust.log`, settings and the GPU line. Crashes are the top complaint. Row A5.
6. **True fullscreen and borderless modes** (`improve.screen_mode`, 2.5, M). Today Full Screen
   stays a window. Players ask for Alt+Enter, safe Alt+Tab and exclusive or flip-model borderless.
   Row D1.
7. **Ultrawide finish** (`improve.hud_anchor`, plus the existing `ultrawide` fix, 2.5, M). Fix the
   empty minimap, then offer HUD anchoring at the screen edge. Row D3.
8. **Internal resolution scale on the original path** (`improve.render_scale`, 2.0, M).
   Supersample the game's own passes, not only the enhanced ones. Row G1.
9. **FMV pacing at the display rate** (`improve.movie_pacing`, 2.0, M). The 29.97 fps movies hold
   each frame for an even time on a 120 or 144 Hz screen. Row F3.
10. **Controller icon sets and remap** (`improve.pad_icons`, `improve.pad_map`, 2.0, M). Xbox or
    PlayStation glyphs, and a remap file, as UnX offers. Row C2.

Ties at 2.0 not in the list: cutscene skip (row X1, high parity risk), audio sync check (A2),
FMV 4K pack check (F2).

## Already shipped

| Item | Where |
| --- | --- |
| 30 fps lock removed, vsync control, fast and slow time | `yuta.fps-unlock`, `docs/fps-unlock.md` (on by default, an owner decision; not an opt-in) |
| DPI scaling window size, display sleep, save write failure and atomic write, XInput slot order, rumble grading | `ffx-rust.fixes`, `docs/fixes.md` (on by default, owner decision of 2026-11-30) |
| Voice language separate from text | `docs/voice-language.md` |
| Loose-file mods and texture replacement | `docs/mods.md` (EFL-style `data/mods`) |

New improvements go in a separate opt-in group, proposed as `mods/ffx-rust.improvements/`
(`settings.default.toml`, every key off), so they never share the on-by-default fixes list.

## Backlog table

Status values: done, partial, missing, unknown (not checked in code or on hardware).

### Frame rate, pacing, stutter

| ID | Issue | Source | Status in our port | Proposed change | Setting | Effort | Parity risk |
| --- | --- | --- | --- | --- | --- | --- | --- |
| F1 | Game locked to 30 fps; users wanted 60 or more | [PCGamesN](https://pcgamesn.com/final-fantasy-xx-2-hd-remaster/modder-releases-60fps-patch-for-ffx), [wccftech](https://wccftech.com/final-fantasy-x2-hd-remaster-pc-untitled-project-mod-version-improves-full-screen-mode/) | done: `frames.target`, `fixed_fps`, vsync, time scale | none; add a "cap" preset list (60, 120, 144, monitor) in the launcher if missing | `frames.target` (exists) | S | none |
| F2 | Cutscene movies are 29.97 fps content; some players want upscaled or 4K movie packs | [Nexus mod 121](https://www.nexusmods.com/finalfantasyxx2hdremaster/mods/121) (snippet) | partial: loose `.webm` files load; decoder speed at 4K not measured | Measure 4K VP9 decode and add a hardware-decode option if it drops frames | `improve.movie_hwdecode` | M | none (picture identical for the same file) |
| F3 | Movie frames land unevenly on a high-refresh screen | [UnX wiki](https://wiki.special-k.info/SpecialK/Custom/UnX) (framerate notes) | unknown: `docs/fps-unlock.md` says a movie was never measured | Present each movie frame for an even time against the audio clock; no interpolation | `improve.movie_pacing` | M | low (timing only) |
| F4 | Stutter from shader and pipeline compiles | [Steam thread](https://steamcommunity.com/app/359870/discussions/0/5738182889154444594) | partial: pipeline cache and warm-up in `src/gfx/wgpu/warm.rs`, `pipecache.rs` | Ship a pre-built cache keyed by driver; log first-seen pipelines | `improve.pipeline_prewarm` | M | none |
| F5 | Hitches on map change | [Steam thread](https://steamcommunity.com/app/359870/discussions/0/5738182889154444594) | partial: measured by `hitch.rs` and `tools/maphitch`; no fix recorded | Stream the next map's assets one tick early | `improve.map_prefetch` | L | medium (load order) |
| F6 | Latency and tearing choices (present mode) | [UnX wiki](https://wiki.special-k.info/SpecialK/Custom/UnX) | partial: vsync on or off only | Add a low-latency present mode (mailbox or fast sync) | `improve.present_mode` | S | none |
| F7 | Long load times when capped at 30 fps | [UnX wiki](https://wiki.special-k.info/SpecialK/Custom/UnX) | unknown: no load-time number for the Rust path | Measure; run the loading screen uncapped | `improve.fast_loading` | M | low |

### Resolution, aspect ratio, screen modes

| ID | Issue | Source | Status in our port | Proposed change | Setting | Effort | Parity risk |
| --- | --- | --- | --- | --- | --- | --- | --- |
| D1 | Full Screen is not real fullscreen; Alt+Tab and mode changes are rough | [wccftech](https://wccftech.com/final-fantasy-x2-hd-remaster-pc-untitled-project-mod-version-improves-full-screen-mode/), [Special K forum](https://discourse.special-k.info/t/final-fantasy-x-crashing/2294) | partial: the window, borderless and "Full Screen" work but `ChangeDisplaySettingsA` is not applied (`docs/player.md`) | Real borderless-flip and optional exclusive mode; Alt+Enter toggle; restore on Alt+Tab | `improve.screen_mode` | M | none |
| D2 | Wrong window size on scaled displays | [wccftech](https://wccftech.com/final-fantasy-x2-hd-remaster-pc-untitled-project-mod-adds-audio-language-selection-dpi-scaling-fixes/) | done: `dpi-aware` fix | none | `dpi-aware` (exists) | none | none |
| D3 | No ultrawide: black bars at 21:9 and 32:9 | [PCGW SUWSF file](https://community.pcgamingwiki.com/files/file/2432-final-fantasy-xx-2-hd-remaster-21x9-suwsf), [SUWSF](https://github.com/PhantomGamers/SUWSF) | partial: `ultrawide` fix exists, off by default; minimap is empty (known bug, `docs/ultrawide.md`) | Fix the minimap viewport; add HUD edge anchoring | `ultrawide` (exists), `improve.hud_anchor` | M | medium (frustum, culling pop-in) |
| D4 | Aspect ratios other than 16:9 and 16:10 (4:3, portrait, 48:9) | [SUWSF](https://github.com/PhantomGamers/SUWSF) | missing: only wider than 16:9 is handled | Test narrower windows; keep the 16:9 box | `improve.aspect_modes` | M | low |
| D5 | Resolution is the window size only; no render scale on the original path | [PCGW SUWSF file](https://community.pcgamingwiki.com/files/file/2432-final-fantasy-xx-2-hd-remaster-21x9-suwsf) (snippet) | partial: `render_scale` exists for the enhanced path only (`docs/renderer.md`) | Render the game's targets at N times the window, resolve down | `improve.render_scale` | M | medium (post-process sizes) |
| D6 | UI looks soft at high resolution | [vaporlens summary](https://vaporlens.app/app/359870/final_fantasy_x_x_2_hd_remaster.md) | unknown: the UI keeps a 16:9 1080-based camera | Draw Iggy UI at the output size, not 1080p scaled | `improve.ui_native_res` | M | medium |
| D7 | HDR and Windows AutoHDR | [UnX wiki](https://wiki.special-k.info/SpecialK/Custom/UnX) | missing | HDR10 swap chain with a tone-map option | `improve.hdr` | L | low |
| D8 | Closing the window quits at once, no confirm | `docs/player.md` | partial (known gap) | Ask first, as the original does | `improve.quit_confirm` | S | none |

### Graphics options

| ID | Issue | Source | Status in our port | Proposed change | Setting | Effort | Parity risk |
| --- | --- | --- | --- | --- | --- | --- | --- |
| G1 | See D5 (render scale); listed here for the graphics page | see D5 | see D5 | see D5 | `improve.render_scale` | M | medium |
| G2 | AA choice: game offers MSAA, FXAA, SMAA; players want better | [vaporlens summary](https://vaporlens.app/app/359870/final_fantasy_x_x_2_hd_remaster.md) | partial: game's own settings replayed with 0-pixel diffs (`docs/host.md`); enhanced TAA, FXAA, FSR 3 have no launcher switch | Launcher page for the enhanced AA modes | `improve.aa_mode` | S | none for the game's modes; enhanced path is not parity |
| G3 | No anisotropic filtering control | PCGamingWiki settings table (snippet; page not read) | missing: no sampler override found in the repo | Force 8x or 16x on the wgpu samplers | `improve.anisotropy` | S | low (pixels differ, state does not) |
| G4 | Texture injection and dumping as UnX does | [UnX wiki](https://wiki.special-k.info/SpecialK/Custom/UnX), [UnX releases](https://github.com/Kaldaien/UnX/releases) | partial: loose files work; UnX's `inject/textures/*.dds` form is not read (`docs/mods.md`) | Read UnX-hash `.dds` packs; add a dump command | `improve.texture_inject` | M | none when off |
| G5 | Texture quality and VRAM use | [UnX releases](https://github.com/Kaldaien/UnX/releases) | unknown: 64-bit process has no 4 GB cap; VRAM use not measured | Measure peak VRAM; log it | `improve.vram_log` | S | none |
| G6 | Green or black cutscene screens from a VRAM bug | [Steam thread](https://steamcommunity.com/app/359870/discussions/0/3808408747682010503), [Steam thread](https://steamcommunity.com/app/359870/discussions/0/2957165853988056373) | unknown: our movie path is a different decoder, so the original cause should not apply | Soak-test long sessions with movies; add a fallback to software decode | `improve.movie_fallback` | S | none |

### Controls

| ID | Issue | Source | Status in our port | Proposed change | Setting | Effort | Parity risk |
| --- | --- | --- | --- | --- | --- | --- | --- |
| C1 | Mouse cursor stays on screen with a pad, or leaves the window | [UnX wiki](https://wiki.special-k.info/SpecialK/Custom/UnX) | partial: `ShowCursor` and `ClipCursor` forward to Windows; no hide logic | Hide on pad input or after idle time; optional confine | `improve.cursor` | S | none |
| C2 | Button icon set and remapping | [UnX wiki](https://wiki.special-k.info/SpecialK/Custom/UnX) | missing | PlayStation or Xbox glyph choice; a remap file | `improve.pad_icons`, `improve.pad_map` | M | low (input layer) |
| C3 | Confirm and cancel swapped on some pads | [UnX wiki](https://wiki.special-k.info/SpecialK/Custom/UnX) | partial: `xinput-slot-order` done; swap not checked | Setting to swap A and B | `improve.pad_swap` | S | none |
| C4 | Pads do not work or vibration fails | [vaporlens summary](https://vaporlens.app/app/359870/final_fantasy_x_x_2_hd_remaster.md) | partial: `xinput-slot-order`, `rumble-graded` shipped; no real hardware test (`docs/player.md`) | Test Xbox, DualSense, Steam Input on real hardware; native DualSense path | `improve.pad_native` | M | low |
| C5 | No keyboard rebinding | PCGamingWiki settings table (snippet) | missing | Remap file for keys | `improve.key_map` | M | low |
| C6 | Hotkeys: soft reset, speed boost, quick save | [UnX wiki](https://wiki.special-k.info/SpecialK/Custom/UnX) | partial: fast and slow time exist; no soft reset or quick save | Soft reset first; quick save last (state risk) | `improve.soft_reset`, `improve.quicksave` | M | high for quick save, low for reset |

### Audio, saves, crashes, content

| ID | Issue | Source | Status in our port | Proposed change | Setting | Effort | Parity risk |
| --- | --- | --- | --- | --- | --- | --- | --- |
| A1 | Japanese voices with English text | [PC Gamer](https://www.pcgamer.com/final-fantasy-x-x-2-modded-to-support-mixing-japanese-audio-and-english-text), [vaporlens summary](https://vaporlens.app/app/359870/final_fantasy_x_x_2_hd_remaster.md) | done: `docs/voice-language.md` | none | `VoiceLanguage` (exists) | none | none |
| A2 | Audio ending out of step in cutscenes, lost cutscene audio | [Steam thread](https://steamcommunity.com/app/359870/discussions/0/2957165853988056373), [vaporlens summary](https://vaporlens.app/app/359870/final_fantasy_x_x_2_hd_remaster.md) | unknown: sound checked muted and by comparison only (`docs/player.md`) | Log audio versus video drift per movie; fix against the audio clock | `improve.av_sync_log` | M | low |
| A3 | Sound crackle when the game runs slowly | `docs/player.md` | partial (known) | Buffer size setting; underrun counter | `improve.audio_buffer_ms` | S | none |
| A4 | Lost progress, saves overwritten, crash at save spheres | [Steam thread](https://steamcommunity.com/app/359870/discussions/0/4632610393485793078), [vaporlens summary](https://vaporlens.app/app/359870/final_fantasy_x_x_2_hd_remaster.md) | done for writes (`save-write-failure`, `save-atomic-write`); no backups | Rotate the last N copies per slot | `improve.save_backups` | S | none |
| A5 | Crashes (most common complaint) | [vaporlens summary](https://vaporlens.app/app/359870/final_fantasy_x_x_2_hd_remaster.md), [speedrun.com guide](https://speedrun.com/ffx/guide/oyi9n) (snippet), [UnX releases](https://github.com/Kaldaien/UnX/releases) | partial: log exists; 4 GB patch and Intel IME fixes do not apply to a 64-bit port | Report bundle command; crash log folder | `improve.report_bundle` | S | none |
| A6 | Cutscenes cannot be skipped | [vaporlens summary](https://vaporlens.app/app/359870/final_fantasy_x_x_2_hd_remaster.md), [Fahrenheit](https://github.com/fahrenheit-crew/fahrenheit) (links a cutscene remover) | missing | Hold-to-skip for seen cutscenes | `improve.cutscene_skip` | M | high (event flags) |
| A7 | Intro logos and boot wait | PCGamingWiki settings table (snippet) | missing | Skip the publisher logos | `improve.skip_logos` | S | low |
| A8 | Memory growth over a long session | [vaporlens summary](https://vaporlens.app/app/359870/final_fantasy_x_x_2_hd_remaster.md) | unknown | Soak test; record resident memory | `improve.mem_log` | S | none |
| A9 | Steam overlay deadlocks and overlay textures | [UnX releases](https://github.com/Kaldaien/UnX/releases) | unknown: no overlay test recorded | Test with the overlay on; document | none | S | none |

## What the popular fixes do

- **UnX (Special K plugin).** Borderless flip or exclusive fullscreen, DPI fix, audio language per
  channel, texture inject and dump, gamepad remap and icon sets, cursor hiding, speed hack.
  Notes say it is not compatible with newer Special K builds. Our counterpart: rows D1, D2, G4, C1,
  C2, A1. [wiki](https://wiki.special-k.info/SpecialK/Custom/UnX), [releases](https://github.com/Kaldaien/UnX/releases).
- **Fahrenheit.** A reverse-engineering project and mod framework for the same game, with its own
  file loader; it excludes UnX and EFL together. We use our own mod API instead
  (`docs/mods.md`). [repo](https://github.com/fahrenheit-crew/fahrenheit).
- **SUWSF ultrawide file.** A byte-pattern widescreen plugin; reports say it works for X-2 and not
  reliably for X. Our `ultrawide` fix is the replacement. [repo](https://github.com/PhantomGamers/SUWSF).
- **60 fps mods.** Seen as videos only, with collision and animation issues; nothing public was
  confirmed. Our FPS unlock covers this. [PCGamesN](https://pcgamesn.com/final-fantasy-xx-2-hd-remaster/modder-releases-60fps-patch-for-ffx).

## Rules for every row

1. A new setting lives in `mods/ffx-rust.improvements/settings.default.toml`, default off.
2. With every setting off, the parity gates (oracle tests, replays, pixel compares against the
   pinned originals) must pass unchanged; a row is not done until that is shown.
3. A row with parity risk medium or high gets a replay or test that runs with the setting on,
   so its change is known and not a surprise.
4. Hardware rows (C4, D1, D7) need a real-machine check; the hidden-desktop harness cannot
   judge them.
