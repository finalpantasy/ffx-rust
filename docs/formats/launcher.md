# The launcher (`FFX&X-2_LAUNCHER.exe`) and `ffx-rust-launcher`

The Steam game starts `FFX&X-2_LAUNCHER.exe`: a menu that starts FINAL
FANTASY X, X-2 and the extras, and a SETTING dialog that writes the
language, the resolution, the screen mode, the quality preset and the
master volume to `GameSetting.ini`. Without it nothing writes that file
off Windows, and `FFX.exe` (and so ffx-rust) falls back to `Language=jp`
(docs/formats/platform.md, "The settings file"). `ffx-rust-launcher`
(`crates/ffx-launcher`, 2026-11-29) recreates it for Windows, Linux and
macOS.

## The original

A .NET Framework 4 WinForms program (x86, assembly `GameLauncher`,
version 1.0.0.0; SHA-256
`be63d566db4222856f7b95cc4c4789bc9f6105eda2fbd3ba56f10521db9efe91`,
module MVID `71afa31b-a83b-45b1-bb39-4809f88a2591`). Functions below are
cited by type and method (each name is unique in the assembly). Read with
ilspycmd and REA (`inspect_managed_members`); nothing of it is copied.

Its own resources are only an icon and `PathConfig`
(`GameLauncher.Properties.Resources.resources`), an XML of program
names: `IniFile` `GameSetting.ini`, `FFX` `FFX.exe`, `FFX2` `FFX-2.exe`,
`SideStory` `FFX.exe` + `SideStoryParam` `_ECalm`, `LastMission`
`FFX-2.exe` + `FFX2_LASTMISSION`, `Credit` `FFX&X-2_Will.exe`; every
other parameter empty. Everything the player sees comes from the game's
`data/metamenu.vbf` (`Program.Main` opens `data\MetaMenu.vbf`, read with
its own VBF reader, `VBFTool.VirtuosBigFileReader`; the same format as
docs/formats/vbf.md):

| File (under `MetaMenu/PS3Data/`) | What |
|---|---|
| `MenuMetaMenu/MenuActiveRects.xml` | the menu's size and its seven entries: rectangle, highlight picture, method to call |
| `MenuMetaMenu/SettingsLoc.xml` | per language: window titles, the dialog's font and texts |
| `MenuMetaMenu/<lang>/titlemenu.png`, `btn_*.png` | the menu picture and the highlighted entries, 1280 × 720; `<lang>/360p/` the 640 × 360 ones |
| `MenuMetaMenu/speaker_on.png`, `speaker_off.png` | the dialog's mute button |
| `MenuMetaMenu/metamenu.ogg` | the music |
| `MenuMetaMenu/metaMenu_SFX_Move.VAG`, `metaMenu_SFX_Comfirme.VAG` | the sounds of an entry under the mouse and of a click (PS-ADPCM, 48 kHz) |
| `MenuCredit/credits_1280.png`, `<lang>/credits_logo.png`, `scollbar.png`, `button_{up,over,down}.png` | the staff roll |
| `../GameData/PS3Data/MenuCreditsText/credit.dat` | the staff list (below) |

`<lang>` is the language's folder (`Program.LanguagePath`): `en` → `us`,
`es` → `sp`, the others as they are (`fr de it jp kr ch`). Text files are
read as UTF-8 after their first three bytes (`Program.LoadVBFUTF8Text`:
the BOM each has).

### Start (`Program.Main`, `Program.InitGlobalConfig`)

1. One instance: `RegisterWindowMessage("822CE147-7153-40B5-B587-10B8D0A05D15")`
   and a 4-byte file mapping `2BB0BCBC-A134-44E0-8DCC-8FC3FAE4A7E9`; when
   it exists already, that message goes to the running launcher's window
   (it comes to the front) and the second one ends.
2. `data\MetaMenu.vbf` beside the program (`Application.StartupPath`);
   unreadable: a message box with Win32 error 13's text ("The data is
   invalid") and the end.
