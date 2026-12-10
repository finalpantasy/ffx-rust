# Iggy's player-side drawing (`iggy_w32.dll`)

Status: first pass (2026-12-09), plus ground truth from `ffx-iggydump`; the pipeline from SWF records to vertex buffer is ported and byte-exact for box* ("Front stage"). Stages are located and named with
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
   - `0x10048990` (701 bytes) chains each style's polylines (see
     "Front stage").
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

## Ground truth: `ffx-iggydump`

`crates/ffx-iggydump` loads the game's own `iggy_w32.dll` (from
`FFX_GAME_DIR`, never copied), hands it a GDraw table of recording stubs
and plays `box.swf`, `box_kr.swf` and `box_ch.swf` the way the game does:
`IggyInit` with an allocator block (as `Iggy_init_00a3e6d0`), warning and
trace callbacks, `IggySetGDraw`, the AS3 callback (answers
`getFontBitmapSuffix` with `_s` / `_kr` / `_ch` and `getLocByStr` with its
argument), `IggyPlayerCreateFromMemory`, `InitializeAndTickRS`, `Play`,
`Properties`, `SetDisplaySize(1280, 720)`, `OnPlay(0, text)`,
`GotoFrameRS(0, 0)`, then per frame `SetDisplaySize`, `ReadyToTick`
(logged), one `TickRS`, `IggyPlayerDraw`.

The table is `FFX.exe`'s: the 35 slots `gdraw_createContext_00a35780`
stores at `0x01a85828` (slot 12 `MakeVertexBufferBegin` is the `+0x30`
above; slots 28 and 29, the mask callbacks, are null there and here),
argument counts from each function's `ret n`; `GetInfo` answers as
`0x00a39900` (8 stencil bits, max id `0x1ffe`, max texture `0x2000`).

```text
# i686 only (cmd, after vcvarsall x86; no unicorn, no bindgen):
cargo build --release --target i686-pc-windows-msvc -p ffx-iggydump
set FFX_GAME_DIR=<game dir>
ffx-iggydump [<out dir, default iggydump-out>] [<frames, 60>] [<text, "Turbo x2">]
ffx-iggydump shapes <movie> [<shape id>] [<tolerance>]   # the SWF's edges (swf crate), flattened by Iggy's rule
```

Output (git-ignored `iggydump-out/`, game data: never commit):
`<movie>/setup.jsonl`, `frameNNN.jsonl` (one JSON object per GDraw call;
`MakeVertexBufferEnd` with every vertex and index, `DrawIndexedTriangles`
with the primitive words, the render state's first 0x80 bytes and the
vertices it draws), raw `vbN.vtx` / `vbN.idx`, `texN_WxH_fF.raw`, and
`summary.txt`. `IGGYDUMP_TRACE=1` echoes each call to stderr; a crash
prints its address. Summary for `box.swf` (all three movies alike):

```text
box.swf frame 0: 0 draws, 0 vertex buffers made, 0 textures made, 0 texture updates, 0 buffers live
box.swf frame 1: 47 draws, 45 vertex buffers made, 2 textures made, 0 texture updates, 45 buffers live
box.swf frame 59: 48 draws, 0 vertex buffers made, 0 textures made, 0 texture updates, 46 buffers live
```

Shapes are tessellated once (frame 1) and the buffers reused; the two
textures are the AA ramp's companions (a 64x1 gradient ramp for shape 3's
linear gradient). Calls per draw: `GetInfo`, `SetViewSizeAndWorldScale(1280,
720, 1, 1)`, `RenderingBegin` (twice, nested), `RenderTileBegin(0, 0, 1280,
720, pad 0)`, the draws, `RenderTileEnd`, `RenderingEnd` twice.
`SetAntialiasTexture(2, [0, 0xffffffff])` once at player creation.

## Worked example

**Shape 3, the tip's background** (SWF edges, `shapes box.swf 3`): two
closed rectangles; the inner one (1.2..205.2 x 3.55..151.55) has fill 1 on
both sides, so it is no fill boundary; the outer one, `move 206.15 155,
L 0 155, L 0 0, L 206.15 0, L 206.15 155`, with fill 1 inside. Dumped
`vb1` (17 vertices, 39 indices, begin format 5, drawn as primitive
format 1):

- **Positions are in shape space**, pixels (twips / 20) as `f32`, not
  screen: the four interior vertices (AA 32, offset 0) are exactly the
  SWF corners `(206.15, 155) (206.15, 0) (0, 0) (0, 155)`. Match.
