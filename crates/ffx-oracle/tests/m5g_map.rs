//! Parity tests (`m5g_*`) for map-module ports that no other test calls on
//! their own: the `rc*New` allocators (`rcbgFPm097New`, `rcbgFPm173New`,
//! `rcbgFPm565New`, `rcfxDampNew`, `rcfxGravityNew`), `rcbgGuideInit`,
//! `rcbgSceneAddObject`, `rcbgTrxDraw_0092d470` and the two float-global
//! getters (`rcefGetFloat25d5ea4`, `TOGetFloat133f790`). The original
//! machine code and the port run on two oracles of `FFX_SNAPSHOT`; the
//! results and every written byte must agree. Needs `FFX_GAME_DIR` and
//! `FFX_SNAPSHOT`.

#![allow(clippy::cast_possible_truncation)]

use std::path::PathBuf;

use ffx_bridge::Mem;
use ffx_field::{guide, model, scene};
use ffx_oracle::{Conv, Oracle, Pages};
use ffx_vfx::slots;

struct Rng(u32);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
}

fn pair() -> Option<(Oracle, Oracle)> {
    let (Some(dir), Some(snap)) = (
        std::env::var_os("FFX_GAME_DIR"),
        std::env::var_os("FFX_SNAPSHOT"),
    ) else {
        eprintln!("FFX_GAME_DIR or FFX_SNAPSHOT is not set; skipping");
        return None;
    };
    let exe = PathBuf::from(dir).join("FFX.exe");
    let pages = Pages::read(PathBuf::from(snap)).unwrap();
    Some((
        Oracle::from_snapshot(&exe, &pages).unwrap(),
        Oracle::from_snapshot(&exe, &pages).unwrap(),
    ))
}

fn orig(a: &mut Oracle, f: u32, args: &[u32]) -> u32 {
    let r = a
        .call(a.rebase(f), Conv::Cdecl, args)
        .unwrap_or_else(|e| panic!("{f:#x}{args:x?}: {e}"));
    assert!(r.st0_raw.is_none(), "{f:#x}: float result");
    r.eax
}

fn orig_float(a: &mut Oracle, f: u32) -> u32 {
    let r = a.call(a.rebase(f), Conv::Cdecl, &[]).unwrap();
    (r.st0.expect("float result") as f32).to_bits()
}

fn no_diff(a: &mut Oracle, b: &mut Oracle, what: &str) {
    let stack = a.stack_range();
    let d: Vec<_> = a
        .diff(b)
        .unwrap()
        .into_iter()
        .filter(|&(at, _, _)| {
            let w = at & !3;
            !(stack.contains(&Mem::read::<u32>(a, w)) && stack.contains(&Mem::read::<u32>(b, w)))
        })
        .collect();
    assert_eq!(d, [], "{what}: memory");
    a.clear_dirty();
    b.clear_dirty();
}

fn call(m: &mut Oracle, f: u32, a: &[u32]) -> u32 {
    m.call(f, Conv::Cdecl, a).unwrap().eax
}

fn news(what: &str, f: u32, port: fn(&mut Oracle) -> u32) {
    let Some((mut a, mut b)) = pair() else { return };
    for _ in 0..3 {
        let ra = orig(&mut a, f, &[]);
        let rb = port(&mut b);
        assert_eq!(ra, rb, "{what}: result");
        assert_ne!(ra, 0, "{what}: allocated");
        no_diff(&mut a, &mut b, what);
    }
}

#[test]
fn fpm097_new() {
    news("rcbgFPm097New", 0x0092_25a0, |m| model::bridge::rcbg_fpm097_new(m, &mut call));
}
#[test]
fn fpm173_new() {
    news("rcbgFPm173New", 0x0092_2bb0, |m| model::bridge::rcbg_fpm173_new(m, &mut call));
}
#[test]
fn fpm565_new() {
    news("rcbgFPm565New", 0x0092_2f80, |m| model::bridge::rcbg_fpm565_new(m, &mut call));
}
#[test]
fn damp_new() {
    news("rcfxDampNew", 0x0092_9420, |m| model::bridge::rcfx_damp_new(m, &mut call));
}
#[test]
fn gravity_new() {
    news("rcfxGravityNew", 0x0092_95c0, |m| model::bridge::rcfx_gravity_new(m, &mut call));
}

