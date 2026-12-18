# ffx-rust: playing FINAL FANTASY X with it

ffx-rust is a new program that plays FINAL FANTASY X from your own copy of
FINAL FANTASY X/X-2 HD Remaster (Steam, Windows). It is written from
scratch to behave exactly like the game's own program, `FFX.exe`, which it
replaces while it runs. It reads the game's files from your game folder
and changes none of them. `FFX.exe`, the game data and your Steam
installation stay as they are, and you can go back to the normal game at
any time.

The package holds no part of the game. You need the game, installed
through Steam.

**This is an early test version.** Read "What works and what doesn't yet"
below before you start, and keep a copy of your saves.

## What you need

- FINAL FANTASY X/X-2 HD Remaster, installed through Steam.
- Windows 10 or 11, 64-bit. Test packages for Linux (x64 and ARM64) and
  macOS (Apple silicon) exist too: see "On Linux and macOS" below.
- The Microsoft Visual C++ Redistributable (x64). Most PCs with games
  have it already; if not, the launcher and `ffx-launch.exe` say so
  before they start the game. Get `vc_redist.x64.exe` from Microsoft:
  <https://aka.ms/vs/17/release/vc_redist.x64.exe>.
- The .NET 10 runtime (x64), for the mods' code (FPS unlock is one). It is
  not in the package: install the ".NET Runtime 10" from Microsoft's .NET
  download page (dotnet.microsoft.com). Without it the game runs at its own
  30 frames a second and the code mods don't run.
- For achievements: Steam running and signed in.

## Installing

1. Unpack the zip file. Any folder works, for example your Desktop or
   the game folder itself. Keep all the files of the package together.
2. Find your game folder. In Steam, right-click FINAL FANTASY X/X-2 HD
   Remaster, then Properties, Installed Files, Browse. It is the folder
   with `FFX.exe` in it, usually
   `C:\Program Files (x86)\Steam\steamapps\common\FINAL FANTASY FFX&FFX-2 HD Remaster`.

## Choosing the language and the settings: the launcher

Start **`ffx-rust-launcher`** (`ffx-rust-launcher.exe` on Windows) from the
package. It is the game's own menu, the one Steam shows when you press
Play, rebuilt for ffx-rust. It finds the game as ffx-rust does (below) and
shows the menu's pictures and music from your copy of the game.

1. Click **SETTING**. Choose the language under Text (it sets the
   subtitles and the menus), the voice language (Voice: the same as the
   text, or Japanese voices, sound effects and movies with your text;
   `docs/voice-language.md`), and the volume, resolution, screen mode and
   picture quality, then **OK**. The launcher writes them where ffx-rust
   and the normal game read them, in the same format as the normal
   launcher.
2. For everything ffx-rust adds, click **More settings...** in SETTING
   (see "ffx-rust's settings page" below).
3. Click **FINAL FANTASY X**. ffx-rust starts and the launcher closes.

### ffx-rust's settings page

SETTING, then **More settings...**, opens one page with what ffx-rust
adds to the normal game's settings. Nothing needs a text editor. **OK**
or **Apply** saves, **Cancel** drops what you changed, and the game picks
it all up the next time it starts.

