# Music id to track map

Which FMOD track a music id plays, and which scripts use each id. Derived
from `FFX.exe` and the shipped event scripts; names and ids only.

## How an id becomes a track

1. A script native (`Native_MusicLoad` 0x0102, `Native_MusicPlay` 0x0104,
   `Native_0166_MusicStart`, `Native_017c`/`017d_MusicMultiStart`,
   `Native_017e_MusicCrossStart`, `Native_01e7_MusicPhraseStart`), the event
   header's music word (`AtelEventLoadMusic` 0x00865a60) or code in
   `FFX.exe` passes a music id below 0xb6 to `SndMusicRead`/`SndMusicStart`
   (0x00886960, 0x00886a20), which send FMOD commands 0x28/0x27
   (`docs/formats/sound.md`).
2. `FmodMusic_getState` (0x00708be0) turns the id into an event index with
   `g_FmodMusic_EventByMusicId` (0x00b4f1c8): 182 `i32`, -1 for none. 92 ids
   have an event; the other 90 (0-9, 47, 52-127, 173, 175, 180) play nothing
   on PC (music ids above 0xb5 are ignored).
3. The index is the event's position in `ffx_music.fev`, group `music`
   (the order of the `STRR` names; checked against the `LGCY` event
   records), which is also the order of the 89 samples in
   `ffx_music_bank00.fsb`. The PS2 project (`ffx_music_ps2.fev`, the
   "Original" soundtrack) has the same 89 names in the same order, so one id
   table serves both.

Three events have two ids: 149 and 160 (`1_20_hum_of_the_fayth`), 166 and
181 (`3_14_raid`), 157 and 179 (`4_13_song_of_prayer_spira`).

Other numbers next to a music id are not ids. In `Native_017e_MusicCrossStart`
the second argument is the cross-fade in frames (240 or 120); in the event
header's music word the high half is the fade in frames (240, 120) and 256 as
the low half means "fade out"; `Native_0185`/`0187` take tempo and pitch.

## Where ids come from

- 230 of the 758 scripts (event `.ebp` and monster AI) call a music native.
  No monster AI script does. `tools/music-script-scan.py` reads the id from
  the `pushimm` that pushed it.
- 54 event headers carry a music word (negative: id in the low half).
  Only `AtelEventLoadMusic`'s negative case reads it.
- `FFX.exe` fixes three: 16 (the battle music slot: `Atel_BattleMusicStep`
  0x00862470; battle data sent with `iMusicDataSend`), 138 (`0x8a`, victory
  fanfare) and 140 (`0x8c`, game over), the last two as the battle end's
  music (`docs/formats/battle.md`).
- 20 scripts start music from a variable (`pushv`/`pushva`); the Luca theater
  (`lchb1200`) plays `V18[n]`, a 92-entry id list in its data
  (`M01`..`M92`, "Theater" column).

## Table

Names are the FMOD event names. "Field scripts" are the scripts whose
literal ids start (play) or load the track; up to six are shown. Debug and
test scripts (`test*`, `dbg_*`, `scene*`, ...) are listed too.