#[test]
fn guide_init() {
    let Some((mut a, mut b)) = pair() else { return };
    let mut rng = Rng(0x6d2b_79f5);
    for _ in 0..4 {
        let g = a.alloc(0x80).unwrap();
        assert_eq!(b.alloc(0x80).unwrap(), g);
        for k in 0..0x80 / 4 {
            let v = rng.next();
            Mem::write(&mut a, g + k * 4, v);
            Mem::write(&mut b, g + k * 4, v);
        }
        orig(&mut a, 0x0091_d490, &[g]);
        guide::bridge::rcbg_guide_init(&mut b, g);
        no_diff(&mut a, &mut b, "rcbgGuideInit");
    }
}

#[test]
fn scene_add_object() {
    let Some((mut a, mut b)) = pair() else { return };
    let mut rng = Rng(0x1234_5679);
    let s = a.alloc(0x40).unwrap();
    assert_eq!(b.alloc(0x40).unwrap(), s);
    for k in 0..0x40 / 4 {
        Mem::write(&mut a, s + k * 4, 0u32);
        Mem::write(&mut b, s + k * 4, 0u32);
    }
    for _ in 0..6 {
        let obj = rng.next();
        orig(&mut a, 0x0092_0540, &[s, obj]);
        scene::bridge::rcbg_scene_add_object(&mut b, s, obj, &mut call);
        no_diff(&mut a, &mut b, "rcbgSceneAddObject");
    }
    assert_eq!(Mem::read::<u32>(&b, s + 0xc), 6);
}

#[test]
fn trx_draw_pending() {
    let Some((mut a, mut b)) = pair() else { return };
    let mut rng = Rng(0x9e37_79b9);
    // an entry pending: the original draws and marks done; none pending: a no-op
    for pending in [false, true] {
        let t = a.alloc(0x80).unwrap();
        assert_eq!(b.alloc(0x80).unwrap(), t);
        for k in 0..0x80 / 4 {
            let v = if pending { 0 } else { rng.next() };
            Mem::write(&mut a, t + k * 4, v);
            Mem::write(&mut b, t + k * 4, v);
        }
        let v = if pending { 0 } else { u32::MAX };
        Mem::write(&mut a, t + 0x3c, v);
        Mem::write(&mut b, t + 0x3c, v);
        // the pending case reaches rcbgTrxDraw with zeroed pages: the
        // original and the port must still agree (or fault alike)
        let ra = a.call(a.rebase(0x0092_d470), Conv::Cdecl, &[t]);
        let rb = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            scene::bridge::rcbg_trx_draw_pending(&mut b, t, &mut call);
        }));
        assert_eq!(ra.is_ok(), rb.is_ok(), "pending {pending}: fault parity");
        if ra.is_ok() {
            no_diff(&mut a, &mut b, "rcbgTrxDraw_0092d470");
        }
    }
}

#[test]
fn float_getters() {
    let Some((mut a, mut b)) = pair() else { return };
    let mut rng = Rng(0xdead_beef);
    for (f, sym) in [(0x0092_49a0u32, 0x025d_5ea4u32), (0x0089_7780, 0x0133_f790)] {
        for _ in 0..8 {
            // finite floats only: x87 loads quiet NaNs
            let v = f32::from_bits(rng.next()).to_bits() & 0xbfff_ffff;
            let at = a.rebase(sym);
            Mem::write(&mut a, at, v);
            Mem::write(&mut b, at, v);
            let ra = orig_float(&mut a, f);
            let rb = slots::bridge::get_float(&b, sym).to_bits();
            assert_eq!(ra, rb, "{f:#x}: float for {v:#x}");
        }
        no_diff(&mut a, &mut b, "float getter");
    }
}
