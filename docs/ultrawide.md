# Ultrawide (Hor+) option

The `ultrawide` fix (off by default, `mods/ffx-rust.fixes/settings.default.toml`, restart needed)
gives windows wider than 16:9 (21:9, 32:9) a wider 3D view instead of black bars. With it off,
the ported functions run the original code path and 16:9 output does not change; the harness and
replays run with no fixes, so the oracle tests see the original.

## What the original does

`PhyreScene_setResolutionScale` sizes the post-process targets from the window but clamps a wider
window to 16:9; the final copy then pillarboxes it (`setNon16By9Viewport`). The UI camera is
orthographic, half height 540, aspect 16/9, centered at the origin.

## What the option changes (all in `ffx_bridge::wide`)

| Piece | Change |
| --- | --- |
| `scene_set_resolution_scale` | The target keeps the window's width, no clamp |
| `scene_set_camera_aspect_ratio` | The 3D camera aspect is the window's, except in boxed frames |
| `embedded_ortho_tail` / `h3e_render::wide_frame` | The UI camera aspect is the window's: the UI keeps its 16:9 pixel scale and stays centered |
| `post_set_non_16_by_9_viewport` | Not boxed: full window viewport. Boxed: centered 16:9 viewport. The Iggy rectangle is always the centered 16:9 |
| `minimap_viewport_x` | Adds the left bar width when the frame is not boxed |
| `loading_screen_render` | Marks the frame boxed |

Boxed frames (drawn 16:9, centered): sphere grid, FMVs, 2D-background rooms (`IS_3D == 0`) and
loading screens. In a boxed frame both cameras keep aspect 16/9.

## Limits

Unverified by eye on titles and effects that assume a 16:9 target; the game's own frustum culling
may show pop-in at the far edges of a very wide view.

**Known bug: the minimap is empty.** Hidden runs at 2560x1080 (save loaded at Besaid, Vulkan,
2026-12-03): with the option off the picture is 1920 wide with 320-pixel bars; with it on there
are no bars, the 3D view is wider and the minimap's frame sits where it does at 16:9, but the
map inside it is not drawn (a thin vertical line shows to its right). The two orthographic
cameras widened in `set_ui_aspect` are the shadow camera (`scene+0xa84`) and the camera at
`+0x4fc`; leaving them at 16/9 does not bring the map back and stretches the minimap frame
horizontally (it is drawn through `+0x4fc`), so the cause is elsewhere, most likely the minimap's
viewport or scissor with the `pillar_width` shift.
