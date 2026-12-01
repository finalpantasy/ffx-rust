# Game fixes

ffx-rust corrects defects of the original game. Each fix is a flag a port
reads (`ffx_bridge::fixes`), set once at start by the host
(`ffx_host::fixes`) from the `ffx-rust.fixes` settings. **In a player's run
every fix is on by default** (owner, 2026-11-30). Anywhere the original's
behavior is the point (unit and oracle tests of a port, the harness,
benchmarks, replays and their gates) the fixes are off.

## For players

The folder `mods/ffx-rust.fixes/` (beside `ffx-rust`) has no code. The
launcher and the F8 window list it as "Game fixes" with one switch per fix.
Every fix needs a new game to change (`# @restart`: the F8 window says
"from your next game"). The values are in `settings.toml` under the
settings folder (`mods/ffx-rust.fixes/settings.toml`, beside
`GameSetting.ini`); a newer ffx-rust replaces only `settings.default.toml`.

The fixes work in stock mode (`FFX_NO_MODS=1`) and with an exact `FFX_MODS`
list too: the loader reads the settings file whatever mods run, and the
`enabled` switch of the folder in `mods.toml` has no effect on them. The
defaults are built into the program, so a package without the folder still
gets them on.

### `FFX_FIXES`

An environment variable that wins over the file, in every kind of run:

| Value | Fixes on |
| --- | --- |
| unset | a player's run: the defaults (all on), then the file; the harness and replays: none |
| `none` | none |
| `all` | every fix |
| `a,b` | exactly these |
| `-a,-b` | the run's fixes as they would be, minus these (a player's run: defaults and file; the harness: the defaults) |
| `@path` | the list in the file (comma or line separated) |

Entries are read in order: `id` turns a fix on, `-id` off, `none` all off,
`all` all on (`all,-dpi-aware`); `-all` is `none`. A list of only `-id` entries starts from
the run's fixes, any other list from none. Case does not matter. An unknown
id warns and is skipped. `all` includes fixes added later; scripts that
must not change under a new version should list ids.

A value in the file that is not `true` or `false` counts as the default
(on) with a warning; keys the file has beyond the fixes are ignored. The
start logs one note, `fixes on: a, b` (`FFX_HOST_NOTES=1` prints notes).

A player's run is the predicate `mods` use: `(player || launcher defaults)
&& !harness && no replay` (`crates/ffx-host/src/bin/ffx-rust.rs`).

## The table

One row per fix: id, symptom, function and address (`symbols/ffx.sym`),
what the port changes, source, tests. Status `pending`: declared in the
registry, the implementer's work not landed.

| Id | Symptom | Function, address | Change | Source | Tests | Status |
| --- | --- | --- | --- | --- | --- | --- |
| `farplane-video` | The Farplane's background movie does not play | to fill | to fill | native_chr.rs:1327-1342 (design scout) | to fill | pending |
| `battle-over-16-hits` | An action with more than 16 hits writes past the damage results | to fill | to fill | damage.rs:2355-2362 (design scout) | to fill | pending |
| `rumble-graded` | Controller rumble strength wraps instead of grading (read 0xb170d8 first) | to fill | to fill | m5p_framework_input_left2.rs:1070-1080 (design scout) | to fill | pending |
| `dpi-aware` | The window has the wrong pixel size on a scaled display | host (window), no port | to fill | to fill | to fill | pending |
| `keep-display-awake` | The display sleeps during play although the game asks to keep it awake | host (power requests), no port | to fill | to fill | to fill | pending |

## Adding a fix

1. The id and variant are already in the registry (the implementer of a
   declared fix never edits it). A new fix: add the variant to
   `Fix`, `Fix::ALL` and `Fix::id` in `crates/ffx-bridge/src/fixes.rs`, and
   a `true` key with its one-line description, `# @label` and `# @restart`
   to `mods/ffx-rust.fixes/settings.default.toml` (the registry test in
   `ffx-host` fails when the two differ or a default is not `true`).
2. In the port, read the flag once at entry, outside any loop, and call an
   inner function with it:

   ```rust
   pub fn thing(m: &mut impl Mem, args: Args) -> u32 {
       let fix = ffx_bridge::fixes::on(ffx_bridge::fixes::Fix::BattleOver16Hits);
       thing_with(m, args, fix)
   }
   fn thing_with(m: &mut impl Mem, args: Args, fix: bool) -> u32 { /* both paths */ }
   ```

   The path with `fix == false` is the original byte for byte.
3. Tests call the inner function, never the global: `false` is compared
   against the original machine code (the existing parity test of the
   port), `true` against the documented result, written down in the test.
   No test calls `ffx_bridge::fixes::set` (only the loader does; its own
   unit test lives in `ffx-bridge` and restores 0).
4. A fix in code that is not ported cannot take a flag; it waits for the
   port, or is a host fix reading `ffx_bridge::fixes::on` where it acts.
5. Add the row here and set the status to `landed`.

The design and its sources are in `results/fixes-design.json` of the
candidate workspace (not in this repository).
