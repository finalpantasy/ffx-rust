# Graphics options: resolution scale, aspect, anti-aliasing

Findings from `FFX.exe` (addresses are its virtual addresses) and the design of the opt-in
options in `mods/ffx-rust.improvements/` (`docs/improvements.md`, rows D3, D5, G1, G2).
With every option unset the ports take the original's path and the output does not change.

## What the original does

### Window, back buffer, swap chain

- The window description is `PApplication +0x26c` (width), `+0x270` (height) from the
  `Resolution` setting; samples `+0x284` (the `MSAA` setting, `-msaa=` on the command line:
  `Phyre_PFramework_PApplication_parseCommandLine` `0x0062adc0`, `FUN_0062b150` `0x0062b150`);
  vsync `+0x288`. `g_WindowDisplayInfo` `0x00cca310` holds the sample count at `+4` (1).
- `PRendererD3D11_initWindow_00595750` reads `GetClientRect`;
  `PRendererD3D11_createDeviceAndSwapChain_00595800` makes the device and one `R8G8B8A8_UNORM`,
  `DISCARD`, always windowed swap chain of the client size (`docs/formats/platform.md`, "The swap
  chain"). On feature level 10.0, MSAA and HDAO together force MSAA 0. A window resize goes
  through `PRendererD3D11_resizeBuffers_00599210`.
- The game renders the scene into its own targets, not the back buffer. Those sizes live in the
  scene object: `+0x10dd0` (width) and `+0x10dd4` (height). Readers (`xref32`): `PhyreScene_bootInit`
  `0x00657a50` (four targets), `PhyreScene_initPostProcess_006656e0`, `PhyreScene_resize`
  `0x0066c580` (six targets), `PhyreScene_resizePostTarget_0066c670`, `graphicFontGetEdgeRatio`
  `0x00640d70`. One writer sets them: `PhyreScene_setResolutionScale_00652910` (called first by
  `initPostProcess`): window size, then if `w/h > 16/9` the width becomes `h / divisor *
  g_Vu0FixedScale` (pillarbox), else the height `w * factor * divisor` (letterbox).
  Ported: `ffx_prender::glue9::bridge::scene_set_resolution_scale`.

### Where 16:9 is assumed

| Where | What |
| --- | --- |
| `setResolutionScale_00652910` | the clamp above: targets are never wider than 16:9 |
| `setNon16By9Viewport` (final copy) | pillarboxes the 16:9 target in a wider window |
| UI camera | orthographic, half height 540, aspect 16/9, centered at the origin |
| 3D camera aspect | set from the same 16:9 target |

The `ultrawide` fix (`docs/ultrawide.md`) already widens the 3D camera and targets and keeps the
UI 16:9 and centered, for windows wider than 16:9 (option (b) of this work: it exists, off by
default). Its open bug is the empty minimap.

### Anti-aliasing

`GameSetting.ini` keys `MSAA` (0/2/4/8: the game's menu offers 0/2/8), `PostAA` (`PAA_FXAA` = 1,
`PAA_SMAA4` = 5) and `UnSharpMask` (`docs/formats/platform.md` row 14; `docs/harness.md`
"settings-*" replays). `MSAA` reaches the device through `app+0x284`; `PTexture2DD3D11_CreateDeviceTexture`
`0x0058fc20` takes the sample count of a texture (the string "PTexture MSAA" at `0x00b33aac`);
`PRenderTargetBase_Bind` `0x004c7b70` reads `m_msaaType`; `PRenderTargetConfig_checkRenderTargetConfigSameMSAA`
`0x005b6070` rejects a colour and depth target pair whose types differ; `PRendererD3D11_resolveTargets_00593010`
resolves. FXAA and SMAA are post passes (`StaticInit_PFXAA_00af30f0`, `RenderFXAA` `0x00af47d0`).
The `settings-msaa`, `settings-fxaa` and `settings-smaa` replays read the values back and
compare at 0 pixels.

## Option (a): internal resolution scale (done)

- Setting: `improve.render_scale` (percent, 25..400, default 100 = off, restart) in
  `mods/ffx-rust.improvements/settings.default.toml`; variable `FFX_RENDER_SCALE` wins in every run
  (the harness and replays read the player's file never).
- Loader: `ffx_host::gfx_options::load` (once at start) sets `ffx_bridge::render_scale`.
- Change: `scene_set_resolution_scale` runs the original body, then, only when the scale is not
  100, multiplies both `+0x10dd0` and `+0x10dd4` by the percentage (rounded down to even, at
  least 2). Every scene and post-process target is created from these two fields, so the scene
  renders at N% and the final copy to the back buffer samples it at the window size.
- Risk: code that sizes things from the window instead of the scene fields (scissors, the Iggy
  UI rectangle, `graphicFontGetEdgeRatio` reads the field, so text edge width follows) shows at
  scale != 100 only. A scale below 100 trades quality for speed.

## Option (b): ultrawide

Exists (`ultrawide`). To do, in order: the minimap viewport (`docs/ultrawide.md`), then HUD edge
anchoring (`improve.hud_anchor`, D3).

## Option (c): MSAA sample count: plan, not landed

The game already has MSAA in its own settings; the option here would force a count the menu does
not offer (4 on a 2/8 menu) or above 8, and is the only part with real risk, so it is not landed.
Plan:

1. Override `app+0x284` after `PhyreScene_ApplySettings` and before
   `PRendererD3D11_createDeviceAndSwapChain_00595800` (`0x00595800`), as `-msaa=` does in
   `parseCommandLine` (`0x0062b033`..`0x0062b057`).
2. Every colour and depth target created by `PTexture2DD3D11_CreateDeviceTexture` (`0x0058fc20`)
   must carry the same count, or `checkRenderTargetConfigSameMSAA` (`0x005b6070`) rejects the
   config; `resolveTargets_00593010` resolves.
3. Check the host's D3D11 layer (`crates/ffx-host/src/d3d11.rs`, wgpu back end) supports the
   count (`CheckMultisampleQualityLevels`), and the HDAO/MSAA combination (device probe, above).
4. Proof: `settings-msaa` replay with the setting at the game's own value stays at 0 pixels;
   a new replay with the forced count is the reference for the changed picture.

## Anti-aliasing switch (G2): plan

The enhanced renderer's TAA, FXAA and FSR 3 need a launcher switch (`improve.aa_mode`); nothing
here changes the original passes.

## Anisotropy (G3): plan

Force 8x or 16x on the wgpu samplers (`improve.anisotropy`): the sampler creation in
`crates/ffx-host/src/gfx/wgpu`; the D3D11 back end takes `D3D11_FILTER_ANISOTROPIC` with
`MaxAnisotropy` in `CreateSamplerState`. Not started.

## Checks

Unit tests: `ffx_bridge render_scale` (100 returns the input unchanged; even rounding) and
`ffx_host gfx_options` (default off, file only in a player's run, variable wins, bad values warn).
Replay and screenshots: see the report.
