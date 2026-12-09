# Iggy's player-side drawing (`iggy_w32.dll`)

Status: first pass (2026-12-09). Stages are located and named with
evidence; the triangulator and the fringe writer are not yet read, and the
worked example against a recorded vertex buffer is not done (see
"Worked example"). Names: `symbols/iggy_w32.sym`.

## Where the code is

The player is **not in `FFX.exe`**. `FFX.exe` holds the Iggy wrappers
(`IggyMenu_*`, `IggyMenuManager_*`) and the GDraw D3D11 back end, which
RAD ships as source (`gdraw_d3d1x_shared.inl`; ported in M4, see
`docs/formats/pc-ui.md`, "How Iggy draws"). Everything that turns a SWF
into triangles is in `iggy_w32.dll` next to the game: Iggy 1.2.37
(string "Iggy version 1.2.37"), image base `0x10000000`, sha256
`8ff2af46cb90b70b8453bb03ad5524247143b203d0fdd74319c4549169fbfbba`,
860,672 bytes, 2,675 functions after Ghidra auto-analysis.

The DLL keeps its source file names as the `__FILE__` arguments of its
profiler and assert hooks, which places functions by file:

| Source file | Functions (string xrefs) | Stage |
|---|---|---|
| `swf_draw.c` | `0x10015c50`, `0x10015cf0`, `0x10015d90`, `0x10017570`, `0x1001a2f0`, `0x1001a870`, `0x1001ab20` | display list traversal, per-object draw |
| `swf_draw_triangulate.c` | `0x10027a30`, `0x10027aa0`, `0x100282b0`, `0x100289d0`, `0x10028c20` | shape -> drawable -> vertex buffer |
| `swf_polygonalize.c` | `0x10048e60` | edges and curves -> polylines |
| `gr_strokepath.c` | `0x1004e570`, `0x1004e680`, `0x10054970`, `0x10057eb0`, `0x10058bb0` | stroke and AA-edge expansion |
| `swf_draw_interface.c` | `0x1003c7a0` .. `0x1003dba0` (14) | the calls into the GDraw function table |
| `swf_fontcache.c` | `0x10049f40`, `0x1004a110`, `0x1004a540` | glyph rasterizing into the font cache |
| `swf_draw_texture.c` | `0x10044c70`, `0x10044e70`, `0x10045b90`, `0x10045c20` | bitmaps and textures |

## Pipeline

1. **Traversal** (`swf_draw.c`). `swf_draw_object_10017570` (profiler
   zones `iggy_draw_from_rendertarget`, `iggy_draw_Bitmap %d`; called from
   `0x10019b60`) reaches `0x1007d410`; `0x1007db90` reaches `0x1007d640`.
   Both call `swf_drawable_makeVertexBuffer_10028c20`. Draw order, colour
   transforms, masks and scissor: **unknown**, not read.
2. **Drawable build** (`swf_drawable_makeVertexBuffer_10028c20`, cdecl,
   12 arguments, 3,220 bytes). Calls `swf_drawable_buildFills_10027aa0`,
   then `gdraw->MakeVertexBuffer_Begin` (slot `+0x30` of the GDraw table at
   `[0x100d3bc4]`, profiled as `swf_draw_triangulate.c` lines `0x359` to
   `0x35d`; args: handle slot, 5, size, ..). On failure every 0x40-byte
   record gets state 9 and is freed. Records are 0x40 bytes, one per fill
   style; the word at `+0x1e` is a state (`0x11` built).
3. **Per fill style** (`swf_drawable_buildFills_10027aa0`).
   - Tolerance in shape units: `tol = player[+0x192c] / (max(sx, sy) *
     p5)`, with `sx, sy` the matrix scale arguments (`param_6`, `param_7`,
     the larger kept) and `p5` a further scale (`param_5`; probably the
     twips or pixel factor, **unconfirmed**). So the shape is tessellated
     for a scale: caching per scale, not once per shape (when it
     re-tessellates on scale change: **unknown**).
   - `swf_polygonalize_10048e60(.., tol, ..)` builds the polylines.
   - When the AA level `player[+0x193c] >= 8` and the fill is not an
     axis-aligned rectangle (the check on 4 or 5 points with equal x/y
     pairs, fill types `0x40..0x43` = bitmap fills), the edge outline is
     built by `gr_strokepath_build_10058bb0(.., matrix, matrix + 4, p5,
     path, count, 1, winding < 0)` in screen space and mapped back through
     the inverse 2x2 of the matrix minus its translation (`+4`, `+5`).
     Its segments are stored in an array at record `+0x18` (16 bytes each:
     points, point count, ...), count at `+0x1c`.
   - `swf_triangulate_10048170` fills record `+0xc` (vertices), `+0x10`
     (indices), `+0x14` (count). When the player has `+0x1d0c` and
     `+0x1d10` set, `+0x20..+0x2c` get the vertex bounds (min x, min y,
     max x, max y); an empty record keeps `+/-1e10` (`0x501502f9`,
     `0xd01502f9`).
   - Record `+0x30..+0x3c`: the inverse 2x2 matrix when the AA level is
     8 or more (1, 1 on the diagonal if the matrix is singular); below 8
     the diagonal is written as 0.