- **Fringe**: 13 vertices, all before the interior ones. Each corner gets
  outer copies (AA 8, offset `+/-32` = half a pixel in the shader's `/64`)
  along each adjacent edge's normal (two per corner) and one inner copy
  (AA 24) with the diagonal miter offset (`(32, 32)` at `(0, 0)`), except
  the path's start/close corner `(206.15, 155)`, which gets two inner
  copies, `(-32, 0)` and `(0, -31)`: the outline is not joined where it
  closes.
- **The fringe goes through the matrix and back**: fringe positions read
  `155.00002` where the interior has `155`, and two offsets are 31, not
  32: the stroker works in screen space (`gr_strokepath_build_10058bb0`)
  and maps back through the inverse 2x2, so the port must do the same
  arithmetic in `f32` to match bit for bit.
- **Triangle order**: indices `1,2,0 4,5,3 1,3,0 1,5,3 7,8,6 4,6,3 4,8,6
  7,10,6 7,9,10 11,0,12 11,2,0` (11 fringe triangles, corner by corner),
  then the interior `14,13,16 14,16,15` (two triangles, last).

**Shape 10** (a curved fill, 0..37.55 x 0..38.1, 3 subpaths, 41
quadratic and straight edges): `vb41`, 1,425 vertices, 451 interior (441
distinct at 0.01 px). The SWF edges flattened by the rule in step 4
(`shapes box.swf 10 <tol>`) give the same point set at `tol` between
0.0285 and 0.0295 shape px (424 of 441 equal to 0.01; 17 more differ by
0.01 only, rounding), so the shape was tessellated for a scale near 8.6
(`0.25 / 8.6`). The interior vertex order walks the polylines (from
`(34, 5)` with points spaced at uniform t, as the power-of-two
subdivision predicts). The 8 points of the curve `Q 30.05 35.2 32 30`
from `(23, 35)` looked absent here; they are not (see "Front stage":
the scale is 8.372093, not 8.6).

**Text**: no `UpdateTextureRect` in 60 frames: in this run the tip's
glyphs are tessellated outlines (`vb42`..`vb48`, in em units, bounds about
0..0.69 x -0.8..0), not the font cache. The game may differ (the
bitmap-font suffix and caching calls the game makes elsewhere were not
reproduced).

**Settled by the dump**:

- AA 8 / 24 / 32 vertices are written by Iggy into the vertex buffer (no
  GDraw involvement); layout above.
- Triangulation order: fringe triangles first, interior last; interior
  vertices follow the polylines.
- `MakeVertexBufferBegin`'s format argument is 5 for shapes while the
  draw's primitive says 1; the primitive's words `+0x14..+0x1c` are not
  uniforms (`0x11`, `1.7f`, `0x12` in a non-buffered draw).
- `p5`: still open. `SetViewSizeAndWorldScale` passes scale 1, 1 here; the
  effective `max(sx, sy) * p5` for shape 10 is about 8.6. The world
  matrix is not in the render state's first 0x80 bytes as plain floats
  (it is likely behind the pointers at `+0x28`, `+0x2c`).

First port step: the fringe for a straight-edged fill (shape 3, `vb1`):
outline offsets, corner copies and the triangle order above, checked bit
for bit against `vb1.vtx` / `vb1.idx`; then flattening (step 4) against
`vb41`'s interior points.

## Port status (`crates/ffx-iggy-draw`, stage capture)

`ffx-iggydump` redirects the two calls `swf_drawable_buildFills_10027aa0`
makes (`call` at `0x10027ea6` to the stroker, `0x10028008` to the
triangulator) to recording forwarders, writes each call to
`<movie>/stages.jsonl` and byte-compares the stroker output with the Rust
port (`<movie> port: stroke m/n match`; `IGGYDUMP_NO_HOOKS=1` turns it off).

Settled by the capture (box.swf, shape 3, the tip background):

- **`p5` is 1.0** here and the matrix is the full shape-to-screen matrix:
  `m = [0.9772832, 0, 0, 4.4561057]`, `t = (0.10666667, 72.83721)` (the
  tip box is stretched 4.46x vertically), so the tolerance is
  `0.25 / 4.456` shape px. Screen `x = py*b + tx + px*a`, `y = d*py + ty + px*c`.
- **Stroker output list**: node words `0` next, `2` u16 indices, `3`
  vertices (16 bytes, format 1, screen space), `4` index count, `5` vertex
  count. Shape 3: one node, 13 vertices, 33 indices (the 11 fringe
  triangles of "Worked example").
- **Fringe vertices sit exactly on the screen-space corners**; the AA width
  is all in the int16 offsets. `155.00002` is the map back:
  `(763.5336 - 72.83721) * (1 / 4.4561057)` in `f32`
  (`x' = (y - ty) * i1 + (x - tx) * i0`, inverse `[d, -b, -c, a] / det`).
- **Offsets truncate**: `0x100516d0` stores `(int)v` clamped to int16, no
  rounding; that is where `31` comes from (a unit normal a hair below 1
  times `32 / half-width`, half-width `(DAT_100c8068 / p5) * 0.5`).
- Stroker input: the fill outline in shape space (shape 3:
  `(206.15, 155) (206.15, 0) (0, 0) (0, 155)`, flag 0, extra word 8),
  walked backwards unless `flip` xor `det < 0`.
- Flattening: `0x10048c50` emits nothing at depth 33 and beyond;
  `0x100488d0` drops a point when the fill style word is 0 or the point
  repeats. Both ported (`ffx_iggy_draw::flatten`, `shape`); checked end to end ("Front stage").

Ported (`stroke::aa_mesh`): the whole AA mesh for closed polylines with
the default join. **Every stroke call of box, box_kr and box_ch matches
byte for byte** (vertices and indices): `stroke 45/45 match` in each.
What it takes, from the machine code:

- `DAT_100c8068` is 1.35 (AA band width in px, `.data`): half-width
  `hw = (1.35 / p5) * 0.5`, offset scale `32 / hw`.
- `0x1004e750` (edge normal) is **x87 code**: `f = hw * (1 / sqrt(dx^2 +
  dy^2))` in double precision (Win32's default precision control), only
  `n = (-(dy f), dx f)` rounded to `f32`; then `p - n` (outside, AA 8) and
  `p + n` (fill side, AA 24) in SSE `f32`. Doing it in `f32` leaves one
  offset in box.swf off by one.
- Offsets are `(int)((q - p) * scale)` clamped to int16 (`cvttss2si`):
  truncation. The `31`s come from `p` near y = 763 losing low bits of `n`.
- Style bytes (built on the stroker's stack): `+0x4a` = 1 (bevel join),
  `+0x49` = 0, `+0x4b` = 8. The miter-join (`+0x4a` = 2, with the limit at
  state `+0x80`) and round paths of `0x100516d0` are not used here.
- Per joined corner (`0x100516d0`): the side test
  `out.x * in.y <= out.y * in.x`; on the fill side the two `p + n` offset
  lines are intersected, else the two `p - n` lines (`0x1004e880`). A
  miter gives three vertices (miter, then the other side's outgoing and
  incoming points) and the corner triangle (`b+1, b+2, b` on the fill
  side, `b, b+1, b+2` on the other); no intersection gives two vertices at
  the midpoints `(a + b) * 0.5` (outside first) and no triangle. Then the
  quad of the edge into the corner: `(A.out_out, B.fill_in, A.fill_out)`,
  `(A.out_out, B.out_in, B.fill_in)`. The start point is not joined (4
  vertices) and its two edges come last. All polylines of a call share one
  output node (indices continue).
- `0x1004e880` (line intersection), read from the disassembly (Ghidra's
  decompile of it is wrong): no result when `dot > 0` and `dot^2 >=
  |d1|^2 |d2|^2 * 0.999694023409` (x87; `0x100b42f0`), when the cross
  product is 0, or when the two start points are within 0.125 px (times
  `p5`) on both axes; else `t`, `u` along each line and, if `t > -1`, the
  point `a + d1 t`; else if `u < 1`, `b + d2 u`; else `b + 0.999 d2` when
  `|d2| <= |d1|`, `a - 0.999 d1` otherwise.

Not ported: the miter and round joins, caps and open paths (unused by
box*), `0x1004fd60` (the intersection variant used when a neighbouring
segment is a curve record; not hit by box*), the node split when the
vertex buffer fills (`0x1004e680`; one node suffices for box*).


### Triangulator (`crates/ffx-iggy-draw/src/triangulate.rs`)

The capture compares `swf_triangulate_10048170`'s output (record `+8`
vertices, count in its 8th argument; `+0xc` u16 indices, length in the
7th) with the port: `triangulate a/n match` per movie.

- Source file `triangulate_ears.c`: ear clipping. `0x10048170` drops each
  polyline's closing duplicate, sums the winding of all polylines, marks
  the ones wound the other way as holes (each with its minimum-x point),
  sorts by that point (`qsort`, comparator `0x10048070`), bridges each hole
  into the outer polyline whose crossing (`0x10047f90`) is the largest x
  left of it (`0x10047da0`, `0x10047a20`), then copies every outer
  polyline with more than 2 points into one vertex array and clips each
  (`0x10046ab0`) with its first vertex as the index base.
- `0x10046ab0` (ported): nodes reversed when the polygon's area is
  positive; clean-up passes (exact repeats; points within one pixel,
  `1 / (scale * p5)`, of the next unless the cut crosses, `0x10046190`,
  only above 4 points); reflex = turn `< 0.001`; spikes (prev and next
  within 0.001) cut first; then from the current node, the first node
  with turn `>= 0` and no reflex node inside (`0x10046330`: edge tests
  with tolerance `|area| * 1e-4`, the ear's own neighbours excluded) is
  cut, else the last convex one; each cut (`0x10046890`) emits
  `(next, cur, prev)` and the search resumes at `prev`. A reflex node
  leaves the set once its turn exceeds 0.001.
- vb1's interior order (`14,13,16 14,16,15`) is reproduced (unit test).

Results (box, box_kr, box_ch, 10 frames): `stroke 46/46 match,
triangulate 46/46 match, buffer 46/46 match` in each movie. Hole
bridging, read from the disassembly (Ghidra drops the register
arguments of these helpers):

- `0x10048170`: hole = area sign against the total's; its first point of
  least x (strict `<`). Only when some polyline is a hole, all records
  (16 bytes: count, points, hole flag, that index) are sorted with the
  CRT `qsort` (comparator `0x10048070`: `pts[min].x`, outer polylines
  index 0); the port reproduces MSVC's `qsort` (median of three,
  selection `shortsort` at 8 or fewer) so ties keep the original's order.
  Then, in sorted order, each hole with more than 2 points goes into the
  non-hole polyline with the largest `0x10047f90` crossing (strict `<`,
  first wins); no candidate turns the hole into an outer polygon.
- `0x10047f90` (`esi` polyline, `ebx` point): for each edge
  `prev -> k` spanning the point's y (`pk.y <= h.y <= pp.y` with
  `pk.y != pp.y`, or `pp.y <= h.y <= pk.y`), `x = (pp.x - pk.x) *
  (h.y - pk.y) / (pp.y - pk.y) + pk.x` in x87 double; keeps the largest
  `x < h.x` above `-1e20`. `0x10047cc0` is the same on the chosen outer
  polygon with one edge direction only (by winding) and returns the
  edge's `prev` index.
- `0x10047da0`: from that index `b` and `b + 1`, walking outwards, the
  first outer vertex with `x <= h.x` whose segment to the hole point
  crosses neither polygon (`0x10047c10`: `0x10046190` against every edge
  not ending at the vertex); failing that, every (hole point, outer
  vertex) pair in order. `0x10047a20` then picks, among the copies of that
  outer point (earlier bridges repeat points), the first whose corner
  faces the hole point (`f32` turn tests at 0.001, convex and reflex
  corners, flipped by winding), and `0x10047910` splices
  `outer[..=i] hole[j..] hole[..=j] outer[i..]` (2 points added per hole).
- `0x10046190` (segment crossing) and `0x10046330`'s three edge tests are
  x87 double, not `f32` (only `s1.x - s0.x` is stored as `f32` in the
  former). `0x10046330` with the reflex node on the ear's own point (a
  bridge) walks both loops the two nodes split the polygon into (`f32`
  SSE sums) and counts the node only when both wind negatively.
- Reflex grid: at 4 or more reflex nodes, `0x100465d0` sizes a grid
  `clamp(trunc(sqrt(reflex)), 4, 32)` cells a side over the remaining
  nodes' bounds (scale `(cells / extent) * 0.99` in `f32`), `0x100466d0`
  files each reflex node at `floor((p - min) * scale + 0.005f)`, and an
  ear tests only the cells its bounds cover, padded by `0.004f`
  (`floor((v - min) * scale -/+ 0.004 + 0.005)`, x87 double). The box_ch
  call that differed at triangle 20 matches with the grid and the double
  edge tests both ported (not isolated which one it needed).