3. The settings folder: `Environment.SpecialFolder.Personal` +
   `SQUARE ENIX\FINAL FANTASY X&X-2 HD Remaster\`, created
   (`SHCreateDirectory`); `FFX.exe` spells the first folder `Square Enix`.
4. The language when the file names none, from `GetUserDefaultLangID`:
   0x1404, 0x0c04, 0x0404 (Chinese of Macao, Hong Kong, Taiwan) `ch`; else
   by the primary language (`id & 0x3f`): 0x0c `fr`, 0x07 `de`, 0x10 `it`,
   0x0a `es`, 0x11 `jp`, 0x12 `kr`, anything else `en` (Simplified Chinese
   too).
5. `Program.LoadIniFile()` (below): the file's `Language` wins; when it has
   none, the detected one is put into the settings **in memory only**.
6. The screen: `Screen.PrimaryScreen.WorkingArea`; `Program.IsSmall` when it
   is under 720 high (the program is not DPI-aware, so these are scaled
   pixels). The display modes (`Program.RetriveMonitorResolutions`):
   `EnumDisplayDevices` until the device with `DISPLAY_DEVICE_PRIMARY_DEVICE`,
   then every `EnumDisplaySettings` mode of it as `WxH`, each once.

### The menu (`MainForm`)

`MainForm.InitializeActiveRect` reads `MenuActiveRects.xml` with the
condition `Program.XmlNodeSelectorCondition`,
`[(not(@language) or @language='<lang>') and not(@small)]` (the last part
left out on a small screen): the first matching child in document order,
so a small screen takes the `small="true"` values, which come first.

| Entry (`OnClick`) | Rectangle (1280 × 720) | Small (640 × 360) | Does |
|---|---|---|---|
| `OnFFXClicked` | 102, 129, 334 × 60 | 67, 63, 167 × 30 | `FFX.exe` |
| `OnSideStoryClicked` | 102, 211, 334 × 60 | 67, 104, 167 × 30 | `FFX.exe _ECalm` (Eternal Calm) |
| `OnFFX2Clicked` | 102, 293, 334 × 60 | 67, 146, 167 × 30 | `FFX-2.exe` |
| `OnLastMissionClicked` | 102, 375, 334 × 60 | 67, 187, 167 × 30 | `FFX-2.exe FFX2_LASTMISSION` |
| `OnCreditClicked` | 102, 458, 334 × 60 | 67, 229, 167 × 30 | `FFX&X-2_Will.exe` (CREDITS & BONUS AUDIO) |
| `OnCredit2014Clicked` | 81, 523, 371 × 27 | 41, 263, 204 × 14 | the staff roll (ADDITIONAL CREDITS) |
| `OnConfigClicked` | 81, 559, 371 × 27 | 41, 278, 204 × 14 | the SETTING dialog |

The window (`MainForm_Load`): a fixed border without maximize box, the
client area the background's size, centred in the working area, titled
`<Title>` of `SettingsLoc.xml`. `MainForm.OnPaint` draws the background,
"Version 1.0.0" bottom right (Arial 16, 12 small; a path outlined in black
at alpha 128 (200 small), pen 2 (1.5), filled white at alpha 200 (240)),
and the highlight picture of the entry under the mouse.
`MainForm.OnMouseMove` plays the move sound when the mouse enters an
entry; a click (`Form1_MouseClick`, any button) plays the confirm sound
and calls the entry's method.

Starting a program (`MainForm.RunExeAndExit`): `ShellExecute(NULL, NULL,
cmd, param, NULL, SW_SHOWNORMAL)`, a bare file name, so from the working
folder (the game folder when Steam starts the launcher); the environment
is the launcher's (Steam's `SteamAppId`). Success: the launcher closes
once the confirm sound has stopped (`MainForm.CloseAfterSeStopped`, polled
every 50 ms). Failure with `ERROR_FILE_NOT_FOUND`, `ERROR_PATH_NOT_FOUND`
or `ERROR_BAD_FORMAT`: a message box with the system's text, and the menu
stays.

Sound (`MainForm.InitializeFmodResources`, FMOD Ex, two channels): the
music from the start, looped from 5487 ms to 117308 ms
(`Sound.setLoopPoints`), at `MusicVolume / 100` × master; the sounds on
the other channel (each cuts the one before) at `SFXVolume / 100` ×
master. Master is `MasterVolume / 100`, 0 unless `Mute` is `Off`
(`MainForm.OnVolumeChanged`). `MusicVolume` and `SFXVolume` (default 100)
are read once at start; the launcher never writes them.

### The SETTING dialog (`ConfigWindow`, `ConfigForm`)

A modal window titled `<ConfigTitle>`, its client area the form's
425 × 480 (with a scroll bar on a screen less high), centred on the menu.
White, controls at (from `ConfigForm.InitializeComponent`):

| Control | Where | What |
|---|---|---|
| `label1` | 20, 12 | "Language", 15.75 pt, colour 2, 56, 130 |
| `label2` + `comboBox1` | 22, 52 / 195, 50, 199 × 24 | "Text": English, Français, Deutsch, Italiano, Español, 日本語, 繁體中文, 한국어 (`en fr de it es jp ch kr`) |
| `label4` | 20, 104 | "Audio", as `label1` |
| `label5` | 23, 148 | "Master volume" |
| `pictureBox2` | 21, 192, 32 × 32 | the speaker: a click mutes and unmutes |
| `label10`, `trackBar1`, `label11` | 65, 198 / 83, 186, 147 × 45 / 231, 198 | "-", 0..100 with ticks every 10 on both sides, "+" |
| `label12` | 255, 191, 46 × 35 | the volume, sunken, centred |
| `label6` | 20, 238 | "Video", as `label1` |
| `label7` + `comboBox3` | 22, 277 / 235, 275, 160 × 24 | "Resolution" |
| `label8` + `comboBox4` | 21, 314 / 235, 311, 160 × 24 | "Screen mode": `SM_WINDOW` Window Mode, `SM_FULLSCREEN` Full Mode, `SM_BORDERLESS` Borderless Mode |
| `label9` + `comboBox5` | 22, 353 / 235, 350, 160 × 24 | "Video Quality Setting": `VQ_LOW` Low, `VQ_MEDIUM` Medium, `VQ_HIGH` High, `VQ_CUSTOM` Custom |
| `panel1` | 0, 400, 430 × 4 | a sunken line |
| `button1`, `button2`, `button3` | 40 / 160 / 280, 425, 100 × 28 | OK (Enter), Cancel (Esc), Apply |

Labels are 9.75 pt Microsoft Sans Serif unless said. `ConfigForm_Load`
replaces each `<Text Control="...">` of the language in `SettingsLoc.xml`,
names the choices by `<Text Key="...">`, and switches every control to
`<Font>` (MS Shell Dlg, Microsoft YaHei for `ch`, MS PGothic for `jp`).
The resolutions are the 26 the form knows, in its order (640x480,
720x480, 720x576, 800x600, 1024x768, 1152x864, 1280x720, 1280x768,
1280x800, 1280x960, 1280x1024, 1360x768, 1366x768, 1600x900, 1600x1024,
1600x1200, 1680x1050, 1920x1080, 1920x1200, 1920x1440, 2560x1440, 1664x936,
1440x576, 1440x900, 2560x1440 again, 3840x2160), less those the primary
display has no mode for.

Filling it (`ConfigForm.LoadConfiguration`, after `Program.LoadIniFile()`
reads the file again; `ConfigForm.SetComboBoxSelected`):

- `Language`: that item, else English (default `en`);
- `Resolution`: the item with that text (exact, then without case), else
  the first offered one stays chosen (default `1280x720`);
- `ScreenMode`: that item, else `SM_WINDOW`;
- `Quality` (default `VQ_MEDIUM`): that item; an unknown value is added as
  an item of that key named "Custom" and chosen; `VQ_CUSTOM` leaves the
  list unless it is the one chosen;
- `MasterVolume` (`int.Parse`, default 100) and `Mute` (anything but `Off`
  is muted).

The track bar and the speaker change the music's volume at once
(`Program.OnVolumeChanged`). OK (`ConfigForm.button1_Click`) and Apply
(`button3_Click`) run `ConfigForm.SaveConfiguration`: `Language`,
`Resolution`, `ScreenMode`, `Quality`, `Mute` (`On`/`Off`),
`MasterVolume` set in this order, then `Program.SaveIniFile()`. OK then
closes; Cancel closes without saving. When the dialog closes
(`MainForm.OnConfigClicked`), a language other than the one it opened
with reloads the menu's pictures and title; the file is read again and
the volume set from it.

### The settings file (`Program.LoadIniFile(string)`, `Program.SaveIniFile(string, Dictionary)`)

`Documents\SQUARE ENIX\FINAL FANTASY X&X-2 HD Remaster\GameSetting.ini`.
The launcher keeps every key it reads, in a `Dictionary<string, string>`
whose order is the file's, keys it adds at the end.

- **Read:** `File.ReadAllLines` (a byte order mark picks UTF-8, UTF-16 or
  UTF-32, else UTF-8 with invalid bytes as U+FFFD; lines end at CR LF, LF
  or CR). Each line is matched against
  `^[ \t]*(.+?)[\t ]*=[\t ]*(.+?)[\t ]*$`; lines that don't match (no `=`,
  an empty key or value, comments) are dropped. Keys keep their case. A
  key twice makes `Dictionary.Add` throw and the whole file read as null,
  as a missing file does. `Resolution`'s `*` becomes `x`. Edge cases of the
  pattern (the backtracking engine's order): `a= ` has the value `" "`,
  `  =x` the key `" "`, `a==` the value `=`.
- **Write:** every entry as `Key=Value` and CR LF, UTF-8 without a BOM
  (`File.WriteAllLines`), `Resolution`'s `x` back to `*`. Null settings
  write nothing.

So a file the game wrote (LF, every key, docs/formats/platform.md) comes
back with CR LF, the six keys changed in place, every other key and the
key bindings untouched. With no file, OK writes only the six keys,
`Language` first (the game adds the rest with its defaults the first time
it saves). Pressing a game in the menu without ever saving leaves the
file as it is: with no file, the game starts in Japanese. ffx-rust's
launcher differs here (below).

### Icons

The program's icon (the Win32 resources: one `RT_GROUP_ICON`, id 32512,
seven 32-bit images of 16, 24, 32, 48, 64, 128 and 256 pixels) is the
FINAL FANTASY X|X-2 HD Remaster logo in a white rounded square. Each form
sets its own window icon from its .NET resources
(`InitializeComponent`: `Icon =
componentResourceManager.GetObject("$this.Icon")`): `MainForm`'s
(`GameLauncher.MainForm.resources`) is the program's icon, image for
image; `ConfigWindow`'s (`GameLauncher.ConfigWindow.resources`) is its
own, one 256-pixel image of the logo's artwork without the title on an
opaque white square.

### The staff roll (`CreditForm`, `StaffBinParser`)

A borderless window the size of `credits_1280.png` (1100 × 560; halved,
with the logo and close buttons, on a small screen) centred on the menu,
fading in and out by 0.05 every 25 ms. `credit.dat`
(`StaffBinParser.Load`, little-endian): `u16` text base, `u16` rows; per
row a `u8` column count and per column an `i32` offset from the base to a
text: `u8` bold flag (unused), `u16` length + 1, then the UTF-8 bytes XOR
0x5b. Layout (`CreditForm.AddLine`): the logo, then each row (an empty
one as `" "`), its columns centred in equal parts of the width; lines
start at 64 (the form's height 194 / 3 when the constructor runs) and
advance by their tallest element + 10 (+4 small). Texts are Arial 18 pt
bold measured, drawn as a path of em 18 px outlined in black (pen 3, 2
small) and filled white. `CreditForm.OnPaint` hides the text above row 52
and below 52 from the bottom, fading it over the next 150 rows (80 small);
the scroll bar's block runs at x 1072 from 52 to 478. The wheel scrolls
`delta / 5` rows, Up and Down a tenth of the height, Page Up and Page Down
eight tenths, Home and End to the ends; dragging at the bar's x
(`CreditForm_MouseMove`) sets the position; the close button
(top right) or Esc fades it out.

## ffx-rust-launcher

`crates/ffx-launcher`, binary `ffx-rust-launcher` (`.exe` on Windows), in
every release package beside `ffx-rust`. egui through eframe on wgpu (the
workspace's wgpu 30, without WebGL), X11 and Wayland on Linux; sound
through cpal and lewton. It holds none of the game's pictures, texts or
sounds: it reads them from the player's `data/metamenu.vbf` at run time,
and without it draws the menu plainly with English labels of its own.

| File | What |
|---|---|
| `src/ini.rs` | the file as above, read and written byte for byte (the pattern as a small backtracking matcher in the engine's order) |
| `src/settings.rs` | the dialog's choices, fill and save rules, the language detection (Windows' language id; elsewhere the locale: `LC_ALL`, `LC_MESSAGES`, `LANG`, macOS' `AppleLanguages`, with the same mapping, `zh` of TW, HK, MO or Hant `ch`) |
| `src/menu.rs` | the archive (`ffx_vbf`), the XML (quick-xml) with the selector, the layout, the texts, `credit.dat`, PNG decoding |
| `src/audio.rs` | the music's loop, the sounds' channel, a PS-ADPCM decoder for the VAGs |
| `src/app.rs` | the menu, `Program`'s state (the settings in memory, the language), starting programs |
| `src/dialog.rs` | the SETTING dialog, in its own window (egui's immediate viewport; inside the menu where the system has no second window) |
| `src/credits.rs` | the staff roll, drawn over the menu where the original's borderless window sits |
| `src/icon.rs` | the windows' icons from the player's `FFX&X-2_LAUNCHER.exe` (below) |
| `build.rs` | the file icon on Windows (`crates/ffx-host/win_icon.rs`, shared with `ffx-rust.exe`) |
| `src/system.rs` | the language, the display's modes, the documents folder, fonts, starting programs |
| `tests/reference_files.rs`, `tests/reference/` | the settings file against what the original's own code wrote (below) |

**Where.** The game folder and the documents folder are ffx-rust's own
(`crates/ffx-host/src/player.rs`, compiled into the launcher too, and on
Windows `crates/ffx-launch/src/shell.rs`; docs/host.md, "A player's
run"): Windows' documents folder (the same file the original launcher and
`FFX.exe` use), else on Linux the game's Proton prefix, else
`$XDG_DATA_HOME/ffx-rust/Documents` or `~/Library/Application
Support/ffx-rust/Documents`. Existing folders are matched without case;
new ones get the launcher's spelling (`SQUARE ENIX`).

**Play.** FINAL FANTASY X starts `ffx-rust` beside the launcher with no
arguments (a player's run: it finds the game and the documents folder the
same way) and closes the launcher once the confirm sound ends. On Windows
Eternal Calm, X-2, Last Mission and CREDITS & BONUS AUDIO start the
player's original programs from the game folder as the original does
(ffx-rust doesn't play them: it takes no `_ECalm` yet); elsewhere these
entries say so in a line under the menu and a message. `SteamAppId` is set
for a started program when the launcher's environment lacks it.

**Icons.** The windows take the original's icons from the player's
`FFX&X-2_LAUNCHER.exe` at run time, as above: the menu `MainForm`'s, the
SETTING window `ConfigWindow`'s, each read from its form's `.resources`
(the PE's CLI header and `ManifestResource` table, the `.resources`
format, and the icon file inside the serialized `System.Drawing.Icon`),
else the program's icon group, else ffx-rust's own
(`crates/ffx-host/res/ffx-rust.ico`). The image nearest the system's
window icon size (32 pixels on Windows, 128 elsewhere) is scaled down
with a box filter. Wayland and macOS take a program's icon from its
desktop entry or bundle, not from the window.

**Differences** from the original, on purpose or for want of the platform:

- the file icon of `ffx-rust-launcher.exe` is ffx-rust's own (the
  repository holds none of the original's artwork); the windows show the
  original's (above);

- with no settings file, starting a game first writes one holding only
  `Language`, the system's language as `LoadIniFile` picks it
  (`GetUserDefaultLangID`; the locale off Windows), so a first run isn't
  in Japanese; the game fills in every other key with its defaults
  (docs/formats/platform.md). An existing file is never touched this way;
- the window is egui on wgpu; on Windows on Direct3D 12 (with Vulkan,
  wgpu's first choice there, the SETTING window showed whole black frames
  now and then: 12 to 20 in 600 captured frames, none in 1800 on
  Direct3D 12; `WGPU_BACKEND` overrides it);
- SETTING has a "Voice" row below Text (30 px: with Mods, the window is
  425 × 570): "Same as text" or "日本語 (Japanese)", saved as
  `VoiceLanguage=` only when it is not the default or the file already has
  the key (`src/settings.rs`; `docs/voice-language.md`);
- SETTING has an "ffx-rust" section below Video (the window is 60 px
  taller: 425 × 540): the mods that run and a "More settings…" button,
  which opens the ffx-rust settings screen (`src/settings_window.rs`), one
  page of its own with a section each for
  - Graphics: the graphics API (`GraphicsBackend=`: `auto`, `d3d11`,
    `dx12`, `vulkan`, `metal`, the ones this system can run; read by
    `ffx_host::graphics_api` in a player's run, and `FFX_HOST_GFX` and
    `FFX_HOST_WGPU_BACKEND` win over it), the resolution and the window
    mode (`Resolution=`, `ScreenMode=`, the SETTING window's own keys),
    and the frame rate (the FPS unlock mod's `frames.target` and, for
    "fixed", `frames.fixed_fps`);
  - Sound: the voice language (`VoiceLanguage=`), the volume and mute
    (`MasterVolume=`, `Mute=`);
  - Game fixes: the `ffx-rust.fixes` mod's switch and, per fix, its name,
    one-line description and ON or OFF, all from the mod's
    `settings.default.toml` (docs/fixes.md);
  - Mods: every other mod (`mods/` beside the launcher first, then the
    game folder's) with its on/off switch (`mods.toml`) and its settings
    as its `settings.default.toml` describes them (`src/mods.rs`,
    `src/mods_window.rs`, the `ffx-mod-settings` crate; docs/mods.md).

  The screen works on copies of the SETTING window's choices and of the
  mods' state; Cancel drops them. OK and Apply write `GameSetting.ini`,
  `mods.toml` and each changed mod's `settings.toml` beside it, and keep
  every key the launcher does not know (only the changed lines of a mod's
  file are rewritten). A value a setting cannot have (an unknown API, a
  fix set to a string, a rate outside its range) shows as the default and
  is written over at the next save. The game reads all of it at its next
  start;
- the version shown is ffx-rust's (`Version 0.1.0`);
- fonts are the system's look-alikes (Microsoft Sans Serif, Arial and
  Arial Bold on Windows; Liberation Sans or DejaVu on Linux; Arial on a
  Mac), with the system's CJK fonts behind them (MS Gothic, Microsoft
  YaHei, Malgun Gothic; Noto CJK or WenQuanYi; Hiragino, Apple SD Gothic
  Neo); outlines are drawn as eight offset copies, not a stroked path;
- "small" compares the whole monitor's height in points (egui's), not the
  working area; the menu is re-checked for its first second, since the
  monitor is known only after the window appears;
- off Windows the display's modes are every known resolution up to the
  monitor's size in pixels (no mode list there);
- no second-instance hand-over (a second launcher just opens);
- the staff roll fades its texts per line, not per pixel row;
- missing data or a broken file never ends the launcher: missing pictures
  fall back to the plain menu, unreadable numbers to their defaults (the
  original throws on a `MasterVolume` that isn't a number or outside
  0..100, or when no resolution is offered).

### Reference files

`crates/ffx-launcher/tests/reference/` holds files the original's own
code wrote (2026-11-29): a small x86 console program on .NET 10 for
Windows loads `FFX&X-2_LAUNCHER.exe` as an assembly and calls
`Program.LoadIniFile(string)` and `Program.SaveIniFile(string,
Dictionary)` by reflection on copies of test files (no window opens; the
player's settings are never touched), setting keys between the two as
`SetIniString` does. Cases: no file, a file in the game's format (LF),
odd spacing and comments, a key twice, a BOM and an invalid byte, CR-only
line ends, UTF-16, `Resolution` with `x`, and the pattern's edge cases.
`tests/reference_files.rs` compares what `ini.rs` reads and writes with
them, byte for byte. The program and the cases live outside the repo
(`~/ffx-work/m6/native/launcher/refharness`); .NET 10's `File` and
`Dictionary` behave as .NET Framework 4's for these calls.

```bash
cargo test -p ffx-launcher                         # the file, the dialog's rules, the XML, credit.dat, PS-ADPCM, the mixer
cargo run --release -p ffx-launcher                # finds the game as ffx-rust does (FFX_GAME_DIR, here, Steam)
XDG_DATA_HOME=/tmp/docs cargo run --release -p ffx-launcher   # Linux: settings into a test folder
```
