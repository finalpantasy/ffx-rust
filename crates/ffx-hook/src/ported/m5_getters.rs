//! `ffx_prender::m5g_getters`: the debug tweak utilities' singleton
//! getters (0x006b62f0..0x006b6370, `mov eax, [g]; ret`). Main thread;
//! the shims keep no state.

use super::{mem, ported};
use ffx_prender::m5g_getters::bridge as g;

ported! {
    /// `DebugTweakUtil_GetInstance()`.
    DebugTweakUtil_GetInstance @ 0x006b_62f0 => extern "C" fn debug_tweak_util_get_instance() -> u32 {
        g::instance(&mem(), g::DEBUG_TWEAK)
    }
    /// `DebugTextPanel_GetInstance()`.
    DebugTextPanel_GetInstance @ 0x006b_6300 => extern "C" fn debug_text_panel_get_instance() -> u32 {
        g::instance(&mem(), g::DEBUG_TEXT_PANEL)
    }
    /// `DebugTextTweakUtil_GetInstance()`.
    DebugTextTweakUtil_GetInstance @ 0x006b_6310 => extern "C" fn debug_text_tweak_util_get_instance() -> u32 {
        g::instance(&mem(), g::DEBUG_TEXT_TWEAK)
    }
    /// `TweakUtil_GetInstance_006b6320()`.
    TweakUtil_GetInstance_006b6320 @ 0x006b_6320 => extern "C" fn tweak_util_get_instance_6320() -> u32 {
        g::instance(&mem(), g::TWEAK_6320)
    }
    /// `CharacterSwitchTweakUtil_GetInstance()`.
    CharacterSwitchTweakUtil_GetInstance @ 0x006b_6330 => extern "C" fn character_switch_tweak_util_get_instance() -> u32 {
        g::instance(&mem(), g::CHARACTER_SWITCH)
    }
    /// `CharacterTextureAnimationTweakUtil_GetInstance()`.
    CharacterTextureAnimationTweakUtil_GetInstance @ 0x006b_6340 => extern "C" fn character_texanim_tweak_util_get_instance() -> u32 {
        g::instance(&mem(), g::CHARACTER_TEXANIM)
    }
    /// `TweakUtil_GetInstance_006b6350()`.
    TweakUtil_GetInstance_006b6350 @ 0x006b_6350 => extern "C" fn tweak_util_get_instance_6350() -> u32 {
        g::instance(&mem(), g::TWEAK_6350)
    }
    /// `TweakUtil_GetInstance_006b6360()`.
    TweakUtil_GetInstance_006b6360 @ 0x006b_6360 => extern "C" fn tweak_util_get_instance_6360() -> u32 {
        g::instance(&mem(), g::TWEAK_6360)
    }
    /// `ViewerManager_GetInstance()`.
    ViewerManager_GetInstance @ 0x006b_6370 => extern "C" fn viewer_manager_get_instance() -> u32 {
        g::instance(&mem(), g::VIEWER_MANAGER)
    }
}