**Whole buffer**: `ffx-iggydump` keeps the port's stage outputs (fringe
mapped back through the inverse 2x2, interior points as AA 32, offset 0)
and checks them against every `MakeVertexBufferEnd` (`buffer` tally,
`"f":"buffer"` lines). Layout: per stage call in call order, the fringe
segments then the interior, each block's indices rebased on the vertices
before it; one fill per buffer in box*. Shape 10: 6 polylines, 441 points;
451 interior = 441 + 2 per bridged hole x 5.


### Front stage (`crates/ffx-iggy-draw/src/shape.rs`)

`shape::tessellate(shape, params)` goes from Iggy's edge list to the
fill meshes and `shape::buffer` to the bytes `MakeVertexBufferEnd` gets;
`ffx-iggydump` builds each buffer from the SWF alone (records parsed with
the `swf` crate, converted in `crates/ffx-iggydump/src/swfshape.rs`; the
matrix, `p5`, the scales and the AA level come from the hooked
`swf_drawable_buildFills_10027aa0` call) and byte-compares it:
`from-swf 46/46 match` in box, box_kr and box_ch (10 frames, every shape
and glyph those movies draw). Read from the disassembly:

- **Iggy's shape** (buildFills argument 3): `+0x10` records of 0x18 bytes
  (end point, control point, kind byte `+0x10`: 1 move, 2 line, 3 curve;
  fill 0 at `+0x12`, fill 1 at `+0x14`), `+0x14` their count, `+0x18` the
  fill styles (count first, 0x3c bytes each, type byte at `+4`).
  Coordinates are `twips as f32 * 0.05` (not `/ 20.0`: shape 3 differs).
  Iggy splits a SWF shape at every `new_styles` record: each style table
  is a shape of its own, and that record's move ends the previous one.
  Glyphs (DefineFont3) are in em, `twips / 20480`, with SWF fill 0 moved
  to side 1; buildFills gets them with argument 10 = 1 (one fill record)
  and `p5` = 32.
- **`swf_polygonalize_10048e60`**: two open polylines, side 0 (fill at
  `+0x12`) and side 1 (`+0x14`, reversed when flushed). A move, or a line
  or curve with the same fill on both sides, flushes both. A line goes
  to both sides (`0x100488d0`: a style change flushes the side; style 0
  adds nothing; the end point is dropped when equal to the last). A curve
  first opens both sides at the current point, then flattens
  (`0x10048c50`) on each side whose fill is not 0. Flushed polylines go to
  their style's list; at the end `0x10048990` chains each list (first
  polyline, then any whose start equals the chain's end, swap-removing as
  it goes) into 16-byte records whose last word is the point capacity (4,
  doubling): the `extra` the stroker and triangulator receive.
- **`0x10048c50`**: past depth 33 inside the split loop it returns with no
  chord at all (the earlier port emitted one; box* never gets that deep).
