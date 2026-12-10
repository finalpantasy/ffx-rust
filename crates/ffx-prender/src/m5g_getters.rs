//! M5 render batch 0x006b62f0..0x006b6370: the debug tweak utilities'
//! singleton getters, each `mov eax, [g]; ret` (6 bytes). The objects
//! themselves are made by the `*_CreateInstance` functions at 0x006b5cb0
//! and after; the getters only read the global.

/// The originals, over game memory.
pub mod bridge {
    use ffx_bridge::{Global, Mem};

    /// `DebugTweakUtil_GetInstance` (0x006b62f0) reads this.
    pub const DEBUG_TWEAK: Global<u32> = Global::new(0x00cc_cad0);
    /// `DebugTextPanel_GetInstance` (0x006b6300).
    pub const DEBUG_TEXT_PANEL: Global<u32> = Global::new(0x00cc_cae0);
    /// `DebugTextTweakUtil_GetInstance` (0x006b6310).
    pub const DEBUG_TEXT_TWEAK: Global<u32> = Global::new(0x00cc_cad8);
    /// `TweakUtil_GetInstance_006b6320`.
    pub const TWEAK_6320: Global<u32> = Global::new(0x00cc_cadc);
    /// `CharacterSwitchTweakUtil_GetInstance` (0x006b6330).
    pub const CHARACTER_SWITCH: Global<u32> = Global::new(0x00cc_cac4);
    /// `CharacterTextureAnimationTweakUtil_GetInstance` (0x006b6340).
    pub const CHARACTER_TEXANIM: Global<u32> = Global::new(0x00cc_cad4);
    /// `TweakUtil_GetInstance_006b6350`.
    pub const TWEAK_6350: Global<u32> = Global::new(0x00cc_cae4);
    /// `TweakUtil_GetInstance_006b6360`.
    pub const TWEAK_6360: Global<u32> = Global::new(0x00cc_cac8);
    /// `ViewerManager_GetInstance` (0x006b6370).
    pub const VIEWER_MANAGER: Global<u32> = Global::new(0x00cc_cac0);

    /// A singleton getter: the global's value.
    pub fn instance(m: &impl Mem, g: Global<u32>) -> u32 {
        g.get(m)
    }
}