- **Graphics.** The graphics API: Automatic (Direct3D 11 on Windows, as the
  normal game), Direct3D 12 or Vulkan (see below). The resolution and the
  window mode, as in SETTING. The frame rate: the game's 30 frames a
  second, your monitor's rate (the default), a fixed rate, or no limit
  (this is the FPS unlock mod's setting; it needs the mod on).
- **Sound.** The voice language, the volume and mute.
- **Game fixes.** One switch per fix, with its name, what it corrects, and
  ON or OFF. Every fix is on by default. **Restore the defaults** turns
  them all on again; the **Use the game fixes** switch turns all of them
  off, which gives you the original game's behavior.
- **Mods.** Every mod with its switch and its own settings.

A value that does not make sense (for example a frame rate outside its
range, typed into a settings file by hand) shows as its default and is
replaced by that default when you save. Entries the launcher does not
know stay in your files.

If you never saved a setting, the launcher saves your system's language
the first time you start the game, so the game doesn't start in Japanese
(the normal launcher would leave it in Japanese). You can change it in
SETTING at any time.

ADDITIONAL CREDITS shows the remaster's staff list. On Windows, the other
entries (Eternal Calm, FINAL FANTASY X-2, Last Mission, Credits & Bonus
Audio) start the normal game's programs, as the normal launcher does:
ffx-rust plays only FINAL FANTASY X. On Linux and macOS they explain that
they need the normal game on Windows.

## Starting the game

Pick one of these (or the launcher, above):

- **Double-click `ffx-rust.exe`.** Started on its own, ffx-rust looks
  for the game next to itself, then in the folder it was started from,
  then in Steam's game folders (every Steam library on the computer). If
  you installed the game through Steam, this is all it takes, wherever
  you unpacked the package. Started from a terminal (cmd, PowerShell),
  ffx-rust prints its messages there.
- **Package in the game folder.** If you unpacked the package into the
  game folder (next to `FFX.exe`), double-click `play-ffx-rust.cmd`
  (the same, with ffx-rust's messages in `ffx-rust.log` beside it).
- **Package anywhere else.** Drag the game folder onto
  `play-ffx-rust.cmd`. To skip that every time, make a shortcut to
  `ffx-launch.exe` and add the game folder to its target, for example:

  ```text
  "D:\ffx-rust\ffx-launch.exe" --rust "C:\Program Files (x86)\Steam\steamapps\common\FINAL FANTASY FFX&FFX-2 HD Remaster"
  ```

- **From Steam.** In Steam, right-click the game, Properties, General,
  and put this under Launch Options (with the folder where you unpacked
  the package):

  ```text
  "D:\ffx-rust\ffx-launch.exe" --rust %command%
  ```

  Pressing Play then starts ffx-rust instead of the usual launcher.
  Remove the line to go back to the normal game.

Double-clicking `ffx-launch.exe`, or dropping the game folder on it,
starts ffx-rust as well. It looks for the game the same way, Steam's
game folders included, and says in a message what is missing if it
can't start. (Only `ffx-launch.exe --original` starts the original
`FFX.exe`, for the test tools.)

If nothing at all happens when you start it, look for `ffx-rust.log`
next to `ffx-rust.exe` (or in `%TEMP%`) and send it (see "Reporting a
problem").

### Direct3D 12 or Vulkan (for testers)

ffx-rust draws with Direct3D 11 on Windows. It can also draw the same
picture with Direct3D 12 or Vulkan. This is a test option: the project's
automatic checks pass on both, but nobody has compared the picture on a
monitor yet. Choose it in the launcher: SETTING, More settings, Graphics
API. The launcher writes `GraphicsBackend=dx12` or `GraphicsBackend=vulkan`
into `GameSetting.ini` (`auto`, the default, leaves the key out). Without
the launcher, add that line yourself, or make a text file `play-dx12.cmd`
next to `ffx-rust.exe` with these lines and double-click it (write
`vulkan` in place of `dx12` for Vulkan). The variables win over the file:

```text
set FFX_HOST_GFX=wgpu
set FFX_HOST_WGPU_BACKEND=dx12
start "" "%~dp0ffx-rust.exe"
```

The game's VSync setting works as before: on, the picture waits for your
screen; off, it doesn't and may tear. To go back to Direct3D 11, start
ffx-rust the usual way. If the window stays black or the game stops, send
`ffx-rust.log` (below, "Reporting a problem") and say which of the two
you chose.

If ffx-rust finds the game in none of those places, a message says so.
Then set the environment variable `FFX_GAME_DIR` to the game folder, or
use one of the other ways.

If the game folder, a game file or a file of the package is missing,
a message says what and where, and nothing starts. If the game
folder is the right one and a game file is missing, let Steam repair it:
right-click the game, Properties, Installed Files, Verify integrity of
game files.

## On Linux and macOS

The Linux and macOS packages hold two programs, `ffx-rust` and its
launcher `ffx-rust-launcher` (above), Steam's library for that system and
the same papers. You still need the game
installed through Steam (on Linux through Steam's Proton, on a Mac
copied over from a Windows or Linux installation, since the game has no
Mac version):

- **Starting.** Unpack the archive and start `ffx-rust-launcher` to
  choose the language and settings and press FINAL FANTASY X, or start
  `ffx-rust` itself (double-click it, or `./ffx-rust` in a terminal). It looks for the game as on Windows:
  next to itself, in the folder it was started from, then in Steam's
  libraries (`~/.steam/steam`, `~/.local/share/Steam`, the Flatpak and
  Snap Steam folders on Linux; `~/Library/Application Support/Steam` on
  a Mac). Elsewhere, set `FFX_GAME_DIR` to the folder with `FFX.exe`.
  On a Mac, the first start may need a right-click, Open, because the
  programs aren't signed.
- **Saves and settings.** On Linux, if you played the game through Proton,
  ffx-rust uses Proton's saves and settings of the game
  (`steamapps/compatdata/359870/pfx/drive_c/users/steamuser/Documents`
  in the Steam library with the game), so both share them. Otherwise, and
  on a Mac, they go to a folder of ffx-rust's own:
  `~/.local/share/ffx-rust/Documents` on Linux (or under
  `$XDG_DATA_HOME`), `~/Library/Application Support/ffx-rust/Documents`
  on a Mac. To bring saves along, copy your Windows `Square Enix` folder
  into it.
- **Controls.** The keyboard and the mouse work as on Windows (the keys
  are the keys in the same place on the keyboard, whatever their label).
  Controllers work as Xbox controllers: buttons in the places an Xbox
  controller has them, whatever the controller.
- **Sound** plays on your system's default output.
- **Steam.** With Steam running and signed in, achievements unlock as on
  Windows; `libsteam_api.so` (Linux) or `libsteam_api.dylib` (Mac) from
  the package must stay next to `ffx-rust`.
- **Not yet:** the picture. The window opens, takes the controls and plays
  the sound, but stays black until the new graphics part is finished.
  Messages show in the terminal, and in a window when the system has
  `zenity` or `kdialog` (Linux) or always (Mac).

## In a VR headset (Steam Frame and others)

The Linux and Windows packages can play the game in a VR headset through
OpenXR, with the mod Spira VR (<https://github.com/finalpantasy/ffx-rust/blob/main/docs/spira-vr.md>): you look around with
your head and play with a controller, and the menus are on a screen in
front of you. It is made for Valve's Steam Frame (the Linux ARM64
package) and works with any OpenXR runtime that has Vulkan (SteamVR,
Monado).

- **Turning it on.** Spira VR comes with ffx-rust, off. Turn it on in the
  launcher (SETTING, More settings, Mods) and start the game with the headset on
  and its runtime running (on the Steam Frame, SteamVR). Without a
  headset the game starts on the monitor as usual.
- **Windows:** with Spira VR on, ffx-rust draws with its portable
  graphics part (Vulkan) instead of Direct3D 11, as OpenXR needs; it
  stays so even when no headset is found.
- **Controls.** The headset's controllers work as a game controller
  (Spira VR's documentation has the buttons); a gamepad works too. F7
  (or the headset's own recentre) makes where you look the front;
  Shift+F7 turns head look off (the whole game on the screen in front).
- **Not yet:** stereo depth (the world is one picture, far away), and it
  hasn't been tried in a headset yet.

## Saves and settings

ffx-rust uses the same saves and settings as the normal game, in your
Documents folder under `Square Enix\FINAL FANTASY X&X-2 HD Remaster`.
ffx-rust writes saves and settings in the same format as the normal
game, so a game saved in one loads in the other. A test that checks this
byte for byte (on copies of saves, both ways) exists. Its first full run
is still to come.

Because this is a test version, **copy that folder somewhere safe before
you play**, and again from time to time. To undo anything, put your copy
back.

## Steam and achievements

The package comes with Steam's own `steam_api64.dll`, which ffx-rust uses
to unlock achievements on your account, as the normal game does. Steam
has to be running and signed in. Started from the package (not through
Steam), ffx-rust tells Steam which game it is, so achievements still
count.

Without Steam, or without `steam_api64.dll`, the game runs anyway, with
no achievements. If the file went missing from a package that had it
(`licences/steam_api64-NOTICE.txt` is still there), a message says so.
Test builds made without Steam have neither file and start without the
message. ffx-rust never resets your achievements or statistics.

## What is on when you start

- **FPS unlock** (a mod, on): the picture is drawn at your monitor's rate
  while the game's world keeps its 30 steps a second. A frame counter
  shows in the top right corner. **F8** opens the mod window: turn the
  counter or the whole mod off there (changes apply at once).
- **Game fixes** (on): corrections for defects of the original game, listed
  in `docs/fixes.md` of the project's source. Turn
  one off in the launcher (SETTING, Mod settings) or in the F8 window; it
  applies from your next game.
- **Spira VR** (off): see "In a VR headset".
- **Settings.** With no `GameSetting.ini` yet, the first start writes your
  system's language into it, so the game is not in Japanese, and the
  game fills in the rest as the normal game does: a 1280x720 window,
  low picture quality, sound on. Change them in the launcher's SETTING.

## What works and what doesn't yet

ffx-rust is being finished. In the project's tests it plays the game's
start, the title screen, walking around, events, cutscene movies, battles
with attacks, magic, summons and overdrives, and saving and loading, with
the same pictures and results as the normal game. The PC menus (settings,
save and load) are drawn by a different player for their animations and
look very close to the normal game's, but not identical.

On Windows, Alt+F4 asks before quitting. The window's close button quits
immediately. Both return to the Rust launcher when it is installed beside
the game.

Not yet, or not checked, in this version:

- **Speed.** Many scenes may still run too slowly, because parts of the
  game still go through a slow stand-in that is being replaced. No frame
  rate has been measured in a typical scene yet.
- **Controls.** The keyboard, the mouse and controllers are not checked on
  real hardware. In the project's tests, presses sent to the game's window
  work; nobody has reported playing with real hardware, and no key press
  has been checked to change the game's state in a normal start. If a key
  or button does nothing, say so in your report.
- **Sound** may crackle or drop out while the game runs slowly. It has
  been checked muted and by comparing the output with the original's;
  nobody has listened to a long session.
- Some thin lines in the PC menus (the volume bars, a pop-up's frame)
  look slightly different.
- **Full Screen** mode does not change your screen's resolution. The game
  stays in a window.
- A game started outside the test tools can stop with an "error" message
  while loading. One start on a hidden desktop stayed up for 90 seconds;
  repeated clean starts have not been checked, so this is not known to be
  fixed. If it happens, send the log (see "Reporting a problem").
- Only FINAL FANTASY X. X-2 and Last Mission aren't part of it.
- Mods for the normal game don't work in ffx-rust.

## When the game stops by itself

Some parts of the original program have no Rust version yet, and a run
that reaches one cannot go on. The same goes for an internal error of
ffx-rust (a Rust panic) or a start-up failure. Then ffx-rust does three
things and ends with exit code 3:

1. It writes a **crash report**, `ffx-rust-crash-<date>-<time>.txt` (UTC),
   next to `ffx-rust.exe`; if that folder can't be written to, in the game
   folder, then beside `GameSetting.ini`, then in your temporary folder.
   It holds the version and commit, the graphics back end and window size,
   the map id and story progress, the missing function's name and address
   (or the error, with the panic's place and backtrace), where in the game
   it was called from, and the last 60 notes of the log (not every console
   message is one). Folders of your
   computer and your user and computer names are replaced (`<home>`,
   `<game>`, `<user>`), so the file is safe to attach to a bug report.
   The five newest reports stay; older ones are removed.
2. It shows a **message** that says what happened, whether a save was
   being written, and where the report is.
3. It **does not save the game for you.** After an error the game's state
   may be inconsistent, and saving it could replace a good save.

**Your saves are safe.** With the "Safe save writes" setting (on by
default), a save or `GameSetting.ini` is written to `<name>.tmp` beside
it and replaces the old file only when the game finishes the write. A stop
in the middle of a write leaves the old save whole (and a `.tmp` file,
which the next save removes). With that setting off, a stop in the middle
of a write can leave that one save incomplete; the message says so, and
your other saves are not touched either way. The report lists any write
that was in progress. One narrow case is the exception: when Windows
won't let the finished file replace the old one (an antivirus scan or a
backup tool holds it), ffx-rust retries for about 2 seconds and then
copies the new data over the old file, and a stop in that copy can leave
the save incomplete. An internal error (a Rust panic) that leaves the
whole program gives up the list of writes, and the message then says it
could not check, instead of calling the saves safe.

A failure of a game thread other than the main one ends that thread only
and the game may go on; it gets a report too, but no message.

`FFX_CRASH_REPORT_DIR` names another folder for the report. Runs of the
test harness, `--replay` and runs with command-line arguments for
development write no report, show no message and exit as before.

## Reporting a problem

Each run writes a report, `ffx-rust.log`, next to `ffx-rust.exe` (the run
before is kept as `ffx-rust.previous.log`). If the folder can't be
written to, the report goes to your Windows temporary folder (type
`%TEMP%` into the Explorer address bar).

When something goes wrong, report it at
<https://github.com/finalpantasy/ffx-rust/issues> with:

- the `ffx-rust-crash-*.txt` report, if the game stopped by itself (see
  above),
- `ffx-rust.log` of that run (attach the file),
- what you were doing and how long into the game it happened,
- a screenshot of any message.

The log starts with `playlog:` lines that name the build, your system and
the game files. Then it gets one `playlog:` line per map, event and battle
(with the time since the start and the update count) and one each minute
with the game's speed: they say where in the game a problem happened.

The report contains the folders of your game and of your Documents, which
can show your Windows user name. Look through it before you post it
publicly.

## Removing it

Delete the package's folder (and the Launch Options line in Steam, if
you added one). The game, your saves and Steam stay as they are.

## Licences

ffx-rust is free software under the MIT or Apache-2.0 licence, at your
choice (`licences\LICENSE-MIT`, `licences\LICENSE-APACHE`). It contains
other people's free software, each under its own licence, all listed in
`licences\THIRD-PARTY.txt` (the flash player Ruffle, the video decoder
zvidlib-vp8, the libVorbis sound decoder and more). Steam's library
(`steam_api64.dll`, on Linux `libsteam_api.so`, on a Mac
`libsteam_api.dylib`) is Valve's and shipped under Valve's terms
(`licences\steam_api64-NOTICE.txt`, `licences/libsteam_api-NOTICE.txt`).
FINAL FANTASY X is a trademark of Square Enix. ffx-rust is not made or
endorsed by Square Enix or Valve.