4. **Flattening** (`swf_polygonalize_10048e60`, `swf_polygonalize.c`).
   Squares the tolerance (`tol * tol`), emits straight edges through
   `0x100488d0` and quadratic curves through
   `swf_polygonalize_quad_10048c50`:
   - `mid = (p0 + 2 c + p2) / 4` (the curve at t = 0.5),
     `d = (p0 + p2) / 2 - mid`; while `|d|^2 > tol^2` split at t = 0.5
     (de Casteljau) and recurse on the first half, loop on the second;
     depth cap 33 (`0x21`). Each leaf emits its chord.
   - Default tolerance 0.25 (`0x3e800000` at player `+0x192c`, set by
     `IggyPlayer_initDefaults_10001c80` when `+0x1dc == 0`). With the
     division by scale this is a quarter of a pixel on screen.
   - `0x10048990` (701 bytes) is a second curve path (likely cubic or the
     stroked variant): **not read**.
5. **Triangulation** (`swf_triangulate_10048170`, 1,543 bytes; workers
   `0x10046ab0` 3,643 bytes, `0x10047da0`, `0x10047f90`). Method (sweep,
   monotone, ear clipping), fill rule handling and vertex order:
   **unknown**, the next thing to read.
6. **AA fringe.** GDraw's side is known (vertex format 1: AA 8 / 24 / 32,
   half-pixel offsets, `docs/formats/pc-ui.md`). Which function writes the
   doubled edge vertices: **unknown**. Candidates: the copy loop inside
   `swf_drawable_makeVertexBuffer_10028c20` (it walks the 0x40-byte
   records and the `+0x18` edge segments) and `0x100282b0`,
   `0x100289d0`. A grep of those three for the constants 8, 0x18, 0x20
   as stores found nothing, so the AA values may come from a table or be
   computed.
7. **Strokes** (`gr_strokepath.c`). Joins, caps, hairlines: **unknown**;
   its tolerance is also `player[+0x192c]^2` (dump of `0x10050000`, two
   sites).
8. **Text.** `swf_fontcache.c` rasterizes glyphs into a cache texture
   (profiler: `iggy_update_fontcache:scan`, `:build`, "fontcache sees %d
   visible characters"); this is why the game's text is bitmap glyphs
   (89 and 107 px) even though `box.swf` carries an outlined DefineFont3.
   Layout: **unknown**.
9. **GDraw calls** (`swf_draw_interface.c`, 14 functions at
   `0x1003c7a0` .. `0x1003dba0`): the wrappers around the function table
   `[0x100d3bc4]` (`DrawIndexedTriangles`, `FilterQuad`, textures,
   render targets). Slot map beyond `+0x30`: **unknown**.

## Player constants (`IggyPlayer_initDefaults_10001c80`)

| Offset | Default | Meaning |
|---|---|---|
| `+0x192c` | 0.25 | flattening tolerance (pixels) |
| `+0x193c` | 10 | AA level; `>= 8` builds the edge band; set by `IggyPlayerSetAntialiasing` (export 113, `0x10040610`), which re-tessellates via `0x10028900` |
| `+0x1940`, `+0x1944` | 16.0 | unknown |
| `+0x1948`, `+0x194c` | 0x200 | unknown (likely a texture or cache size) |
| `+0x19ec`, `+0x19f0` | 1.0 | unknown |

Whether FFX.exe calls `IggyPlayerSetAntialiasing`: check the Iggy call
log (`crates/ffx-hook/src/iggy_log.rs` wraps the imports); if not, level
10 applies.

## Worked example

**Not done.** No recording with `gdrawVertexBuffer` lines exists on this
machine (searched `A:/dev/ffx-rust-claude` and `~/ffx-work` for `*.iggy`,
`*.jsonl`, `*.log`), and `tools/swf-pilot/record.sh` is written for the
Linux harness (`~/steam-games`, `timeout`, WSL paths). Two ways to get
ground truth, cheapest first:

1. A throwaway i686 Rust program that `LoadLibrary`s `iggy_w32.dll`,
   installs a stub GDraw table whose `MakeVertexBuffer_Begin/End` copy out
   the bytes, opens `box.swf` from memory and draws one frame. No game,
   exact output of the original code, any scale.
2. `FFX_SWF_PILOT_RUST=1 tools/swf-pilot/record.sh` on the harness
   machine: the first 64 vertex buffers of a real run.

Then compare one `box.swf` shape: its SWF edges, the polyline predicted
by the rule in step 4 at the logged scale, and the logged positions.

## Port plan (box*.swf first)

Parity tests: these functions are in `iggy_w32.dll`, not `FFX.exe`, so
`ffx-oracle` needs to load the DLL image (base `0x10000000`) next to
`FFX.exe` in its emulator; all the stages below are pure functions of
their inputs plus the player's allocator (`0x10044350` alloc,
`0x10044520` free; stub them).

1. `swf_polygonalize_quad_10048c50` and `0x100488d0`: oracle test over
   random quadratics and tolerances, compare emitted points bit for bit
   (x87 float evaluation order matters: the dump shows `float10`).
2. `swf_polygonalize_10048e60`: oracle test on `box.swf`'s DefineShape
   records.
3. `swf_triangulate_10048170` (with `0x10046ab0`, `0x10047da0`,
   `0x10047f90`): oracle test on step 2's output; read it first.
4. The edge band: `gr_strokepath_build_10058bb0` plus whatever writes the
   AA 8 / 24 / 32 vertices; oracle test on step 2's output and a matrix.
5. `swf_drawable_buildFills_10027aa0` and
   `swf_drawable_makeVertexBuffer_10028c20`: end-to-end check against the
   vertex buffers from "Worked example" (method 1 gives them without the
   game).
6. Then traversal (`swf_draw.c`), colour transforms and masks, and the
   font cache for text.
