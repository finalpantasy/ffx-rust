# GameSetting.ini written by the original launcher's own code

Each case: `<name>.in` (the file before, absent: no file), `<name>.ops`
(the keys the launcher sets, in order, as `SetIniString` does), `<name>.load`
(what `Program.LoadIniFile(string)` read: key TAB value per line, `NULL` for
null) and `<name>.out` (what `Program.SaveIniFile(string, Dictionary)` wrote;
absent: it wrote nothing, as for null settings).

Made 2026-11-29 by calling those two private methods of
`FFX&X-2_LAUNCHER.exe` by reflection from a small x86 console program on
.NET 10 for Windows (no window, nothing of the player's touched); see
docs/formats/launcher.md, "Reference files". `game_lf.in` is a file in the
game's own format (LF line ends, as `Settings_Save` writes it).