| Event | Name | Music id(s) | Field scripts (play/load) | Event header | Code | Theater |
|---|---|---|---|---|---|---|
| 0 | `1_02_zanarkand` | 130 | azit0300, gameover, loopdemo, test01, znkd0600 | - | - | M01 |
| 1 | `1_03_prelude` | 48 | cdsp0000, znkd1000 | - | - | M02 |
| 2 | `1_04_tidus_s_theme` | 161 | endg0100, mcfr0300, swin0000, swin0200, test20, znkd1400 | - | - | M03 |
| 3 | `1_05_otherworld` | 49 | sins0600 | - | - | M75 |
| 4 | `1_06_run` | 165 | bika0300, bvyt0000, hiku0800, nagi0500, stbv0100, znkd0801 +1 | - | - | M04 |
| 5 | `1_08_creep` | 44 | bjyt0000, bjyt0200, bjyt1200, dbg_nagi0000, nagi0000 | - | - | M05 |
| 6 | `1_09_battle_theme` | 16 | bjyt0200, testpub1 | - | battle music slot | M06 |
| 7 | `1_10_victory_fanfare` | 138 | 200thunder_kami0400, cdsp0200, dbg_nagi0000, kami0400, nagi0000 | - | victory fanfare | M10 |
| 8 | `1_11_game_over_oneshot` | 140 | gameover | - | game over | M08 |
| 9 | `1_12_out_of_the_frying_pan` | 18 | bjyt0400, cdsp0700, mcyt0200, test01, test32 | - | - | M09 |
| 10 | `1_13_leap_in_the_dark` | 11 | bjyt0400, bsvr0200, hiku0000, hiku0800, kami0300, luca0100 +6 | - | - | M11 |
| 11 | `1_14_underwater_ruins` | 31 | genk0900 | cdsp0700 | - | M12 |
| 12 | `1_15_oui_are_al_bhed` | 163 | cdsp0000 | - | - | M41 |
| 13 | `1_16_enemy_attack` | 12 | bjyt0200, bjyt0400, bvyt0900, cdsp0000, cdsp0200, cdsp0700 +20 | - | - | M07 |
| 14 | `1_17_the_blitzers` | 24 | bsil0000, lchb0201, lchb0700, lchb0800, lchb0801, lchb0803 +3 | - | - | M13 |
| 15 | `1_18_besaid` | 39 | bsil0200, bsil0400, bsil0600, bsil0700, scene3, test01 | - | - | M15 |
| 16 | `1_19_spira_unplugged` | 22 | bsvr0000, bsvr0002, bsvr0200, bsvr0900, ptkl1300, ptkl1400 +4 | kami0100, ptkl0200, ptkl0600 | - | M16 |
| 17 | `1_20_hum_of_the_fayth` | 149, 160 | bsyt0000, bsyt0001, endg0100, guad0600, guad0700, kino0900 +3 | djyt0300, klyt0300, klyt0500, klyt0600, klyt0700, klyt0900 | - | M91, M89 |
| 18 | `1_21_phantoms` | 17 | maca0000, maca0200, maca0300, maca0500, mcyt0000, test01 +1 | - | - | M17 |
| 19 | `1_22_the_trials` | 23 | bsyt0100, djyt0600, dome0700, mcyt0500, test01 | bvyt1100, klyt1000 | - | M18 |
| 20 | `1_23_hymn_valefor` | 156 | bsyt0100, bsyt0500, bsyt0600 | - | - | M85 |
| 21 | `1_24_the_summoning` | 13 | bsvr0001, test20 | - | - | M19 |
| 22 | `1_25_braska_s_daughter` | 32 | bsvr0100, mtmm0000, scene2, ssbt0300 | - | - | M20 |
| 23 | `1_26_good_night_oneshot` | 143 | bsvr0200, djyt0200, djyt0800, guad0100, kami0100, kami0200 +6 | - | - | M22 |
| 24 | `2_01_yuna_s_theme` | 136 | azmm0000, bsil0100, bsvr0000, djyt0100, luca0600, mcfr1200 +6 | - | - | M21 |
| 25 | `2_02_sprouting` | 128 | genk0000, genk0100, genk0600, genk1300, genk1500, kino0400 +2 | genk0000, genk0100, genk1500, genk1600 | - | M24 |
| 26 | `2_04_silence_before_the_storm` | 139 | klyt0000, mcfr0000, mcfr0300, mcfr0400, mtgz0700, nagi0500 +1 | mcfr0100, mcfr0200, mtgz0600 | - | M26 |
| 27 | `2_05_song_of_prayer_ifrit` | 154 | klyt1100 | - | - | M83 |
| 28 | `2_06_luca` | 147 | lchb0000, lchb0200, lchb0201, lchb0400, lchb1200, lchb1300 +3 | - | - | M29 |
| 29 | `2_08_unwavering_decision` | 10 | bltz0200, bsil0400, cn_bltz0200, dome0100, kino0000, kino0100 +14 | dome0000 | - | M23 |
| 30 | `2_09_the_splendid_performance` | 129 | lchb0000, lchb0200, lchb0400, lchb0800, lchb1300, psvcn_lchb0800 | - | - | M30 |
| 31 | `2_10_confrontation` | 35 | klyt0300, lchb0801 | - | - | M27 |
| 32 | `2_11_blitz_off` | 27 | bltz0000, bltz0001, bltz0002, bltz0004, cn_bltz0000, psv_bltz0000 +1 | - | - | M32 |
| 33 | `2_12_auron_s_theme` | 146 | dome0500, lchb0500, luca0600, msmm0000, sins0600 | - | - | M31 |
| 34 | `2_13_mi_ihen_road` | 19 | mihn0000, mihn0200, mihn0400, mihn0500, mihn0600, mihn0700 +4 | - | - | M33 |
| 35 | `2_14_brass_de_chocobo` | 38 | dbg_nagi0000, lmyt0000, mihn0000, mihn0200, mihn0400, mihn0500 +4 | - | - | M34 |
| 36 | `2_15_travel_company` | 133 | maca0100, mihn0300 | - | - | M35 |
| 37 | `2_16_permitted_passage_oneshot` | 33 | mihn0600 | - | - | M78 |
| 38 | `2_17_seymour_s_theme` | 34 | guad0500, guad0600, guad0601, kino0000, mcyt0600, stbv0100 | - | - | M36 |
| 39 | `2_18_twilight` | 45 | kimm0000, sins0400, sins0900, znkd0700 | - | - | M73 |
| 40 | `2_19_djose_temple` | 132 | djyt0100 | - | - | M38 |
| 41 | `2_20_song_of_prayer_ixion` | 152 | djyt0700, djyt0900, test01 | - | - | M81 |
| 42 | `2_21_wanna_ride_the_ciparph` | 20 | genk0200, genk0400, genk0600, genk1000, genk1300 | - | - | M39 |
| 43 | `2_22_rikku_s_theme` | 30 | genk1500, scene4, scene6 | - | - | M40 |
| 44 | `2_23_guadosalam` | 36 | guad0000, guad0100, guad0200, guad0300, guad0400, ikai0000 | - | - | M42 |
| 45 | `3_01_thunder_plain` | 29 | kami0000, kami0300 | - | - | M43 |
| 46 | `3_02_ject_s_theme` | 51 | bvmm0600, slmm0200, stmm0100 | - | - | M44 |
| 47 | `3_03_macalania_forest` | 14 | genk0100, mcfr0000, mcfr0900, mcfr1100 | mcfr0500, mcfr0600, mcfr0700, mcfr0800, mcfr0900 | - | M51 |
| 48 | `3_04_sea_of_mists` | 170 | maca0200 | - | - | M63 |
| 49 | `3_06_seymour_s_ambition` | 26 | mcyt0600, mtgz0200, test01 | - | - | M55 |
| 50 | `3_07_song_of_prayer_shiva` | 155 | maca0400, mcyt0000, test01 | - | - | M84 |
| 51 | `3_09_blazing_desert` | 40 | bika0000, bika0300 | bika0100, bika0200, bika0300 | - | M45 |
| 52 | `3_10_crisis` | 28 | bika0300, hiku1500, kino0000, kino0100, kino0200, kino0500 +4 | azit0000, azit0300, bika0400 | - | M59 |
| 53 | `3_11_the_truth_revealed` | 41 | azit0400, dome0400, dome0600, sins0600, test01 | - | - | M64 |
| 54 | `3_12_start` | 131 | hiku0000, hiku0800, hiku0801, hiku1600, hiku1900, hiku2000 +1 | - | - | M60 |
| 55 | `3_13_marriage_ceremony_oneshot` | 167 | bvyt0000 | - | - | M46 |
| 56 | `3_14_raid` | 166, 181 | bvyt0000, ssbt0000, test21 | - | - | M47 |
| 57 | `3_15_tragedy_oneshot` | 168 | bvyt0000 | - | - | M48 |
| 58 | `3_16_i_can_fly_oneshot` | 169 | bvyt0000 | - | - | M49 |
| 59 | `3_17_path_of_repentance` | 135 | bvyt0900 | - | - | M52 |
| 60 | `3_18_song_of_prayer_bahamut` | 150 | bvyt1300 | - | - | M90 |
| 61 | `3_19_time_of_judgment` | 174 | bvyt0500, kino0000, kino0200, stbv0100 | kino0800 | - | M37 |
| 62 | `3_20_my_father_s_murderer` | 137 | bvyt0500 | - | - | M67 |
| 63 | `4_01_yuna_s_decision` | 134 | dbg_nagi0000, isho0000, nagi0000, test35, test36 | - | - | M57 |
| 64 | `4_02_lulu_s_theme` | 171 | nagi0500 | - | - | M70 |
| 65 | `4_03_brave_advancement` | 21 | - | full_nagi0700, nagi0700 | - | M53 |
| 66 | `4_04_song_of_prayer_bodyguard` | 153 | nagi0600 | - | - | M82 |
| 67 | `4_05_people_of_the_north_pole` | 37 | genk0000, luca0400, mtgz0000, mtgz0100, mtgz0200 | mtgz0200 | - | M50 |
| 68 | `4_06_song_of_prayer_the_lonzo` | 158 | mtgz0100 | - | - | M87 |
| 69 | `4_07_wandering_flame` | 15 | bsil0000, ikai0600, ikai0800, kino0400, kino0700, lchb0500 +2 | slik1000 | - | M14 |
| 70 | `4_08_someday_the_dream_will_end` | 141 | dbg_nagi0000, hiku0000, hiku0800, kino0900, nagi0000, sins0600 +4 | zkrn0100, zkrn0200 | - | M25 |
| 71 | `4_09_song_of_prayer_yunalesca` | 159 | dome0300, dome0400, dome0500, dome0600, dome0700, test01 | - | - | M88 |
| 72 | `4_10_challenge` | 145 | dome0600, kino0300, mtgz0200, omeg0100 | - | - | M61 |
| 73 | `4_11_at_the_end_of_the_abyss` | 162 | hiku0000, hiku0800, omeg0000 | - | - | M62 |
| 74 | `4_12_darkness` | 172 | bvyt1300, lmyt0100 | omeg0100 | - | M66 |
| 75 | `4_13_song_of_prayer_spira` | 157, 179 | hiku0801, hiku1500 | - | - | M86, M92 |
| 76 | `4_14_the_deceased_laugh` | 25 | sins0300 | - | - | M54 |
| 77 | `4_15_seymour_battle` | 42 | sins0300 | - | - | M74 |
| 78 | `4_16_song_of_prayer_anima` | 151 | bjyt1200 | - | - | M80 |
| 79 | `4_17_summoned_beasts_battle` | 176 | matu0000, sins0700 | - | - | M76 |
| 80 | `4_18_decisive_battle` | 50 | sins0700 | - | - | M77 |
| 81 | `m_01_inori_effect` | 178 | sins0600 | - | - | M79 |
| 82 | `m_05_the_temple_band` | 177 | mcyt0200 | - | - | M68 |
| 83 | `m_07_reception_for_great_sage_micah` | 164 | lchb0301 | - | - | M28 |
| 84 | `m_08_the_advancers` | 43 | bsvr0000, maca0200, maca0300, mcyt0000, mcyt0200, sins0200 +1 | - | - | M65 |
| 85 | `m_56_illusion` | 142 | - | - | - | M56 |
| 86 | `m_58_nostalgia` | 144 | znkd0400 | - | - | M58 |
| 87 | `m_69_hum_of_the_fayth_oneshot` | 148 | znkd0400 | - | - | M69 |
| 88 | `m_71_wakka_s_theme` | 46 | - | - | - | M71 |

