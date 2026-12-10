# M5 lane 1: the unported-address list (2026-12-09)

Question: after the ports, which addresses can the no-Unicorn `ffx-rust.exe` still stop at (`Error::Unported`)? Rows: `symbols/m5-port-list.tsv` (632 addresses; columns address, name, size, module, class, reason, hits, batch).

## Set

Union of (a) the 329 addresses the original entered in the replay lists (`symbols/hook-hits.txt`) that are in no port list, `m5-dropped.tsv` or the not-portable lists (328 in the dump plus 0x00405959, which is mid-function), (b) the 290 direct callees of ported functions in the same state (call_sites.tsv of the 12-02 dump), (c) the 157 further callees of those (transitive closure). 632 distinct addresses.

## Evidence per address

1. Static, from the original: every call site, with the status of the calling function (ported, dropped, not portable, in this list, or listed nowhere and never entered in the 12,077 coverage hits). Code operands that take the address (xref32 over `.text`) and 32-bit words in the whole image (none point at an address of this list).
2. Static, from the Rust side: no `.rs` file outside tests names any of the 632 addresses except in doc comments (104 addresses; these comments describe the call the port replaces). A port that calls an unported original must name it, so none does.
3. Dynamic: the no-Unicorn exe at fork main 16ecdff98 ran 24 replays (sweep-1209: devsaves, battle, iggy, movie, minigames, settings, sphere grid) and no report has an "unported addresses" section. The exe at 24ecf4cb8 was queued for a rerun of the whole `tools/replays` set (story-tour, event-*, menu-*, draw-* were not in sweep-1209); see "Open".

## Result

| class | count | meaning |
|---|---|---|
| drop | 369 | library internals (libvpx 154, Phyre Lua layer 149, zlib/mkvparser 9, CRT/STL 47), Phyre helpers, debug tweak code; callers are ported or dropped; recorded in `m5-dropped.tsv` |
| not-portable | 254 | under 5 bytes (253; the 5-byte hook jump does not fit) and 0x00405959 (not a function entry); recorded in `m5-not-portable.tsv` |
| port | 9 | `0x006b62f0..0x006b6370`: 6-byte singleton getters (`mov eax,[g]; ret`) the original entered in replays, no Rust evidence they are replaced; one batch, module render |

The five unnamed callees (now in `ffx.sym`): `0x00481940` and `0x00496aa0` copy-assign of a 12- and 16-byte element Phyre array (24 and 16 call sites), `0x00807210` `std::_Tree::erase(first, last)` under the `std::map` methods, `0x006b7140` the debug tweak util's mode-to-text formatter, `0x006b6410` the debug tweak `SectionVector` allocator. None is entered in any recorded replay; all callers are ported, dropped or unlisted dead code.

## Open

- Rerun the full replay set on the exe built from current main (`grep -l "unported addresses" runs/*/r1/*.ffx-rust.log` must print nothing); any address it names moves from drop to port and goes to lane 7 if it needs a dispatch change.
- Under-5-byte rows are not-portable for the hook build; in the no-Unicorn exe a call to one still stops. None is called from Rust today.
