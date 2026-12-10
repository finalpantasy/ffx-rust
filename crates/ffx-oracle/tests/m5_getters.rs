//! `ffx_prender::m5g_getters` against the original: the nine singleton
//! getters (0x006b62f0..0x006b6370, `mov eax, [g]; ret`). Each global is
//! set to a distinct value in both oracles; results and every byte
//! written must agree. Needs `FFX_GAME_DIR`.

use ffx_bridge::Mem;
use ffx_oracle::{Conv, Oracle};
use ffx_prender::m5g_getters::bridge as g;

#[test]
fn singleton_getters_match_the_original() {
    let Some(dir) = std::env::var_os("FFX_GAME_DIR") else {
        eprintln!("FFX_GAME_DIR is not set; skipping");
        return;
    };
    let exe = std::path::PathBuf::from(dir).join("FFX.exe");
    let cases = [
        (0x006b_62f0, g::DEBUG_TWEAK),
        (0x006b_6300, g::DEBUG_TEXT_PANEL),
        (0x006b_6310, g::DEBUG_TEXT_TWEAK),
        (0x006b_6320, g::TWEAK_6320),
        (0x006b_6330, g::CHARACTER_SWITCH),
        (0x006b_6340, g::CHARACTER_TEXANIM),
        (0x006b_6350, g::TWEAK_6350),
        (0x006b_6360, g::TWEAK_6360),
        (0x006b_6370, g::VIEWER_MANAGER),
    ];
    for value_base in [0u32, 0x1234_5678, u32::MAX] {
        let mut a = Oracle::load(&exe).unwrap();
        let mut b = Oracle::load(&exe).unwrap();
        for (i, &(_, glob)) in cases.iter().enumerate() {
            let v = value_base.wrapping_add(i as u32 * 0x1111_1111);
            glob.set(&mut a, v);
            glob.set(&mut b, v);
        }
        for &(addr, glob) in &cases {
            let ra = a.call(addr, Conv::Cdecl, &[]).unwrap().eax;
            let rb = g::instance(&b, glob);
            assert_eq!(ra, rb, "{addr:#x} with base {value_base:#x}");
        }
        let d = a.diff(&mut b).unwrap();
        assert!(d.is_empty(), "bytes differ: {d:?}");
    }
}