- **`0x100480b0`** (winding, run per record before the stroker): drops each
  polyline's closing duplicate in place and sums `y[i] x[i-1] - x[i]
  y[i-1]` in x87 double (AT&T `fsubrp %st, %st(1)` is `st(1) - st`, so
  the sign is the reverse of the shoelace term); the stroker's `flip` is
  `sum > 0`.
- **buildFills**: `inv = 1 / (max(sx, sy) * p5)`, tolerance `0.25 * inv`,
  one 0x40-byte record per fill style: no polylines, nothing; else the AA
  band (level 8 or more, skipped for a bitmap fill whose one polyline is
  an axis-aligned rectangle), mapped back through the inverse 2x2, then
  the triangulation with `inv`. `makeVertexBuffer` lays the records out
  in order, each fringe then interior.

**Shape 10's 8 points are not missing.** The curve `Q 30.05 35.2 32 30`
from `(23, 35)` is in the triangulator input and in `vb41` (its 8 chords
on the side-1 polyline, which is reversed, so they run from `(32, 30)` back
to `(23, 35)`). The "absent" reading came from the `f64` prediction in
"Worked example" at an assumed scale near 8.6; the real one is
`max(0.711, 8.372) = 8.372093`, and the port at that tolerance gives
the same 441 points as the original.

Not ported (not reached by box*): the culling path (player `+0x1d0c`,
`+0x1d10`, `+0x1d14` set) and the path for a nonzero 7th argument of
`0x10048e60`; buildFills' rectangle test when `DAT_100ccd30` or
`DAT_100ccd38` is set; line styles (strokes of SWF lines are drawn
elsewhere). The bitmap character test is ported (see "Other movies").


### Other movies (2026-12-09)

`ffx-iggydump` now plays every movie the native translator plays, each
driven as the game drives it (`MOVIES` in `dump.rs`; `IGGYDUMP_MOVIES=a,b`
keeps names starting with those prefixes): `box*` `OnPlay(0, text)` then
`GotoFrameRS(0, 0)`; `speed_2`, `speed_4` `OnEnable()`; the seven other
icons (`invincible`, `enemy_0`, `enemy_1`, `autobattle`,
`autobattle_disable`, `freecamera`, `time_stop`), `chocobo` and
`openingscreen` created and ticked only (`getFontBitmapSuffix` answers
`_s`, `getLocByStr` its argument). All at `SetDisplaySize(1280, 720)`;
the game's 50x50 chocobo viewport is not reproduced. Tallies, 10 frames:

```text
box.swf port: stroke 46/46 match, triangulate 46/46 match, from-swf 46/46 match, buffer 46/46 match
box_kr.swf, box_ch.swf: the same
speed_2.swf port: triangulate 1/1 match, from-swf 1/1 match, buffer 1/1 match
speed_4, invincible, enemy_0, enemy_1, autobattle, autobattle_disable, freecamera, time_stop: the same
chocobo.swf port: stroke 133/133 match, triangulate 133/133 match, morph-built 79/79 match, inline 158/158 match, screen-path 79/79 match, from-swf 46/46 match, buffer 46/46 match
openingscreen.swf (900 frames) port: stroke 425/425 match, triangulate 425/425 match, from-swf 48/48 match, buffer 48/48 match, morph-built 369/369 match, inline 738/738 match, screen-path 369/369 match
box.swf, box_kr.swf, box_ch.swf (10 frames): screen-path 18/18 each (closed straight outlines, `ffx_iggy_draw::screen`, 2026-12-09)
```

(120 frames, except where noted.) The capture now moves what a
buildFills call left behind, when no buffer followed it, to an inline pool
as the next call starts (`makeVertexBuffer` makes one call per buffer).
Inline draws are compared against that pool.

**Bitmap character types** (openingscreen vb1, shape 414, a 660x70
bitmap fill; now `from-swf 48/48`). buildFills skips a bitmap rectangle's
AA band only when the fill's character (`+0x3c`) has type byte
`+0x14 == 4` (`0x10027d81..0x10027d90`, `Shape::bitmap_chars`). Iggy's tag
loader sets that byte:

- `DefineBitsLossless` (`0x1000a8b0`, called with version 1 for tag 20 at
  `0x1000c883`, 2 for tag 36 at `0x1000c8e3`): 3 (`0x1000a99e`), raised to
  4 when the version is 2 and the format byte is 3 (colour-mapped) or 5
  (ARGB) (`0x1000a9d0..0x1000a9e0`; the decode paths at `0x1000ac10` and
  `0x1000ac63` repeat the rule). A version-2 format 4 (15-bit) stays 3.
- JPEG (`0x1000a600`; version 1 `DefineBits` at `0x1000c704`, 2
  `DefineBitsJPEG2` at `0x1000c7c4`, 3 `DefineBitsJPEG3` at `0x1000c823`):
  `(version != 2) + 3` (`0x1000a673..0x1000a67c`), so 4 except JPEG2.

The icons' bitmaps are `DefineBitsLossless2` ARGB (4); shape 414's is a
version-1 `DefineBitsLossless` (3), so it keeps its AA band. No localized
texture is involved. `swfshape::bitmap_types` (ffx-iggydump) ports the rule.

Newly ported or settled:

- **Bitmaps placed directly** (the icons): Iggy builds the shape
  `M 0 0, L w 0, L w h, L 0 h, L 0 0` in pixels, fill 1 on side 1 (the
  move too), one fill of type `0x41` (clipped, smoothed bitmap). It is an
  axis-aligned bitmap rectangle, so the AA band is skipped
  (`swfshape::bitmaps` builds it from `DefineBitsLossless` / JPEG sizes).
- **A record without an AA band is written as bare `float2`** (8 bytes a
  vertex) though `MakeVertexBufferBegin` still says format 5: the icon's
  buffer is 32 bytes, `(0,0) (0,64) (64,64) (64,0)`, indices `1,0,3 1,3,2`
  (`FillMesh::aa`).
- **Indices restart at 0 with every fill record**: in a buffer with two
  fill styles (chocobo shape 2) the second record's fringe indices start at
  0, not after the first record's vertices; each record is its own draw
  with its own vertex offset. `shape::buffer` and the dump's assembler
  rebase per record (this was chocobo's 5 index mismatches).
- **Morph shapes** (`swf_polygonalize_10048e60`, the nonzero 7th argument,
  from `0x100496eb`; `shape::morph`). buildFills passes its argument 8 (the
  ratio; -1 for a plain shape, clamped to 0 by the polygonalizer) and 9
  (the end shape) as the polygonalizer's 6th and 7th. The end shape is a
  run of arrays 0x28 bytes apart from `+0x10` (records, count), one per
  subpath starting with its move. A start move takes record 0 of the
  current array without advancing; every other record takes the next one
  from index 1, moving to the next array (index 1) when the current one is
  used up. Each point is `(end - start) * ratio + start` in SSE `f32`
  (control points of curves too); kind and fills come from the start
  record; the rest is the plain path. From the SWF: Iggy keeps a morph's
  fills swapped (SWF fill 0 on side 1, as for glyphs), and where start and
  end edges differ in kind the straight one becomes a curve with its
  control at `(p0 + p1) * 0.5` in `f32` (`Q 33.375 69.725006 41.5 70.3`).
  The dump checks each morph's start against Iggy's records and its end
  arrays against Iggy's, bit for bit (`morph-built 12/12`).
- **Morphs get no vertex buffer.** Their buildFills is not followed by
  `MakeVertexBufferBegin/End`; they are drawn inline
  (`DrawIndexedTriangles` with buffer 0; 6 such draws in chocobo frame 1).
  The port's morph meshes are built but not yet compared with those inline
  draws: next step. `buffer 43/46` is the capture-side assembler, which
  still mixes the morph's stage calls into the next buffer.
- **`+0x1d14`** is the matrix pointer when argument 10 is 0 (`neg; sbb;
  not; and` at `0x10027b58`), not a culling switch; the cull path needs
  `+0x1d0c` and `+0x1d10` too, still unset in every movie here.

Not reached by these movies, so not ported: the culling path
(`+0x1d0c..`), buildFills' alternative rectangle branch, miter and round
joins, caps and open paths (every stroke call is the AA band of a closed
fill). `openingscreen` reaches its first shape only at frame 9 of 10: the
one buffer (vb375, shape 414, 17 vertices) is mixed in the check with a
`float2` bitmap rectangle from an earlier buildFills whose buffer never
came (`660 x 70`), the same queueing issue as the morphs; it needs a
longer run and the inline-draw comparison.

## Draw stream

What `DrawIndexedTriangles` receives. The dump writes the raw first 0x80
bytes (`rs`) and a decoded form (`st`) for every draw. The layout comes
from GDraw's own reader, `gdraw_setRenderState_00a3c6c0` in FFX.exe
(ported in M4 as `ffx_glue_other::h4b_g::set_render_state`). The values
below were checked against the dumps (120 frames each; openingscreen 900).

| Offset | Field | Read by GDraw as | Seen |
|---|---|---|---|
| `+0x00` | draw id (int) | depth `1 - (id + 1) * k` (`0x00b7a960`) | rises in draw order |
| `+0x04` | flags | bit 0 depth test, bit 1 depth write (`getDepthStencilState(flags >> 1 & 1, flags & 1, ..)`), bit 2 screen space (state `+0x7a4`/`+0x7a8` scale, not the matrix), bit 3 scissor on | 3 shapes; 11 (3 + scissor) in box; 0 mask writes; 4 the screen-space draws; 19 (3 + 0x10) in openingscreen. Bit 4 (0x10) is Iggy's own: the inline (morph) draw loop at `0x1007cd30` ORs it into the state after the first fill record of an object is drawn (`0x1007cd56`, after `0x1003ceb0`), so it marks the second and later draws of one object; GDraw never reads it (FFX.exe `gdraw_setRenderState_00a3c6c0` tests bits 0..3 only) |
| `+0x08` byte | texgen on | 8 words from `+0x50` go to vertex constants `+0x30` | 1 on gradient and bitmap fills |
| `+0x09` byte | kind | pixel shader `n + 3 * kind`; kind 4 adds `+0x70` | 0 solid, 1 bitmap or linear gradient (icons 64x64, box's 64x1 ramp), 3 radial gradient (chocobo's type-0x12 fills, 64x1 ramps); 4 (focal) unseen |
| `+0x0a`, `+0x0b` | sampler wrap, filter | sampler `+0x7b4 + 4 * (a + 4 * b)` | always 0 here |
| `+0x0c` byte | blend | `OMSetBlendState(+0x7d4 + 4 * blend)` | 1 everywhere except 3 on some chocobo and openingscreen gradient fills |
| `+0x0d` byte | blend-5 pixel shader | `+0x9c + 8 * b` | unused (blend 5 unseen) |
| `+0x10` byte | stencil test mask | `getDepthStencilState(.., r.b[0x10], r.b[0x11])`, ref 0xff | box: 1 and 2 on masked draws |
| `+0x11` byte | stencil write mask | the same; also a stencil-only draw (no pixel shader) | box: 2 on the mask's own draws (flags 0) |
| `+0x18` | colour-transform add (pointer to 4 `i16`, / `0x00b170c0`); `+6` nonzero selects the alpha-add shader | pixel constants `+0x10` | null in every movie here |
| `+0x1c` | texture handle | view + sampler | the 64x1 ramps, icon bitmaps |
| `+0x28` | pointer to 4 floats | vertex constants `+0x20` | the inverse 2x2 of the world matrix (speed: `[0.05, 0, 0, 0.0889]` for matrix `[20, 0, 0, 11.25]`): scales the AA offsets |
| `+0x2c` | pointer to the 2x3 matrix | vertex constants (with the depth) | shape to screen |
| `+0x30..+0x3c` | colour (4 floats) | pixel constants `+0` | solid fills: the fill colour times the colour transform (chocobo `[0.247, 0.212, 0.063, 0.5..1]`); textured: the multiply (`[1, 1, 1, 1]`) |
| `+0x40..+0x4c` | scissor rect (ints) | flag 8 only, less the target origin | box's clipped tip |
| `+0x50..+0x6c` | texgen, 2 planes of 4 | vertex constants `+0x30` | `u = 0.193 x - 8.43`, `v = 0.193 y - 12.9` (a chocobo gradient) |
| `+0x70..+0x7c` | focal constants | kind 4 only | unused |

Blend states (`0x00c85ab0` in FFX.exe `.data`, three words each: enable,
source, destination; D3D11 blend ids; made by `0x00a35670` with write mask
0xf, a source of 9 gets alpha source 7):

| Index | Enable, src, dst | Meaning |
|---|---|---|
| 0 | 0, ONE, ZERO | off |
| 1 | 1, ONE, INV_SRC_ALPHA | premultiplied alpha (every shape) |
| 2 | 1, DEST_COLOR, INV_SRC_ALPHA | multiply |
| 3 | 1, ONE, ONE | add (chocobo's glow, openingscreen) |
| 4, 5 | 0, ONE, ZERO | filter and the special mode (blend 5 handled apart) |

**Masks (`ffx_iggy_draw::mask`).** FFX.exe leaves GDraw slots 28 and 29
(`DrawMaskBegin`, `DrawMaskEnd`; Iggy's `iggy_start_masking` `0x1003d390` and
`iggy_end_masking` `0x1003d490`) null, and Iggy tests the slot before calling,
so a mask sends no GDraw call of its own. It is stencil state in ordinary
draws plus `ClearStencilBits` (slot 5). Iggy keeps 8 slots (player `+0x1cf4`,
one `i16` each: >= 0 in use, -1 free, -2 freed but its stencil bit not yet
cleared) and a byte block per clip level (player `+0x1a14 + level * 0x1c`):
`+4` slots in use, `+5` test mask, `+6` write mask, `+7` bits freed since the
last clear. `0x1007e100` copies `+5` and `+6` into render state `+0x10` and
`+0x11`.

| Step | Function | Effect |
|---|---|---|
| alloc | `0x10016690` | first -1 slot, else the last -2 slot after a clear; `+6` and `+4` get the bit; none left: error 0x6a, "Too many masks are nested" |
| draw the mask | traversal `0x10017570` | draws with test `+5` (the parent masks), write `+6`, flags 0 (no depth, no pixel shader) |
| finish | `0x100167a0` | `+6` loses the bit, `+5` gains it: later content draws with test = the finished masks, flags 3 |
| free | `0x10016750` | slot = -2, `+7` gains the bit, `+5` and `+4` lose it |
| clear | `0x1007e300` | `ClearStencilBits(+7)`, every -2 slot becomes -1; only `0x10016690` calls it, when no -1 slot is left |
| new level | `0x1007e370` | copies `+0`, `+4`, `+7` from the level below; `+5` and `+6` start 0 |

A freed slot is not reused until a clear, so bits climb 1, 2, 4, ... 0x80 in
a frame and the ninth mask clears the freed bits (saveload: a freed-and-
reallocated slot shows as a write draw, `ClearStencilBits(0xfe)`, the same
write draw again). Slots reset to -1 each frame. Frees are not visible to
GDraw; the port places them after the last draw that tests the bit.

**Mask stage** (`ffx-iggydump`, `mask-alloc`, `mask-clear`, `mask-test`
per frame, `ffx_iggy_draw::mask::replay`): the captured stream of draw
`(test, write)` bytes and `ClearStencilBits` is replayed through the model.
`mask-alloc`: the write bit of each new mask is the slot the model picks;
`mask-clear`: a clear is sent exactly where the model sends it, with its
bits; `mask-test`: a draw's test mask holds only finished, live masks.
Movies with masks (60 frames): box, box_kr, box_ch (116 write draws each),
pausemenu (140), escmenu (see the tally below), saveload_jp, _kr, _ch
(`ClearStencilBits` 60 each); the icon, speed, enemy, chocobo and opening
movies have none.
Tallies (60 frames per movie, `mask-alloc`, `mask-clear`, `mask-test`): box, box_kr, box_ch 116/116 and 2774/2774 (no clears); escmenu 140/140 and 2280/2280; saveload_jp 840/840, 60/60, 8580/8580; saveload_kr and _ch 840/840, 60/60, 3420/3420. The model frees the cleared bits at each clear.

**Draw kinds by movie** (`st` tuples, counts over the run): box has solid
fills (blend 1, some scissored, some stencilled), one linear-gradient fill
(kind 1) and its mask. Each icon and speed movie is one bitmap draw
(kind 1, texgen, 64x64). chocobo has solid, linear (kind 1) and radial
(kind 3) fills, some additive (blend 3). openingscreen is mostly radial
(kind 3) and linear (kind 1) fills. No movie uses a colour-transform add,
wrap or filter modes, focal gradients or blend 5.

**Draws without a buffer.** Morphs never get `MakeVertexBufferBegin/End`.
Each fill record is drawn inline (buffer 0) as two draws: the fringe
(format 1) and the interior as bare `float2` (format 0), each indexed from
0. The port's records match every one of them: `inline 158/158` (chocobo,
120 frames), `738/738` (openingscreen). Draws with AA 8 and 19, offsets 0
and screen positions (flags 4, `c28` the identity) come from another path,
`0x1007d019` -> `gr_strokepath_10057eb0`. That path is not ported and is
tallied as `screen-path` (chocobo 79/79, openingscreen 369/369 after the 2026-12-09 ports below).

Located (2026-12-09, from the disassembly; not ported): the screen-path
draws are the **line styles of morph shapes**, which is why their count
equals `morph-built` in both movies. The function holding `0x1007cd30`
(the inline fill loop: each 0x14-byte fill record drawn by `0x1003ceb0`,
flag 0x10 ORed in after the first) ends by stroking the morph's lines in
screen space: `0x1007d019` calls `gr_strokepath_10057eb0` (cdecl, 12
arguments, `add esp, 0x30`) with the player, the scale pair built at
`0x1007cf16..0x1007cf34` from player `+0x19ec`/`+0x19f0`, the offsets
from `+0x1a04`/`+0x1a08`, the width from the caller's `[ebp + 0x10]`
(x87 `fld`/`fstp` to f32) and the callback `0x1007c340`. `0x10057eb0`
sets tolerance `player[+0x192c]^2`, builds a stroker state on its stack
and walks the path through `0x1004e440`; segments go through
`0x10056130` (13 calls), `0x10054ac0`, `0x10054970`, `0x10057c50`, and
`0x1004e570` emits. The callback `0x1007c340` hands each output node to
`0x1003dba0`, which starts a render state with `0x10073c70`, ORs flag 4
(screen space, `0x1003dd3e`) and draws through `0x1003c7a0`. The outer
loop of `0x10057eb0` runs to `0x100585f6` (about 1,850 bytes).

**Stroke setup (`0x10057c50`, ported as `stroke::line_width`).** Read
from the disassembly; Ghidra's decompile has the branches wrong. Register
arguments: `esi` the stroker state, `edi` the line style, the stack word
the morph end (nonzero: width lerped from `+0x40` to `+0x44` by state
`+0x34`). Half-width `hw = scale * width * 0.5`, where `scale` is entry
`(b & 1) + 2 * (b >> 1 & 1)` (`b` = style byte `+0x4b`, the no-scale bits)
of the 4-float table at state `+0x78`, which the caller builds at
`0x1007cf16..0x1007cf34` from player `+0x19ec`, `+0x19f0` and the matrix
scales. With AA (state `+0x10`), `k` = state `+0x7c`:
- `hw * k <= 1`: `hw = 1 / k` (a hairline);
- `k * hw >= 1`: `hw += 0.7 / k`, centre AA `trunc(hw * k * 0.35714287 *
  32)`; a hairline at `k = 1` gives `hw = 1.7`, AA 19, the values seen in the
  `screen-path` draws (the tally keys on AA 19; in the one draw measured,
  chocobo frame 1 draw 3, edge vertices sit 1.7 px from the centre);
- between 0.5 and 1 (only when `k * (1 / k)` rounds below 1): a blend,
  `t = (k hw - 0.5) * 2`; below 0.5 an x87 `pow(2 k hw, 0.75)` path
  (`0x100972f0`, `_ftol2` `0x10095ec0`), out of reach after the clamp;
- edge AA (`+0x70`, `+0x74`) 8; `+0x68 = (hw / (aa / 32 - 0.25)) * 0.5`.

Without AA all three are 24. State `+0x80` = style `+0x3c` (miter limit)
times `hw`. State `+8` (whether joins and caps are drawn): style byte 0
nonzero copies state `+0xc`; else 1 unless state `+0xc` is 0 and style
`+0xb` (and `+0xf` for a morph) is 0xff. Constants in `.rdata`: 0.5
`0x100ab2d0`, 0.25 `0x100ab324`, 1.0 `0x100ab328`, 2.0 `0x100ac134`, 0.75
`0x100b37e0`, 1.5 `0x100b4308`, 0.03125 `0x100b4320`, 0.7 `0x100b4324`,
0.35714287 `0x100b4328`, 32 `0x100b432c`, 0.75 (double) `0x100b4330`.

**Path walk (`0x10057eb0`, plain path, from the
decompile; not yet checked against the disassembly).** Per Iggy edge
record (0x18 bytes, as for fills, line style at `+0x16`): a move or an
edge with line style 0 ends the open stroke (`0x10056130`); a line style
change ends it and reloads the style (`0x10057c50`); the first edge of a
stroke opens it (`0x10054970`); points are morphed `(end - start) * ratio
+ start` in f32, then mapped by the 2x2 (`param_3`) and translation
(`param_4`): `x = m1 y + t0 + m0 x`, `y = m3 y + t1 + m2 x`. Lines go to
`0x10054ac0(.., 0)`, curves to `0x10054ac0` with their control point and
flag 1 (flattened inside the stroker at tolerance `player[+0x192c]^2`).
The culling branch (player `+0x1d0c` and `+0x1d10`) snaps through
`0x100160a0` instead; unused here.

**Mesh layout of a `screen-path` draw** (chocobo frame 1, draw 3, 116
vertices, 444 indices, a closed outline): per corner a centre vertex
(AA 19) and three edge vertices (AA 8): the centre, the miter on one side,
then the two bevel points on the other side; a nearly straight corner has
two edge vertices (one per side) followed by the centre. Triangles: the
bevel fan around the centre (`c, b1, b2`), then for the edge into each
corner two quads per side of the centre line. That is the
`0x100516d0` join with a centre vertex (state `+0x14` set; `stroke.rs`
ports only the `+0x14` clear case, the fill AA band).

**Capture (2026-12-09, `crates/ffx-iggydump/src/screen.rs`).** The call at
`0x1007d019` is redirected to a cdecl forwarder. Arguments, from the
push sequence at `0x1007cfcf..0x1007d018` and the reads in `0x10057eb0`:
1 `[[ebp-0x124]+8]`, 2 the player, 3 the 2x2 `[ebp-0x140]` (player
`+0x19ec * (+0x19f4, +0x19f8)`, `+0x19f0 * (+0x19fc, +0x1a00)`), 4 the
translation `[ebp-0x130]` (`+0x1a04 * +0x19ec`, `+0x1a08 * +0x19f0`), 5
the scale table `[ebp-0x150]` (stored at state `+0x78`), 6 the start
shape (records `+0x10`, count `+0x14`, line styles `+0x1c`: count, then
0x4c bytes each; edge line style word `+0x16`), 7 the ratio (`f32`), 8 the
end shape, 9 state `+0x10` (AA on), 10 state `+0xc` (0 here), 11 the
callback, 12 its context. The return is the output list (node `+0x18` =
argument 9); the caller drops it: the callback draws each node while the
call runs. Each call writes a `"f":"screen-call"` line (matrix,
translation, table, ratio, edges with their line style, end arrays, raw
line styles) and each draw a `"f":"screen-draw"` line (vertices and
indices); the tally pairs each draw with the port's next queued node
(`ffx_iggy_draw::screen::stroke`, still `NotPorted`).

What the capture shows (chocobo, 120 frames, 79 calls):

- Every call has one line style, all 0x4c bytes zero (width 0: a
  hairline), matrix `[16, 0, 0, 9]`, table `[12.5, 9, 16, 1]`, AA 1;
  ratios 0 to 0.8, translations `(166.4..192, 0..7.2)`. Points are the
  morphed edges through the 2x2 and translation (`x' = 16 x + 192`,
  `y' = 9 y` for the first call); the first output vertex is the end of
  edge 1, i.e. the start point is joined last, as in the fill band.