Events no music id maps to: none
Events started only by debug or test scripts: none
Events no script, header or code starts (reached only through the Luca theater list): 85 `m_56_illusion` (id [142], M56); 88 `m_71_wakka_s_theme` (id [46], M71)
Ids with an event (92 of 182): 10-46, 48-51, 128-172, 174, 176-179, 181
Ids sharing an event: [149, 160] -> 17; [166, 181] -> 56; [157, 179] -> 75

Ids with a literal use but no event: [173]
Scripts that start music from a variable: bsvr0200, dbg_nagi0000, djyt0200, guad0100, kami0100, lchb1200, maca0100, mihn0000, mihn0200, mihn0300, mihn0400, mihn0500, mihn0600, mihn0700, mihn0800, nagi0000, test01, test02, test25, test36

## Limits

- A script that starts music from a variable is only partly resolved (the
  literals it assigns to that variable are in the scan, not tied to the
  call). Variables fed from the save or from `GetNowPlayMusic` (0x01cc) are
  not followed.
- Code ids come from a scan of direct calls with a pushed literal; ids
  passed through function pointers or tables are not found.
- Whether a script path is reachable in play is not checked.

## Tools

```bash
export FFX_GAME_DIR=...
python3 -I tools/music-script-scan.py target/release/ffx.exe scan.json   # about 5 minutes
python3 -I tools/music-map.py target/release/ffx.exe scan.json > map.md
```

`music-script-scan.py` runs `ffx script disasm` on every script;
`music-map.py` reads `FFX.exe`, `ffx_music.fev` and the `.ebp` headers and
prints the table above.
