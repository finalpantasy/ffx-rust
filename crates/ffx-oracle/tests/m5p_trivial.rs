//! The constant returners the vtables point at (`ReturnMinus1_*`,
//! `ReturnZeroStd_*`: stdcall, the oracle checks the `ret n` pops what the
//! port's shim declares) and the nine-language `dvd_cd_*` layout getters,
//! each against its original on the image. Junk stack words around the
//! call. Needs `FFX_GAME_DIR`.

use std::path::PathBuf;

use ffx_oracle::{Conv, Oracle};
use ffx_system::cd::DVD_CD_LAYOUT;

fn oracle() -> Option<Oracle> {
    let Some(dir) = std::env::var_os("FFX_GAME_DIR").map(PathBuf::from) else {
        eprintln!("FFX_GAME_DIR is not set; skipping");
        return None;
    };
    Some(Oracle::load(dir.join("FFX.exe")).unwrap())
}

fn minus1(addr: u32) {
    let Some(mut o) = oracle() else { return };
    let t = o.rebase(addr);
    for junk in [0, 1, 0xdead_beef, u32::MAX] {
        let r = o.call(t, Conv::Stdcall, &[junk, !junk, junk ^ 0x55]).unwrap();
        assert_eq!(r.eax, 0xffff_ffff, "{addr:#x}");
    }
}

fn zero(addr: u32) {
    let Some(mut o) = oracle() else { return };
    let t = o.rebase(addr);
    for junk in [0, 1, 0xdead_beef, u32::MAX] {
        assert_eq!(o.call(t, Conv::Stdcall, &[junk]).unwrap().eax, 0, "{addr:#x}");
    }
}

fn dvd(addr: u32, slot: usize) {
    let Some(mut o) = oracle() else { return };
    let t = o.rebase(addr);
    let r = o.call(t, Conv::Cdecl, &[]).unwrap();
    assert_eq!(r.eax, DVD_CD_LAYOUT[slot], "{addr:#x}");
}

macro_rules! tests {
    ($f:ident: $($n:ident = $a:expr),* $(,)?) => {$(
        #[test]
        fn $n() { $f($a); }
    )*};
}

tests!(minus1:
    m5p_returnminus1_0061a110 = 0x0061_a110, m5p_returnminus1_006765d0 = 0x0067_65d0,
    m5p_returnminus1_00677080 = 0x0067_7080, m5p_returnminus1_00677c30 = 0x0067_7c30,
    m5p_returnminus1_00678b50 = 0x0067_8b50, m5p_returnminus1_00a42490 = 0x00a4_2490);
tests!(zero:
    m5p_returnzerostd_006765c0 = 0x0067_65c0, m5p_returnzerostd_00677060 = 0x0067_7060,
    m5p_returnzerostd_00677c20 = 0x0067_7c20, m5p_returnzerostd_00678b40 = 0x0067_8b40,
    m5p_returnzerostd_00a42360 = 0x00a4_2360);

macro_rules! dvd_tests {
    ($($n:ident = $a:expr, $s:expr);* $(;)?) => {$(
        #[test]
        fn $n() { dvd($a, $s); }
    )*};
}

dvd_tests! {
    m5p_dvd_cd_fat_sector = 0x0076_d740, 1; m5p_dvd_cd_fat_size = 0x0076_d7c0, 2;
    m5p_dvd_cd_fid_sector = 0x0076_d840, 3; m5p_dvd_cd_fid_size = 0x0076_d8c0, 4;
    m5p_dvd_cd_id_sector = 0x0076_d940, 5; m5p_dvd_cd_id_size = 0x0076_d9c0, 6;
    m5p_dvd_cd_unk7 = 0x0076_da40, 7; m5p_dvd_cd_unk8 = 0x0076_dac0, 8;
}