- **All offsets are 0**: the AA width is in the positions. Edge
  vertices sit `hw = 1.7` px from the centre (AA 19); measured on the
  draw: `|(949.2444, 659.6287) - (947.58185, 659.2738)| = 1.700`.
- **Curves are not flattened before the join.** `0x10054ac0` (it ends at
  `0x10054d1f`, about 600 bytes; `0x10054d20` is a separate function of
  about 5,000 bytes, not part of it) keeps the previous point at state
  `+0x50`, stores the segment (start `+0xa8`, control `+0xc4`, curve flag
  `+0xc0` / `+0x108`, control `+0x10c`), takes the edge normal
  (`0x1004e750`) and joins the corner through `0x100516d0` with the
  segment record at `+0xcc` and the output slot `+0x114`. The curve body
  comes later: in a draw the corner at the curve's end is emitted before
  the curve's interior points. `0x10054d20` dispatches on `edx` (0:
  `0x1004f040`, which scales state `+0x64` by `+0x7c`, compares with
  `0x100b1074`, scales by 1.5 `0x100b4308` or `0x100b4304` and emits
  offset vertices: role not fully read; 2: a midpoint path).
- **Interior curve points are not the fill flattener's.** Curve 2 of the
  first call (screen `(362.72, 632.7)`, control `(463.2, 622.35)`, end
  `(605.28, 622.35)`) gets 7 interior points, the first two at t close to
  1/16 and 3/16 (odd sixteenths, not the chord ends of a t = 1/8
  split); a nearly straight morph-made curve (control at the chord's
  middle) still gets 3. Each interior point is two edge vertices, then
  the centre (AA 8, 8, 19); each corner is the centre first, then three
  edge vertices (miter, then the two bevel points), or two edge vertices
  then the centre when nearly straight.
