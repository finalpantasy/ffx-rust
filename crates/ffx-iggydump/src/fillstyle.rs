//! Stage `fillstyle`: `iggy_setup_fill_style` (`0x10093070`) is wrapped at its
//! three call sites; after the original returns, the port
//! (`ffx_iggy_draw::gradient`) is run on the 0x40-byte fill record and the
//! render-state words it owns are compared with what the DLL wrote.

use std::ffi::c_void;

use ffx_iggy_draw::{gradient, Matrix};

type W = u32;
const BASE: usize = 0x1000_0000;
const TARGET: usize = 0x1009_3070;
const SITES: [usize; 3] = [0x1003_cf84, 0x1003_dc25, 0x1007_cc30];
static mut ORIG_PTR: usize = 0;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualProtect(addr: *mut c_void, size: usize, prot: u32, old: *mut u32) -> i32;
}

/// # Safety
/// `module` is the loaded `iggy_w32.dll`.
pub unsafe fn install(module: *mut c_void) {
    let delta = (module as usize).wrapping_sub(BASE);
    unsafe { ORIG_PTR = TARGET.wrapping_add(delta) };
    for s in SITES {
        let a = s.wrapping_add(delta);
        // SAFETY: a call instruction inside the DLL's code.
        unsafe {
            let b = std::slice::from_raw_parts(a as *const u8, 5);
            let rel = i32::from_le_bytes([b[1], b[2], b[3], b[4]]);
            if b[0] != 0xe8 || (a + 5).wrapping_add(rel as usize) != TARGET.wrapping_add(delta) {
                eprintln!("fillstyle: no call at {s:#x}");
                continue;
            }
            let new = (hook as usize).wrapping_sub(a + 5) as i32;
            let mut old = 0;
            VirtualProtect((a + 1) as *mut c_void, 4, 0x40, &raw mut old);
            std::ptr::write_unaligned((a + 1) as *mut i32, new);
            VirtualProtect((a + 1) as *mut c_void, 4, old, &raw mut old);
        }
    }
}

unsafe fn f32at(p: usize) -> f32 {
    // SAFETY: caller passes a live address.
    unsafe { std::ptr::read_unaligned(p as *const f32) }
}

#[unsafe(naked)]
unsafe extern "C" fn hook() {
    // Forwards the 7 stack arguments to the original with ESI, EDI and EBX as
    // the caller set them (`0x10093070` reads the caller's ESI/EDI), then checks.
    core::arch::naked_asm!(
        "push ebp",
        "mov ebp, esp",
        "push dword ptr [ebp + 0x20]",
        "push dword ptr [ebp + 0x1c]",
        "push dword ptr [ebp + 0x18]",
        "push dword ptr [ebp + 0x14]",
        "push dword ptr [ebp + 0x10]",
        "push dword ptr [ebp + 0x0c]",
        "push dword ptr [ebp + 0x08]",
        "call dword ptr [{orig}]",
        "add esp, 28",
        "lea eax, [ebp + 8]",
        "push eax",
        "call {check}",
        "add esp, 4",
        "pop ebp",
        "ret",
        orig = sym ORIG_PTR,
        check = sym check,
    );
}

unsafe extern "C" fn check(a: *const W) {
    // SAFETY: the seven stack words of the call.
    let [_p1, rs, rec, ratio, cx, _p6, _p7] = unsafe { *a.cast::<[W; 7]>() };
    let ty = unsafe { *(rec as *const u8) };
    if ![0u8, 0x10, 0x12, 0x13].contains(&ty) {
        return;
    }
    let ratio = f32::from_bits(ratio);
    let r = rec as usize;
    // SAFETY: a live 0x40-byte record, a live 0x80-byte render state.
    let (exp, got): (Vec<u32>, Vec<u32>) = unsafe {
        let mut st = if ty == 0 {
            let rb = |o: usize| *((r + o) as *const u8);
            gradient::solid(
                [rb(8), rb(9), rb(10), rb(11)],
                [rb(12), rb(13), rb(14), rb(15)],
                ratio,
            )
        } else {
            let m = |o: usize| {
                let f = |i: usize| f32at(r + o + 4 * i);
                Matrix { a: f(0), b: f(1), c: f(2), d: f(3), tx: f(4), ty: f(5) }
            };
            let g = *((r + 0x38) as *const usize);
            gradient::gradient(ty, &m(8), &m(0x20), ratio, *(g as *const u8), f32at(g + 4))
        };
        let mut addp = 0usize;
        if cx != 0 {
            if *((cx as usize + 1) as *const u8) != 0 {
                addp = cx as usize + 0x14;
            }
            if *((cx as usize + 2) as *const u8) != 0 {
                let mul = [4, 8, 12, 16].map(|o| f32at(cx as usize + o));
                st.color = gradient::apply_cxform_mul(st.color, mul);
            }
        }
        let w = |o: usize| *((rs as usize + o) as *const u32);
        let b = |o: usize| u32::from(*((rs as usize + o) as *const u8));
        let mut got = vec![b(8), b(9), b(10), b(0xc), w(0x18)];
        let mut exp = vec![u32::from(st.texgen), u32::from(st.kind), u32::from(st.wrap), u32::from(st.blend), addp as u32];
        for i in 0..4 {
            got.push(w(0x30 + 4 * i));
            exp.push(st.color[i].to_bits());
        }
        for i in 0..8 {
            got.push(w(0x50 + 4 * i));
            exp.push(st.texgen_planes[i].to_bits());
        }
        if ty == 0x13 {
            for i in 0..4 {
                got.push(w(0x70 + 4 * i));
                exp.push(st.focal[i].to_bits());
            }
        }
        (exp, got)
    };
    let n = if ty == 0 { 9 } else { exp.len() };
    let (exp, got) = (&exp[..n], &got[..n]);
    let ok = exp == got;
    crate::hooks::tally(if ty == 0 { "fillstyle-solid" } else { "fillstyle-gradient" }, ok);
    if !ok {
        let i = exp.iter().zip(got.iter()).position(|(a, b)| a != b).unwrap_or(0);
        crate::hooks::line(format!(
            "{{\"stage\":\"fillstyle\",\"type\":{ty},\"ratio\":{ratio},\"cx\":{},\"first_diff_index\":{i},\"exp\":{:?},\"got\":{:?}}}",
            cx != 0, exp, got
        ));
    }
}