- Triangles: per corner the bevel fan `(c, b1, b2)` (`0,2,3`), then per
  step along the path two quads per side of the centre line
  (`2,10,0  2,8,10  0,9,1  0,10,9`: previous outer, next centre, previous
  centre; previous outer, next outer, next centre; and the mirror on the
  other side).

**Ported for closed straight outlines (2026-12-09, from the disassembly; box, box_kr, box_ch 18/18).** Per corner (the end of each edge, the start point last): the centre (AA 19), then on the side the turn test of the fill band (`dout.x din.y <= dout.y din.x`: the `p - n` side gets the arc) does not round, either the miter (`0x1004e880`, `p5` 1) when state `+8` is set (`0x10057c50`: style byte 0 nonzero copies argument 10, else set unless argument 10 is 0 and the colour is opaque) or the two offsets (incoming, outgoing); then the round side's outgoing and incoming offsets and the round join `0x1004f040` between them: one triangle `(c, out, in)` when `|out - in|^2 <= tol^2`; else a cubic from `out` to `in` with tangents `-dout` and `din` (normalised with an x87 reciprocal rounded to f32), its control length `L = (s + t) / 2` solved from `(arc midpoint - chord midpoint) * 8/3` (`0x100b4300`), rejected (one triangle) outside `[0, 1.25 hw]` (`0x100b42fc`); `0x1004ebe0` splits it at t = 1/2 (de Casteljau, at most 16 levels) while the cubic midpoint `((p1 + p2) * 3 + p3 + p0) / 8` (3.0 `0x100b42f8`, 0.125 `0x100b37dc`) is more than `tol^2` (squared distance) from the chord midpoint, emitting each piece's end (AA 8, offsets 0) and the fan `(c, prev, end)`. Then the edge into the corner: `(P.m, N.c, P.c) (P.m, N.m, N.c) (P.c, N.p, P.p) (P.c, N.c, N.p)` with `m`/`p` the `p - n`/`p + n` handles of P (outgoing) and N (incoming); after the start corner, the closing edge with P the first corner (incoming) and N the start corner (outgoing). Vertices are not deduplicated or deferred: within a node `0x1004e4c0` only re-emits handles from an earlier node. One node per stroke (a move or line style change ends it).

Still not ported (`NotPorted`): nearly straight corners with the miter on and no curve neighbour (no intersection), open strokes. (Curves and the rest are ported below; `screen-path` is 79/79 and 369/369.) The list that follows is the original plan. Each miss is in one of:
the curve body (`0x10054d20` and `0x1004f040`: subdivision count and the
point placement), the centre-line join of `0x100516d0` (state `+0x14`
set) and the close `0x10056130`. Next: find where the curve is subdivided
(`0x10054d20`, `0x1004f040` or `0x100516d0`; not the fill flattener) and check it against the interior
point counts per curve in the `screen-call`/`screen-draw` pairs, then
port the corner and curve-body emission in `ffx_iggy_draw::screen`
(closed outlines first; every captured call is one closed outline).

**Curve edges (2026-12-09, from the disassembly; partly ported).** The
join `0x100516d0` emits the corner, then the edge into it: straight, the
four quads; a curve (record `+0x3c`), `0x10050b20` when state `+8` is set
(`0x1005432e`), else `0x10050160` (`0x10054368`). When state `+0x60` is
set (the first edge) the curve is stored at `+0x164` and emitted at the
close by `0x10054d20` (called from `0x10056619`, `0x10056a58`).
`0x10050b20` (ported as `screen::curve`, without the corner-region reuse)
recurses: the quadratic's midpoint `(c * 2 + p2 + p0) * 0.25`, error
squared against the chord midpoint; state `+0x14` set: split while it
exceeds state `+0x38`; clear: also when state `+0x64 > [0x100b4318]` and
`0x1004fee0` says so. A leaf whose end handles are still -1 emits its
midpoint: `p - n` (AA `+0x74`, slot 0xe), `p + n` (AA `+0x70`, slot 0x10),
centre (AA `+0x6c`, slot 0x12), normal of `mid - (p0 + c) * 0.5` through
`0x1004e750`; then the quads `(P.m, N.c, P.c) ...` from its start handles.
So a curve split to depth 3 gives 7 interior points at odd sixteenths.
Not ported: an offset point inside the next corner's region (planes at
state `+0x140..+0x160`, `+0x11c..+0x13c`, set up at `0x100541e8`) reuses
that corner's handle (`+0x150`/`+0x12c`) instead of a new vertex.

**Corners next to a curve** use `0x1004fd60` instead of `0x1004e880`
(`0x100519d4` for the `m` side, `0x10052e11` for the `p` side, flag 1 / 0).
Ported 2026-12-09, from the disassembly:
- One curve neighbour: `0x1004fe74`, always (not only as a retry),
  `0x1004e880(s_in, -din, s_out, dout)`. The nearness test is off in the
  screen path (state `+0x1c` is 0: vertices carry no offsets), so the port
  passes an infinite `p5`.
- Two curve neighbours: `0x1004eb60` per edge intersects the tangent line
  through the offset point at the corner (direction control - corner) with
  the tangent line through the offset point at the far end (direction far -
  control; state null, so no nearness test). That gives each offset
  quadratic's control point. `0x1004f800(out, A0, A1, A2, B0, B1, B2, depth)`
  then splits both quadratics at t = 1/2 and recurses into the box-overlap
  pairs (boxes grown by 0.1 = `0x100b430c`) in the order (right,right),
  (left,right), (right,left), (left,left); at depth 12 it returns the mean of
  the two end points (plus four tangent floats at `out + 8..0x14`, unused
  so far). Either step failing falls back to the one-curve call.
- The far-end offset point of the incoming edge is not recomputed: it is
  the previous corner's vertex on that side (the join ends with
  `edge +0x2c/+0x34 = (ebp-0x5c, ebp-0x4c)`, the corner's `m` / `p`
  vertex). Only the first corner, which has no previous join, uses the raw
  offset at the first point. The outgoing edge's far end is the raw offset at
  its end point.
- The close: the first edge's curve runs from corner 0 to corner 1 (start
  first), like every other edge. A corner turning on the `m` side emits its
  arc triangle fan in the opposite order (`from` and `to` swapped, tangents
  swapped).
Result at that commit: chocobo 70/79, box* 18/18, openingscreen 81/369 (see the next paragraph for the rest). Replay: `cargo run --release -p
ffx-iggydump --example sharness -- <out>/<movie>/stages.jsonl [shown]`.

**Final two ports (2026-12-09; chocobo 79/79, openingscreen 369/369, box* 18/18).**
- Duplicate points (`0x10054ac0`, run from `0x10057eb0` for every line and
  curve edge): an edge whose end equals the previous end (state `+0x50`,
  exact float compare, after the morph lerp) is dropped; a curve whose
  control equals its end or the previous end becomes a line (and is then
  dropped if the end repeats). The original never sees a zero-length edge.
  This was every "zero-length edge" miss (9 chocobo draws, 42 openingscreen).
- Corner regions (`0x100541e8` before a curve is emitted, `0x10054738` at
  the end of the join for the next curve; both cleared at `0x10054715`).
  They exist only with state `+8` set, a curve on that side, and the flag
  `0x1004e880` returns through its last argument clear. That flag is set
  when the meeting point is past an edge end: `(t > -1 && u >= 1) || (t <=
  -1 && u < 1)`; the two-curve hit of `0x1004f800` clears it. A region is
  two half-planes (both `a*x + b*y + c < 0`) and a handle, always the
  corner's miter vertex `M`; the side is the miter side (`!minus_arc` is the
  `p - n` handle). With `d1`, `d2` the directions the meeting point was built
  from (`-din`, `dout`; for two curves the end tangents `A2 - A1`, `B2 - B1`
  of the depth-12 pieces of `0x1004f800`, written at `out + 8..0x14`):
  - leaving curve (set at the end of the corner's join): plane A normal
    `(-d1.y, d1.x)` (miter on the `p - n` side) or `(d1.y, -d1.x)`, through
    `M`; plane B normal `din`, through `M`;
  - arriving curve (set before the curve is emitted): plane A normal
    `(d2.y, -d2.x)` or `(-d2.y, d2.x)`, through `M`; plane B normal `-dout`,
    through the corner point.
  In `0x10050b20` a leaf that emits its own midpoint tests the `p - n` offset
  point against the leaving-curve region, then the arriving one (only those
  on the `p - n` side, flag +0x154/+0x130 set), and the `p + n` point against
  the regions on the other side; inside both planes, the point takes the
  region's handle and no vertex is emitted (the centre always is). The first
  edge's arriving region is saved (`+0x164`) and restored at the close.
  Remaining lead: `0x1004fee0` with `0x100b4318` when state `+0x14` is clear
  (not needed by any capture so far).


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

## Per-movie tally, all 19 UI movies (2026-12-09)

`ffx-iggydump <out> 300` over the 19 movies the game opens (the 14 earlier
ones plus `escmenu`, `pausemenu`, `saveload_jp/_kr/_ch`, scripted in
`dump.rs` with the AS3 calls of pc-ui.md: `showEscMenu` and a few page
items, `showPause(true)`, `addSaveLoadItem` x2 + `showSaveLoad` + both
pop-ups). Every captured stage is N/N; a stage a movie never reaches is
blank. Counts are the 300-frame run (`screen-path` grows with frames).

| Movie | stroke | triangulate | from-swf | buffer | morph-built | inline | screen-path | runtime-rect |
|---|---|---|---|---|---|---|---|---|
| box, box_kr, box_ch | 46 | 46 | 46 | 46 | | | 580 | |
| speed_2, speed_4, invincible, enemy_0, enemy_1, autobattle, autobattle_disable, freecamera, time_stop | | 1 | 1 | 1 | | | | |
| chocobo | 133 | 133 | 46 | 46 | 79 | 158 | 79 | |
| openingscreen | 179 | 179 | 48 | 48 | 123 | 246 | 123 | |
| escmenu | 8 | 34 | 34 | 34 | | | 264 | 1 |
| pausemenu | 1 | 2 | 2 | 2 | | | | |
| saveload_jp | 13 | 54 | 54 | 54 | | | 1200 | 9 |
| saveload_kr, saveload_ch | 13 | 23 | 23 | 23 | | | 1200 | 9 |

Before this pass the five menu movies were not run at all. Their first run
showed `from-swf` misses (escmenu 33/34, saveload 45/54, 14/23, 14/23):
`buildFills` was handed a plain rectangle (`M 0 0, L 156 0, L 156 156, ...`,
both fills 2) that is in no `DefineShape`: Iggy builds it at run time for a
bitmap-filled box (the SWF's nearest shape is a 54x54 or 44x54 bitmap
rectangle with other extents). The port tessellates the captured records
as they are (`runtime-rect`; the end-to-end `buffer` compare against the
original's own vertex buffer still passes byte for byte). What is not
verified for these is how Iggy derives the extents (156, 200, 10) from the
placed object, which is its scale/placement code, not the drawing code.

The `openingscreen` counts differ from the 900-frame run quoted above (the
logos change over time); the frame count is why, not a regression.

### Not captured / not compared (what the menus use)

The GDraw table stub records every call Iggy makes, so each path below is
captured as a call log (`frameNNN.jsonl`) but has no port to compare with:

- `FilterQuad` (blur, glow, drop shadow, color matrix filters): 464 per
  box run, 559 chocobo, 1836 escmenu, 7440 saveload_jp (120-frame runs; at 300 frames, counted with the filter stage: box 1160, escmenu 3442, saveload_jp 18600, the same per-frame rate: 7440 / 120 = 18600 / 300 = 62 a frame). The quad rects and
  render state are logged; the filter pass geometry is not ported.
  How Iggy drives it (from the disassembly; the port is not done):
  - The display-list interpreter in the big draw function (`0x10019353`,
    opcode byte at node `+0`, jump table `0x10019b40`, seven entries) turns
    a node into one GDraw render-state struct (built on the stack by
    `0x1007e100`, 0x80+ bytes) and calls `0x1003cd90`. Op 0 = bitmap quad
    (`0x1007e9d0`), ops 1 and 3 = `0x1007eb20`, ops 2 and 6 = `0x1007ee30`,
    op 4 = plain quad, op 5 = color matrix inline (`0x10019726`: state byte
    `+0xc` = 4, `+0xe` = 1, 20 floats copied from the node's matrix).
  - State bytes: `+0xc` = 4 marks a filter pass; `+0xe` is the filter kind:
    1 color matrix, 2 two-color (`0x1007ee30`: two premultiplied RGBA
    colors at `+0x88`/`+0xa8`... , strength `+0xa0`), 3 single-color shadow
    or glow (`0x1007eb20`: color premultiplied by its alpha, alpha at
    `+0x94`, offset `dx = dist * cos(angle) * player[0x19e4]` and
    `dy = dist * sin(angle) * player[0x19e8]` at `+0x98`/`+0x9c`, strength
    `+0xa0`). `+0xf` packs the flags (inner, knockout, hide-object, ...) with
    `add al, al` shifts. `+0x1c`, `+0x20` hold the source render targets.
  - `0x1003cd90(player, state, float rect[4])` floors and ceils the rect
    and calls slot 7. `0x1007e9d0` first runs the blur passes
    (`0x1007e8c0`, scaled by `player[0x19e4]`, `player[0x19e8]`) and returns
    the blurred target; the shadow function offsets the output rect by
    (dx, dy) in all four floats, then frees the intermediate targets
    (`0x1003cfa0`). The rect growth rule is therefore blur size (from
    `0x1007e9d0`) plus the offset; the exact growth and the pad
    (`0x100735e0`, `0x10073710`) are not read yet.
  - Per filtered object (box, 4 quads a frame, each state 290 times in 300
    frames): `TextureDrawBufferBegin`, draws, `TextureDrawBufferEnd`,
    FilterQuad(s), `FreeTexture`.
  Rect stages (`filterhook.rs`: call-site redirects of `0x1003cd90`, its
  tail-jump forwarder `0x1003cea0` and the growth function `0x1007e8c0`;
  port `ffx_iggy_draw::filter::quad_rect`, `grow_rect`): `filter-rect` compares
  the floor/ceil integers handed to slot 7 with the port's (box 1160/1160,
  escmenu 3689/3689, saveload_jp 18600/18600: every FilterQuad call);
  `filter-grow` compares the four output floats of `0x1007e8c0` bit for bit
  (box 890/890, escmenu 34733/34733, saveload_jp 15600/15600). The growth
  rule: each side grows by `ceil((((b - 1) * scale + 1) - 1) * 0.5) * passes`
  (`b` the blur size in SWF pixels, `scale` = player `+0x19e4`/`+0x19e8`).
  Kind 1 (`mode 4`, `+0xe` = 1, 600 calls in saveload_jp) is not a color matrix:
  no movie here has a ColorMatrix filter, `+0xf` is 0 and the 14 words at `+0x88`
  read `1,0,0,0,0,0.85,0,0,0,0,0.1,0,0,0`; its source is not captured, so it is
  tallied only. Call counts above (62 a frame in saveload_jp) are the same rate
  as the 120-frame doc numbers (7440 = 62 x 120, 18600 = 62 x 300).
  Filter stage (`filter_stage` in `ffx-iggydump`, port `ffx_iggy_draw::filter`),
  300 frames, tally per state class (mode `+0xc`, kind `+0xe`) and `filter-color`
  (kind 2/3 passes: both premultiplied colors recovered from the logged floats
  and rebuilt by `premultiply` bit for bit, flags byte under 16):
  box 290 each of mode5/kind0, mode4/kind0, mode4/kind3 (color 290/290), mode1/kind0;
  escmenu 1900 mode5, 514 each mode4/kind0, mode4/kind3 (color 514/514), mode1;
  saveload_jp 4800 mode5, 4800 mode1, 4200 mode4/kind0, 4200 mode4/kind3
  (color 4200/4200), 600 mode4/kind1 (color matrix, matrix floats not yet compared).
  PlaceObject3 filter lists (`ffx-iggydump filters <movie>`): box Glow 1; escmenu
  DropShadow 12, Glow 29; saveload_jp DropShadow 10, Glow 7; pausemenu none;
  chocobo Blur 5 (no state seen at 300 frames of its idle script). Not ported: the
  rect growth and the blur-size/pass inputs (only the colors, offset formula and
  flag packing are); the 7440 above is the 120-frame run (this
  run sees 4200 + 4800 + 4800 + 600 + 4200 calls over the classes).
- Draw arguments of buffered draws (`DrawIndexedTriangles` with a vertex
  buffer: `prim`, voff/ioff, state words): the buffer contents are compared
  (`buffer`), the per-draw selection of ranges and render state is not.
- Text and glyphs: glyph bitmaps arrive through `MakeTexture` (font cache
  textures, 13 to 94 per movie) and are drawn as bitmap-filled quads; the
  glyph-to-texture rasterizer and the text layout are not hooked.
- Gradient fills and blend modes only matter through render-state words in
  the same call log; no movie here is checked for them separately.
- Anything the scripts do not reach: `escmenu` pages other than the
  first-shown ones, and the save/load pop-up animation beyond 300 frames.

## Text glyph placement (2026-12-10)

Iggy draws glyphs through `swf_glyph_draw_1007db90` (cdecl: player, font,
size, glyph index, x, y, transform, a8). It picks a cached bitmap glyph
(font cache) when one is there, else the outline path
`swf_glyph_drawOutline_1007d640`, which builds the glyph drawable
through the same `makeVertexBuffer` as shapes (so the glyph geometry is
the `from-swf` stage: DefineFont3 outlines in em, `p5` 32). Three call
sites: `0x100741db` (run loop `0x100740d0`: nodes of `u16 size`, `s16 pen`,
`s16 y` in twips, then `(glyph, advance)` pairs, `pen += advance`, x and y
times 0.05), `0x10078bbb` and `0x10079c3a` (dynamic text fields; the
latter draws box*'s tips). box* use only `0x10079c3a`.

Layout, as seen at that call (`ffx-iggydump` stage `text`, hook
`crates/ffx-iggydump/src/text.rs`, port `ffx_iggy_draw::text`):
`size` is the HTML font size (32), `y = ascent * size / 20480` for every
glyph of the run (DefineFont3 layout ascent 24420: 38.15625), and
`x[k+1] = x[k] + advance[k] * size / 20480` with the font's advance
table (14380 -> 22.46875); glyph indices are font glyph indices, the
space is a glyph with its own advance. The first x of the run (1.0 in
box*) is taken from the capture: its source (field bounds -2 px, the
2 px gutter, +1?) is not read. Kerning (`kerning=1` in the HTML) has an
empty table in box*, so it is untested; so are alignment, wrapping and
letter spacing.

Tally (10 frames): box, box_kr, box_ch `text-y 72/72`, `text-x 63/63`.
Menu movies reach no text-field glyph call in their scripts.
Not read: the run's starting x, the code-to-glyph lookup, line breaking,
the font cache (bitmap glyph) branch of `0x1007db90`.

### Fill-style setup (render-state words), first pass, unverified

`iggy_setup_fill_style` is `0x10093070` (swf_draw_filltype.c line 0x171;
profiler zone of that name): `0x1007e100` zeroes a 0x30-byte state head from
the player's stack entry (`+0x1a14 + 0x1c * +0x1d04`), then by the fill
record's type byte (records are 0x40 bytes): `0` solid (`0x1007e1c0`, bytes
times `0.003921569` at `+0x30..`; `+0x0c` blend 1 unless alpha is 255 and,
when morphing, the end alpha too); `0x10`, `0x12`, `0x13` gradients (ramp
texture from `0x10045ad0` into record `+4`, wrap from `*(record+0x38)`:
0 pad, 1 reflect, 2 repeat map to state `+0x0a` 0, 2, 1; blend 1; kind 1, 3,
4; focal `f = record[0x38][4] * -0.999`, `+0x70 = f`, `+0x78 = 1 / (1 - f*f)`,
`+0x74 = f * +0x78`); `0x40..0x43` bitmaps (`0x100929d0`, wrap from the type,
texture via `0x10045c20`). The gradient texgen (`0x100926e0`) inverts the
matrix (start, or end blended `(end - start) * ratio + start`), then writes
`+0x50..+0x6c` scaled by 2^-14 (radial, focal) or, for linear, only the first
row by 2^-15 with `+0.5` on `+0x5c`. A colour transform (argument 5, `+2`
set) multiplies `+0x30..` and clamps (alpha to `[0, 1]`).
`crates/ffx-iggy-draw/src/gradient.rs` holds the solid and gradient part as
pure Rust; the dump stage `fillstyle` (`crates/ffx-iggydump/src/fillstyle.rs`)
wraps the three call sites of `0x10093070` with a naked trampoline (the
function reads the caller's ESI/EDI, so a plain Rust forwarder crashes it on
bitmap fills), runs the port on the 0x40-byte record, the ratio and the
colour transform, and compares texgen on, kind, wrap, blend, the add pointer
(`+0x18`), the colour (`+0x30..`), the texgen planes (`+0x50..+0x6c`) and,
for focal, `+0x70..`. Solid fills leave `+0x50..` untouched garbage, so only
the first nine words are compared there. Two details found by the compare:
the matrix terms use `xorps` negation and the NaN sign of a singular
gradient matrix (`0xffc00000` versus `0x7fc00000`) shows in the words, so the
port flips the sign bit by hand and keeps LLVM from folding `-(x*y) - z`.
Result (this run, 60 frames, openingscreen 10), `fillstyle-solid` /
`fillstyle-gradient`: box, box_kr, box_ch 2368/2368 and 116/116; chocobo
845/845 and 1701/1701; escmenu 244/244 and 3/3; pausemenu 59/59 and none;
saveload_jp, _kr, _ch 1740/1740 and 300/300. The nine HUD movies and
openingscreen reach no fill-style call in the frames run. Not covered: bitmap
fills (`0x40..0x43`, texture lookup `0x10045c20`), the ramp texture bytes
(`0x10045ad0`), and the culling branch (`+0x1d0c`, unset everywhere).

Blend byte: the buffered draw loop in `0x1007c650` sets `+0x0c` to
`(local_110 != 0) * 2 + 1` after the fill setup, where `local_110` is 1 when
the AA-by-rendertarget path runs (`iggy_AA_using_rendertarget`: AA level
above 9, `+0x19cc` set, `+0x1d09` clear, more than one fill with an AA band);
that is the blend 3 (additive) seen on chocobo and openingscreen. Draw id
(`+0x00`) is the player stack entry's counter (`+0x1a14 + 0x1c * +0x1d04`),
incremented per fill record and reset to 1 after `GDraw` slot `0x18`
(`ClearID`) when it reaches `+0x19b4`; flags become `3` (depth test and write)
when the record is neither a mask (`record+6`) nor argument 13, else `4`
is the loop's mask selector and the id stays 0; bit 4 is OR-ed after each
draw. Read from the decompile only, no compare stage yet.

Runtime rectangle: not derived. Lead only: `iggy_draw_char` (`0x1007d640`)
builds the shape descriptor for a font glyph (`FUN_1003e060` fills a local
descriptor, then `0x10028c20` is called with it); the 156/200/10 rectangles
are probably glyph or bitmap-cache extents from there, not placed-object
scale. Next step: hook `0x10028c20`'s second argument and dump the descriptor
next to the captured records.
