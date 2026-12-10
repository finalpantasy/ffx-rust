//! The recording GDraw table and the movie driver (i686 Windows only).
//!
//! Table layout: the 35 slots `gdraw_createContext_00a35780` fills at
//! `0x01a85828` in `FFX.exe` (slots 28 and 29, the mask callbacks, left
//! null as there); argument counts from each function's `ret n`. Every stub
//! is stdcall, as RAD's `RADLINK` on Win32.

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::collections::HashMap;
use std::ffi::c_void;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result, bail};

type W = u32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    fn SetDllDirectoryW(path: *const u16) -> i32;
    fn AddVectoredExceptionHandler(first: u32, handler: usize) -> *mut c_void;
}

macro_rules! api {
    ($($field:ident: $name:literal fn($($a:ty),*);)*) => {
        #[allow(clippy::struct_field_names)]
        struct Api { $($field: unsafe extern "system" fn($($a),*) -> W,)* }
        impl Api {
            unsafe fn load(m: *mut c_void) -> Result<Self> {
                Ok(Self { $($field: {
                    // SAFETY: a live module handle and a NUL-terminated name.
                    let p = unsafe { GetProcAddress(m, concat!($name, "\0").as_ptr()) };
                    if p.is_null() { bail!("iggy_w32.dll has no {}", $name); }
                    // SAFETY: the export's stdcall signature (its @n suffix).
                    unsafe { std::mem::transmute::<*mut c_void, unsafe extern "system" fn($($a),*) -> W>(p) }
                },)* })
            }
        }
    };
}

api! {
    init: "_IggyInit@4" fn(*const W);
    set_gdraw: "_IggySetGDraw@4" fn(*const usize);
    set_warning: "_IggySetWarningCallback@8" fn(usize, W);
    set_trace: "_IggySetTraceCallbackUTF8@8" fn(usize, W);
    set_as3: "_IggySetAS3ExternalFunctionCallbackUTF8@8" fn(usize, W);
    create: "_IggyPlayerCreateFromMemory@12" fn(*const u8, W, W);
    init_tick: "_IggyPlayerInitializeAndTickRS@4" fn(W);
    play: "_IggyPlayerPlay@4" fn(W);
    properties: "_IggyPlayerProperties@4" fn(W);
    set_display: "_IggyPlayerSetDisplaySize@12" fn(W, i32, i32);
    ready: "_IggyPlayerReadyToTick@4" fn(W);
    tick: "_IggyPlayerTickRS@4" fn(W);
    draw: "_IggyPlayerDraw@4" fn(W);
    fast_name: "_IggyPlayerCreateFastNameUTF8@12" fn(W, *const u8, i32);
    call_fn: "_IggyPlayerCallFunctionRS@20" fn(W, *mut u8, W, i32, *const u8);
    goto: "_IggyPlayerGotoFrameRS@12" fn(W, i32, W);
    destroy: "_IggyPlayerDestroy@4" fn(W);
    result_path: "_IggyPlayerCallbackResultPath@4" fn(W);
    set_string: "_IggyValueSetStringUTF8RS@20" fn(W, W, *const u8, *const u8, i32);
}

static API: OnceLock<Api> = OnceLock::new();

struct Vb {
    id: u32,
    unique: W,
    fmt: i32,
    vtx: Vec<u8>,
    idx: Vec<u8>,
}

struct Tex {
    id: u32,
    unique: W,
    w: i32,
    h: i32,
    fmt: i32,
    flags: W,
    data: Vec<u8>,
}

#[derive(Default)]
struct State {
    dir: PathBuf,
    /// The language suffix `getFontBitmapSuffix` answers (`_s`, `_kr`, `_ch`).
    suffix: &'static str,
    lines: Vec<String>,
    next_id: u32,
    vbs: HashMap<usize, Vb>,
    texs: HashMap<usize, Tex>,
    pend_vb: HashMap<usize, Vb>,
    pend_tex: HashMap<usize, Tex>,
    draws: u32,
    vb_made: u32,
    tex_made: u32,
    tex_updates: u32,
}

static ST: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = ST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(g.as_mut().expect("state"))
}

fn log(line: String) {
    if std::env::var_os("IGGYDUMP_TRACE").is_some() {
        eprintln!("{}", line.get(..line.len().min(300)).unwrap_or(&line));
    }
    with(|s| s.lines.push(line));
}

fn fnv(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325, |h, &x| {
        (h ^ u64::from(x)).wrapping_mul(0x100_0000_01b3)
    })
}

/// `n` words at `p` (null: none).
unsafe fn words(p: W, n: usize) -> Vec<W> {
    if p == 0 {
        return Vec::new();
    }
    // SAFETY: the caller hands a pointer Iggy gave us with at least n words.
    unsafe { std::slice::from_raw_parts(p as *const W, n).to_vec() }
}

fn hexw(w: &[W]) -> String {
    let v: Vec<String> = w.iter().map(|x| format!("\"{x:x}\"")).collect();
    format!("[{}]", v.join(","))
}

fn new_handle() -> usize {
    Box::into_raw(Box::new([0u32; 4])) as usize
}

// --- allocator and callbacks handed to IggyInit / Iggy ---

unsafe extern "system" fn iggy_alloc(_user: W, size: W, _actual: W) -> *mut u8 {
    let Ok(l) = Layout::from_size_align(size as usize + 16, 16) else {
        return std::ptr::null_mut();
    };
    // SAFETY: non-zero layout; the size is kept in the 16-byte header.
    unsafe {
        let p = alloc_zeroed(l);
        if p.is_null() {
            return p;
        }
        p.cast::<usize>().write(size as usize);
        p.add(16)
    }
}

unsafe extern "system" fn iggy_free(_user: W, p: *mut u8) -> W {
    if p.is_null() {
        return 0;
    }
    // SAFETY: p came from iggy_alloc.
    unsafe {
        let base = p.sub(16);
        let size = base.cast::<usize>().read();
        dealloc(base, Layout::from_size_align_unchecked(size + 16, 16));
    }
    0
}

fn allocator() -> &'static [usize; 3] {
    Box::leak(Box::new([0, iggy_alloc as usize, iggy_free as usize]))
}

unsafe fn utf8(p: W, len: i32) -> String {
    if p == 0 {
        return String::new();
    }
    // SAFETY: Iggy's string pointer; len < 0 means NUL-terminated.
    unsafe {
        let n = if len < 0 {
            std::ffi::CStr::from_ptr(p as *const std::ffi::c_char)
                .to_bytes()
                .len()
        } else {
            len as usize
        };
        String::from_utf8_lossy(std::slice::from_raw_parts(p as *const u8, n)).into_owned()
    }
}

unsafe extern "system" fn on_warning(_user: W, player: W, code: W, msg: W) -> W {
    // SAFETY: Iggy's message, NUL-terminated.
    let m = unsafe { utf8(msg, -1) };
    log(format!(
        "{{\"f\":\"warning\",\"player\":\"{player:x}\",\"code\":{code},\"msg\":{m:?}}}"
    ));
    0
}

unsafe extern "system" fn on_trace(_user: W, _player: W, s: W, len: i32) -> W {
    // SAFETY: Iggy's trace string.
    let m = unsafe { utf8(s, len) };
    log(format!("{{\"f\":\"trace\",\"msg\":{m:?}}}"));
    0
}

/// An AS3 `ExternalInterface.call`: `IggyExternalFunctionCallUTF8` (name
/// pointer, length, argument count, then `IggyDataValue`s from +0x10).
/// Answers as the game's callbacks do: `getFontBitmapSuffix` the language
/// suffix (`IggyPlayer_resultLanguageSuffix_006e9510`), `getLocByStr` its
/// argument back (the game looks it up in its string map).
unsafe extern "system" fn on_as3(_user: W, player: W, call: W) -> W {
    // SAFETY: Iggy's call record.
    let (name, argc, first) = unsafe {
        let w = words(call, 3);
        let a = words(call + 16, 4);
        let first = if w[2] > 0 && a[0] == 5 {
            utf8(a[2], a[3] as i32)
        } else {
            String::new()
        };
        (utf8(w[0], w[1] as i32), w[2], first)
    };
    let answer = match name.as_str() {
        "getFontBitmapSuffix" => Some(with(|s| s.suffix).to_owned()),
        "getLocByStr" => Some(first.clone()),
        _ => None,
    };
    log(format!(
        "{{\"f\":\"as3\",\"name\":{name:?},\"argc\":{argc},\"arg0\":{first:?},\"answer\":{answer:?}}}"
    ));
    if let (Some(a), Some(api)) = (answer, API.get()) {
        // SAFETY: Iggy's own calls, inside its callback as the game makes them.
        unsafe {
            let path = (api.result_path)(player);
            (api.set_string)(path, 0, std::ptr::null(), a.as_ptr(), a.len() as i32);
        }
    }
    0
}

// --- the GDraw table ---

unsafe extern "system" fn g_get_info(d: *mut W) -> W {
    // gdraw's GetInfo (0x00a39900): 8 stencil bits, max id 0x1ffe, max
    // texture 0x2000, then 0, 1, 1, 0.
    // SAFETY: Iggy's GDrawInfo.
    unsafe {
        for (i, v) in [8, 0x1ffe, 0x2000, 0, 1, 1, 0].into_iter().enumerate() {
            d.add(i).write(v);
        }
    }
    log("{\"f\":\"GetInfo\"}".into());
    0
}

unsafe extern "system" fn g_set_view(w: i32, h: i32, a: f32, b: f32) -> W {
    log(format!(
        "{{\"f\":\"SetViewSizeAndWorldScale\",\"w\":{w},\"h\":{h},\"sx\":{a},\"sy\":{b}}}"
    ));
    0
}

unsafe extern "system" fn g_tile_begin(x0: i32, y0: i32, x1: i32, y1: i32, pad: i32, _s: W) -> W {
    log(format!(
        "{{\"f\":\"RenderTileBegin\",\"rect\":[{x0},{y0},{x1},{y1}],\"pad\":{pad}}}"
    ));
    0
}

unsafe extern "system" fn g_tile_end(_s: W) -> W {
    log("{\"f\":\"RenderTileEnd\"}".into());
    0
}

unsafe extern "system" fn g_set_aa(w: i32, rgba: W) -> W {
    // SAFETY: w RGBA texels.
    let t = unsafe { words(rgba, w.max(0) as usize) };
    log(format!(
        "{{\"f\":\"SetAntialiasTexture\",\"w\":{w},\"texels\":{}}}",
        hexw(&t)
    ));
    0
}

unsafe extern "system" fn g_clear_stencil(bits: W) -> W {
    crate::hooks::mask_event(ffx_iggy_draw::mask::Event::Clear(bits as u8));
    log(format!(
        "{{\"f\":\"ClearStencilBits\",\"bits\":\"{bits:x}\"}}"
    ));
    0
}

unsafe extern "system" fn g_clear_id() -> W {
    log("{\"f\":\"ClearID\"}".into());
    0
}

/// The render state decoded by GDraw's reading of it
/// (`gdraw_setRenderState_00a3c6c0`, `ffx_glue_other::h4b_g::set_render_state`).
unsafe fn state_decoded(r: W) -> String {
    // SAFETY: Iggy's GDrawRenderState: 0x80 bytes and the blocks its
    // pointers name (+0x18 four i16, +0x28 four words, +0x2c six floats).
    unsafe {
        let w = words(r, 32);
        let b = |o: usize| *((r as usize + o) as *const u8);
        let f = |k: usize| f32::from_bits(w[k]);
        let cx = if w[6] == 0 {
            "null".to_owned()
        } else {
            let p = w[6] as usize as *const i16;
            format!("[{},{},{},{}]", *p, *p.add(1), *p.add(2), *p.add(3))
        };
        let ptr4 = |p: W, n: usize| -> String {
            if p == 0 {
                "null".into()
            } else {
                let v: Vec<String> = words(p, n)
                    .iter()
                    .map(|x| f32::from_bits(*x).to_string())
                    .collect();
                format!("[{}]", v.join(","))
            }
        };
        let flags = w[1];
        format!(
            "\"st\":{{\"id\":{},\"flags\":{flags},\"texgen_on\":{},\"kind\":{},\"wrap\":{},\"filter\":{},\"blend\":{},\"blend5_ps\":{},\"stencil_test\":{},\"stencil_write\":{},\"cx_add\":{cx},\"tex\":{},\"c28\":{},\"matrix\":{},\"cx_mul\":[{},{},{},{}],\"scissor\":{},\"texgen\":[{}],\"focal\":{}}}",
            w[0] as i32,
            b(8),
            b(9),
            b(0xa),
            b(0xb),
            b(0xc),
            b(0xd),
            b(0x10),
            b(0x11),
            with(|s| s
                .texs
                .get(&(w[7] as usize))
                .map_or_else(|| format!("\"{:x}\"", w[7]), |t| format!("\"t{}\"", t.id))),
            ptr4(w[10], 4),
            if flags & 4 == 0 {
                ptr4(w[11], 6)
            } else {
                "\"state scale\"".into()
            },
            f(12),
            f(13),
            f(14),
            f(15),
            if flags & 8 == 0 {
                "null".to_owned()
            } else {
                format!(
                    "[{},{},{},{}]",
                    w[16] as i32, w[17] as i32, w[18] as i32, w[19] as i32
                )
            },
            if b(8) == 0 {
                String::new()
            } else {
                (20..28)
                    .map(|k| f(k).to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            },
            if b(9) == 4 {
                format!("[{},{},{},{}]", f(28), f(29), f(30), f(31))
            } else {
                "null".into()
            }
        )
    }
}

/// The render state's first 0x80 bytes, with texture handles named.
unsafe fn state_json(r: W) -> String {
    // SAFETY: Iggy's GDrawRenderState (larger than 0x80 bytes).
    let w = unsafe { words(r, 32) };
    let tex: Vec<String> = with(|s| {
        w.iter()
            .enumerate()
            .filter_map(|(i, x)| {
                s.texs
                    .get(&(*x as usize))
                    .map(|t| format!("\"+{:x}:t{}\"", i * 4, t.id))
            })
            .collect()
    });
    let fl: Vec<String> = w
        .iter()
        .map(|x| format!("{}", f32::from_bits(*x)))
        .collect();
    let dec = unsafe { state_decoded(r) };
    format!(
        "\"rs\":{},\"rs_f\":[{}],\"rs_tex\":[{}],{dec}",
        hexw(&w),
        fl.join(","),
        tex.join(",")
    )
}

unsafe extern "system" fn g_filter_quad(r: W, x0: i32, y0: i32, x1: i32, y1: i32, _s: W) -> W {
    // SAFETY: Iggy's render state, 0xc0 bytes of stack and the filter block.
    let ext = unsafe { words(r, 48) };
    filter_stage(&ext);
    if let Some(f) = crate::filterhook::RECT.lock().unwrap().take() {
        let want = ffx_iggy_draw::filter::quad_rect(f);
        crate::hooks::tally("filter-rect", want == [x0, y0, x1, y1]);
    }
    // SAFETY: Iggy's render state.
    let st = unsafe { state_json(r) };
    log(format!(
        "{{\"f\":\"FilterQuad\",\"rect\":[{x0},{y0},{x1},{y1}],{st}}}"
    ));
    0
}

fn stride(fmt: i32) -> usize {
    match fmt {
        0 => 8,
        _ => 16,
    }
}

/// One vertex as JSON: format 1 is `float2` + `int16x4` (AA, offset x, y,
/// pad), format 2 `float2` + `float2` (UV), format 0 `float2`.
fn vertex(fmt: i32, b: &[u8]) -> String {
    let f = |o: usize| f32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let s = |o: usize| i16::from_le_bytes(b[o..o + 2].try_into().unwrap());
    match fmt {
        0 => format!("[{},{}]", f(0), f(4)),
        1 => format!("[{},{},{},{},{},{}]", f(0), f(4), s(8), s(10), s(12), s(14)),
        _ => format!("[{},{},{},{}]", f(0), f(4), f(8), f(12)),
    }
}

unsafe extern "system" fn g_draw(r: W, p: W, buf: W, _s: W) -> W {
    // SAFETY: Iggy's GDrawPrimitive: vertices, indices, counts, format,
    // uniform count and pointer, mode byte.
    let pw = unsafe { words(p, 8) };
    let (nv, ni, fmt) = (pw[2] as usize, pw[3] as usize, pw[4] as i32);
    if std::env::var_os("IGGYDUMP_TRACE").is_some() {
        eprintln!("draw prim {} buf {buf:x} rs {r:x}", hexw(&pw));
    }
    // SAFETY: Iggy's render state.
    let st = unsafe { state_json(r) };
    // SAFETY: render state bytes +0x10 (stencil test) and +0x11 (write).
    unsafe {
        crate::hooks::mask_event(ffx_iggy_draw::mask::Event::Draw {
            test: *((r as usize + 0x10) as *const u8),
            write: *((r as usize + 0x11) as *const u8),
        });
    }
    let (vb, vtx, idx): (String, Vec<u8>, Vec<u8>) = if buf == 0 {
        // SAFETY: inline data: nv vertices, ni u16 indices.
        unsafe {
            (
                "null".into(),
                std::slice::from_raw_parts(pw[0] as *const u8, nv * stride(fmt)).to_vec(),
                if pw[1] == 0 {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(pw[1] as *const u8, ni * 2).to_vec()
                },
            )
        }
    } else {
        with(|s| match s.vbs.get(&(buf as usize)) {
            Some(v) => {
                let vo = pw[0] as usize;
                let io = pw[1] as usize;
                let ve = (vo + nv * stride(fmt)).min(v.vtx.len());
                let ie = (io + ni * 2).min(v.idx.len());
                (
                    format!(
                        "{{\"id\":{},\"voff\":{vo},\"ioff\":{io},\"fmt\":{}}}",
                        v.id, v.fmt
                    ),
                    v.vtx[vo.min(ve)..ve].to_vec(),
                    v.idx[io.min(ie)..ie].to_vec(),
                )
            }
            None => (format!("\"unknown {buf:x}\""), Vec::new(), Vec::new()),
        })
    };
    let vs: Vec<String> = vtx
        .chunks_exact(stride(fmt))
        .map(|c| vertex(fmt, c))
        .collect();
    let is: Vec<String> = idx
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]).to_string())
        .collect();
    let n = with(|s| {
        s.draws += 1;
        s.draws
    });
    if buf == 0 {
        crate::hooks::compare_inline(n, fmt, &vtx, &idx);
    }
    log(format!(
        "{{\"f\":\"DrawIndexedTriangles\",\"n\":{n},\"fmt\":{fmt},\"nv\":{nv},\"ni\":{ni},\"prim\":{},\"prim_f\":[{}],\"vb\":{vb},{st},\"v\":[{}],\"i\":[{}]}}",
        hexw(&pw),
        pw[5..]
            .iter()
            .map(|x| f32::from_bits(*x).to_string())
            .collect::<Vec<_>>()
            .join(","),
        vs.join(","),
        is.join(",")
    ));
    nv as W
}

unsafe extern "system" fn g_tex_begin(
    owner: W,
    w: i32,
    h: i32,
    fmt: i32,
    flags: W,
    info: *mut W,
    _s: W,
) -> W {
    let bpp = if fmt == 0 { 4 } else { 1 };
    let size = (w.max(1) * h.max(1) * bpp) as usize;
    // Room for a mip chain, as GDraw allocates it (Iggy fills level 0).
    let data = vec![0u8; size * 2];
    // SAFETY: Iggy's GDraw_MakeTexture_ProcessingInfo: texels, rows, pitch.
    unsafe {
        info.write(data.as_ptr() as W);
        info.add(1).write(h as W);
        info.add(2).write((w * bpp) as W);
        info.add(3).write(0);
    }
    with(|s| {
        s.pend_tex.insert(
            info as usize,
            Tex {
                id: 0,
                unique: owner,
                w,
                h,
                fmt,
                flags,
                data,
            },
        );
    });
    log(format!(
        "{{\"f\":\"MakeTextureBegin\",\"owner\":\"{owner:x}\",\"w\":{w},\"h\":{h},\"fmt\":{fmt},\"flags\":\"{flags:x}\"}}"
    ));
    1
}

unsafe extern "system" fn g_more(_info: W) -> W {
    0
}

fn write_raw(name: &str, b: &[u8]) {
    let dir = with(|s| s.dir.clone());
    let _ = std::fs::write(dir.join(name), b);
}

unsafe extern "system" fn g_tex_end(info: W, _s: W) -> W {
    let h = new_handle();
    let t = with(|s| {
        let mut t = s.pend_tex.remove(&(info as usize))?;
        s.next_id += 1;
        s.tex_made += 1;
        t.id = s.next_id;
        let line = format!(
            "{{\"f\":\"MakeTextureEnd\",\"tex\":{},\"w\":{},\"h\":{},\"fmt\":{},\"flags\":\"{:x}\",\"fnv\":\"{:016x}\"}}",
            t.id,
            t.w,
            t.h,
            t.fmt,
            t.flags,
            fnv(&t.data[..t.data.len() / 2])
        );
        s.lines.push(line);
        let name = format!("tex{}_{}x{}_f{}.raw", t.id, t.w, t.h, t.fmt);
        let bytes = t.data[..t.data.len() / 2].to_vec();
        s.texs.insert(h, t);
        Some((name, bytes))
    });
    match t {
        Some((name, b)) => {
            write_raw(&name, &b);
            h as W
        }
        None => 0,
    }
}

unsafe extern "system" fn g_vb_begin(
    unique: W,
    fmt: i32,
    vsize: i32,
    isize: i32,
    info: *mut W,
    _s: W,
) -> W {
    let vtx = vec![0u8; vsize.max(0) as usize];
    let idx = vec![0u8; isize.max(0) as usize];
    // SAFETY: Iggy's GDraw_MakeVertexBuffer_ProcessingInfo: vertex and
    // index pointers, then their sizes (as gdraw_allocBuffers_00a3a540).
    unsafe {
        info.write(vtx.as_ptr() as W);
        info.add(1).write(idx.as_ptr() as W);
        info.add(2).write(vsize as W);
        info.add(3).write(isize as W);
    }
    with(|s| {
        s.pend_vb.insert(
            info as usize,
            Vb {
                id: 0,
                unique,
                fmt,
                vtx,
                idx,
            },
        );
    });
    log(format!(
        "{{\"f\":\"MakeVertexBufferBegin\",\"unique\":\"{unique:x}\",\"fmt\":{fmt},\"vsize\":{vsize},\"isize\":{isize}}}"
    ));
    1
}

unsafe extern "system" fn g_vb_end(info: W, _s: W) -> W {
    let h = new_handle();
    let r = with(|s| {
        let mut v = s.pend_vb.remove(&(info as usize))?;
        s.next_id += 1;
        s.vb_made += 1;
        v.id = s.next_id;
        // Begin format 5 is every shape buffer here; the draws name its
        // layout as primitive format 1 (16 bytes, AA int16x4).
        let vs: Vec<String> = v.vtx.chunks_exact(16).map(|c| vertex(1, c)).collect();
        let is: Vec<String> = v
            .idx
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]).to_string())
            .collect();
        let line = format!(
            "{{\"f\":\"MakeVertexBufferEnd\",\"vb\":{},\"fmt\":{},\"nv\":{},\"ni\":{},\"fnv\":\"{:016x}\",\"v\":[{}],\"i\":[{}]}}",
            v.id,
            v.fmt,
            vs.len(),
            is.len(),
            fnv(&v.vtx) ^ fnv(&v.idx).rotate_left(1),
            vs.join(","),
            is.join(",")
        );
        s.lines.push(line);
        let out = (v.id, v.vtx.clone(), v.idx.clone());
        s.vbs.insert(h, v);
        Some(out)
    });
    match r {
        Some((id, vtx, idx)) => {
            crate::hooks::compare_buffer(id, &vtx, &idx);
            write_raw(&format!("vb{id}.vtx"), &vtx);
            write_raw(&format!("vb{id}.idx"), &idx);
            h as W
        }
        None => 0,
    }
}

unsafe extern "system" fn g_lock_tex(h: W, id: W, _s: W) -> W {
    W::from(with(|s| {
        s.texs.get(&(h as usize)).is_some_and(|t| t.unique == id)
    }))
}

unsafe extern "system" fn g_lock_vb(h: W, id: W, _s: W) -> W {
    W::from(with(|s| {
        s.vbs.get(&(h as usize)).is_some_and(|v| v.unique == id)
    }))
}

unsafe extern "system" fn g_unlock(_s: W) -> W {
    0
}

unsafe extern "system" fn g_free_tex(h: W, _id: W, _s: W) -> W {
    let id = with(|s| s.texs.remove(&(h as usize)).map(|t| t.id));
    log(format!("{{\"f\":\"FreeTexture\",\"tex\":{id:?}}}"));
    0
}

unsafe extern "system" fn g_free_vb(h: W, _id: W, _s: W) -> W {
    let id = with(|s| s.vbs.remove(&(h as usize)).map(|v| v.id));
    log(format!("{{\"f\":\"FreeVertexBuffer\",\"vb\":{id:?}}}"));
    0
}

unsafe extern "system" fn g_upd_begin(h: W, id: W, _s: W) -> W {
    W::from(with(|s| {
        s.texs.get(&(h as usize)).is_some_and(|t| t.unique == id)
    }))
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn g_upd_rect(
    h: W,
    _id: W,
    x: i32,
    y: i32,
    stride_b: i32,
    w: i32,
    hh: i32,
    data: W,
    fmt: i32,
) -> W {
    let bpp = if fmt == 0 { 4 } else { 1 };
    let row = (w * bpp).max(0) as usize;
    let mut sub = Vec::with_capacity(row * hh.max(0) as usize);
    for r in 0..hh.max(0) as usize {
        // SAFETY: Iggy's rows, stride_b bytes apart.
        sub.extend_from_slice(unsafe {
            std::slice::from_raw_parts((data as usize + r * stride_b as usize) as *const u8, row)
        });
    }
    let id = with(|s| {
        s.tex_updates += 1;
        let t = s.texs.get_mut(&(h as usize))?;
        let pitch = (t.w * bpp) as usize;
        for r in 0..hh.max(0) as usize {
            let o = (y as usize + r) * pitch + x as usize * bpp as usize;
            if o + row <= t.data.len() / 2 {
                t.data[o..o + row].copy_from_slice(&sub[r * row..(r + 1) * row]);
            }
        }
        Some(t.id)
    });
    log(format!(
        "{{\"f\":\"UpdateTextureRect\",\"tex\":{id:?},\"x\":{x},\"y\":{y},\"w\":{w},\"h\":{hh},\"fmt\":{fmt},\"fnv\":\"{:016x}\"}}",
        fnv(&sub)
    ));
    1
}

unsafe extern "system" fn g_upd_end(_h: W, _id: W, _s: W) -> W {
    0
}

unsafe extern "system" fn g_tdb_begin(rect: W, fmt: i32, flags: W, id: W, _s: W) -> W {
    // SAFETY: Iggy's gswf_recti.
    let r = unsafe { words(rect, 4) };
    log(format!(
        "{{\"f\":\"TextureDrawBufferBegin\",\"rect\":{},\"fmt\":{fmt},\"flags\":\"{flags:x}\",\"unique\":\"{id:x}\"}}",
        hexw(&r)
    ));
    1
}

unsafe extern "system" fn g_tdb_end(_s: W) -> W {
    let h = new_handle();
    let id = with(|s| {
        s.next_id += 1;
        let id = s.next_id;
        s.texs.insert(
            h,
            Tex {
                id,
                unique: 0,
                w: 0,
                h: 0,
                fmt: 0,
                flags: 0,
                data: Vec::new(),
            },
        );
        id
    });
    log(format!("{{\"f\":\"TextureDrawBufferEnd\",\"tex\":{id}}}"));
    h as W
}

unsafe extern "system" fn g_describe_tex(h: W, d: *mut W) -> W {
    with(|s| {
        if let Some(t) = s.texs.get(&(h as usize)) {
            // SAFETY: Iggy's description (w, h, size), as 0x00a38480.
            unsafe {
                d.write(t.w as W);
                d.add(1).write(t.h as W);
                d.add(2).write((t.data.len() / 2) as W);
            }
            1
        } else {
            0
        }
    })
}

unsafe extern "system" fn g_describe_vb(h: W, d: *mut W) -> W {
    with(|s| {
        if let Some(v) = s.vbs.get(&(h as usize)) {
            // SAFETY: Iggy's description (size), as 0x00a384b0.
            unsafe { d.write((v.vtx.len() + v.idx.len()) as W) };
            1
        } else {
            0
        }
    })
}

unsafe extern "system" fn g_set_uid(h: W, old: W, new: W) -> W {
    with(|s| {
        let u = if let Some(t) = s.texs.get_mut(&(h as usize)) {
            &mut t.unique
        } else if let Some(v) = s.vbs.get_mut(&(h as usize)) {
            &mut v.unique
        } else {
            return new;
        };
        if *u == old {
            *u = new;
        }
        *u
    })
}

unsafe extern "system" fn g_rendering_begin() -> W {
    log("{\"f\":\"RenderingBegin\"}".into());
    0
}

unsafe extern "system" fn g_rendering_end() -> W {
    log("{\"f\":\"RenderingEnd\"}".into());
    0
}

unsafe extern "system" fn g_tex_from_res(_file: W, len: i32, _raw: W) -> W {
    log(format!(
        "{{\"f\":\"MakeTextureFromResource\",\"len\":{len}}}"
    ));
    0
}

unsafe extern "system" fn g_free_tex_res(_h: W) -> W {
    log("{\"f\":\"FreeTextureFromResource\"}".into());
    0
}

unsafe extern "system" fn g_set_3d(m: W) -> W {
    // SAFETY: 12 floats or null.
    let w = unsafe { words(m, 12) };
    let f: Vec<String> = w
        .iter()
        .map(|x| format!("{}", f32::from_bits(*x)))
        .collect();
    log(format!(
        "{{\"f\":\"Set3DTransform\",\"m\":[{}]}}",
        f.join(",")
    ));
    0
}

fn table() -> Vec<usize> {
    vec![
        g_get_info as usize,        // 0  GetInfo                    0x00a39900
        g_set_view as usize,        // 1  SetViewSizeAndWorldScale   0x00a3abe0
        g_tile_begin as usize,      // 2  RenderTileBegin            0x00a3a820
        g_tile_end as usize,        // 3  RenderTileEnd              0x00a3a980
        g_set_aa as usize,          // 4  SetAntialiasTexture        0x00a3a9f0
        g_clear_stencil as usize,   // 5  ClearStencilBits           0x00a37410
        g_clear_id as usize,        // 6  ClearID                    0x00a373c0
        g_filter_quad as usize,     // 7  FilterQuad                 0x00a39200
        g_draw as usize,            // 8  DrawIndexedTriangles       0x00a387e0
        g_tex_begin as usize,       // 9  MakeTextureBegin           0x00a3a070
        g_more as usize,            // 10 MakeTextureMore            0x00a3a530
        g_tex_end as usize,         // 11 MakeTextureEnd             0x00a3a200
        g_vb_begin as usize,        // 12 MakeVertexBufferBegin      0x00a3a540
        g_more as usize,            // 13 MakeVertexBufferMore       0x00a3a7a0
        g_vb_end as usize,          // 14 MakeVertexBufferEnd        0x00a3a5f0
        g_lock_tex as usize,        // 15 TryToLockTexture           0x00a3b050
        g_lock_vb as usize,         // 16 TryToLockVertexBuffer      0x00a3b010
        g_unlock as usize,          // 17 UnlockHandles              0x00a3b090
        g_free_tex as usize,        // 18 FreeTexture                0x00a398a0
        g_free_vb as usize,         // 19 FreeVertexBuffer           0x00a398e0
        g_upd_begin as usize,       // 20 UpdateTextureBegin         0x00a3b0c0
        g_upd_rect as usize,        // 21 UpdateTextureRect          0x00a3b160
        g_upd_end as usize,         // 22 UpdateTextureEnd           0x00a3b100
        g_tdb_begin as usize,       // 23 TextureDrawBufferBegin     0x00a3ac90
        g_tdb_end as usize,         // 24 TextureDrawBufferEnd       0x00a3afb0
        g_describe_tex as usize,    // 25 DescribeTexture            0x00a38480
        g_describe_vb as usize,     // 26 DescribeVertexBuffer       0x00a384b0
        g_set_uid as usize,         // 27 SetTextureUniqueID         0x00a3abc0
        0,                          // 28 DrawMaskBegin (null in FFX.exe)
        0,                          // 29 DrawMaskEnd (null in FFX.exe)
        g_rendering_begin as usize, // 30 RenderingBegin           0x00a3a990
        g_rendering_end as usize,   // 31 RenderingEnd               0x00a3a9a0
        g_tex_from_res as usize,    // 32 MakeTextureFromResource    0x00a37c20
        g_free_tex_res as usize,    // 33 FreeTextureFromResource    0x00a37ac0
        g_set_3d as usize,          // 34 Set3DTransform             0x00a3a9b0
    ]
}

/// Prints a crash (code, address, faulting data address, the stack top) for
/// mapping into the DLL (base 0x10000000).
unsafe extern "system" fn on_crash(ep: *const *const W) -> i32 {
    // SAFETY: EXCEPTION_POINTERS -> EXCEPTION_RECORD and CONTEXT (x86).
    unsafe {
        let rec = *ep;
        let ctx = *ep.add(1);
        let code = *rec;
        if code == 0xc000_0005 {
            let esp = *ctx.add(0xc4 / 4);
            eprintln!(
                "crash {code:x} at {:x} data {:x} eip {:x} esp {esp:x} stack {}",
                *rec.add(3),
                *rec.add(6),
                *ctx.add(0xb8 / 4),
                hexw(&words(esp, 16))
            );
        }
    }
    0
}

fn wide(p: &std::path::Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain([0]).collect()
}

/// Writes the frame's lines and resets the per-frame counters; returns the
/// summary line.
fn flush(file: &str, label: &str) -> String {
    with(|s| {
        let mut body = s.lines.join("\n");
        body.push('\n');
        let _ = std::fs::write(s.dir.join(file), body);
        let line = format!(
            "{label}: {} draws, {} vertex buffers made, {} textures made, {} texture updates, {} buffers live",
            s.draws,
            s.vb_made,
            s.tex_made,
            s.tex_updates,
            s.vbs.len()
        );
        s.lines.clear();
        s.draws = 0;
        s.vb_made = 0;
        s.tex_made = 0;
        s.tex_updates = 0;
        line
    })
}

#[allow(clippy::too_many_lines)]
/// What the game does to a movie after creating it (pc-ui.md, "Iggy calls").
#[derive(Clone, Copy)]
enum Script {
    /// `TipSystem`: `OnPlay(0, text)`, then `GotoFrameRS(0, 0)`.
    OnPlay,
    /// One AS3 call with no arguments (`SpdCtrl` `OnEnable`).
    Call(&'static str),
    /// Created and ticked only (the icons, the chocobo, the logos).
    Nothing,
    /// A list of calls with arguments.
    Seq(&'static [(&'static str, &'static [A])]),
}

/// The movies the native translator plays, with the `getFontBitmapSuffix`
/// answer and the game's calls. `IGGYDUMP_MOVIES=a,b` keeps those whose
/// name starts with one of the prefixes.
const MOVIES: &[(&str, &str, Script)] = &[
    ("box.swf", "_s", Script::OnPlay),
    ("box_kr.swf", "_kr", Script::OnPlay),
    ("box_ch.swf", "_ch", Script::OnPlay),
    ("speed_2.swf", "_s", Script::Call("OnEnable")),
    ("speed_4.swf", "_s", Script::Call("OnEnable")),
    ("invincible.swf", "_s", Script::Nothing),
    ("enemy_0.swf", "_s", Script::Nothing),
    ("enemy_1.swf", "_s", Script::Nothing),
    ("autobattle.swf", "_s", Script::Nothing),
    ("autobattle_disable.swf", "_s", Script::Nothing),
    ("freecamera.swf", "_s", Script::Nothing),
    ("time_stop.swf", "_s", Script::Nothing),
    ("chocobo.swf", "_s", Script::Nothing),
    ("openingscreen.swf", "_s", Script::Nothing),
    ("escmenu.swf", "_s", Script::Seq(ESC)),
    ("pausemenu.swf", "_s", Script::Seq(PAUSE)),
    ("saveload_jp.swf", "_s", Script::Seq(SAVE)),
    ("saveload_kr.swf", "_kr", Script::Seq(SAVE)),
    ("saveload_ch.swf", "_ch", Script::Seq(SAVE)),
];

/// One argument of a scripted AS3 call.
#[derive(Clone, Copy)]
enum A {
    N(f64),
    S(&'static str),
    B(bool),
}

/// `IggyPlayerCallFunctionRS(name, args)`: `IggyDataValue`s of 16 bytes
/// (type at +0: 3 boolean, 4 number, 5 UTF-8 string; value at +8).
unsafe fn call_args(api: &Api, p: W, name: &str, a: &[A]) {
    // SAFETY: the player is live; the argument array outlives the call.
    unsafe {
        let fid = (api.fast_name)(p, name.as_ptr(), name.len() as i32);
        let mut args = vec![0u8; 16 * a.len().max(1)];
        for (i, v) in a.iter().enumerate() {
            let o = 16 * i;
            match *v {
                A::N(x) => {
                    args[o..o + 4].copy_from_slice(&4u32.to_le_bytes());
                    args[o + 8..o + 16].copy_from_slice(&x.to_le_bytes());
                }
                A::B(b) => {
                    args[o..o + 4].copy_from_slice(&3u32.to_le_bytes());
                    args[o + 8] = u8::from(b);
                }
                A::S(s) => {
                    args[o..o + 4].copy_from_slice(&5u32.to_le_bytes());
                    args[o + 8..o + 12].copy_from_slice(&(s.as_ptr() as W).to_le_bytes());
                    args[o + 12..o + 16].copy_from_slice(&(s.len() as W).to_le_bytes());
                }
            }
        }
        let mut res = [0u8; 16];
        let r = (api.call_fn)(p, res.as_mut_ptr(), fid, a.len() as i32, args.as_ptr());
        log(format!(
            "{{\"f\":\"CallFunctionRS\",\"name\":{name:?},\"n\":{},\"r\":{r}}}",
            a.len()
        ));
    }
}

const SAVE: &[(&str, &[A])] = &[
    ("setMouseVisible", &[A::B(false)]),
    ("SetLanguage", &[A::S("JPN")]),
    ("clearSaveLoad", &[]),
    (
        "addSaveLoadItem",
        &[
            A::N(0.0),
            A::S("1"),
            A::S("Besaid"),
            A::S("2001/01/01"),
            A::S("Tidus"),
            A::S("12:34"),
            A::S("0"),
            A::S("0"),
            A::S("_1"),
            A::S("m1"),
            A::S("Save"),
            A::S(""),
        ],
    ),
    (
        "addSaveLoadItem",
        &[
            A::N(1.0),
            A::S("2"),
            A::S("Luca"),
            A::S("2001/01/02"),
            A::S("Tidus"),
            A::S("23:45"),
            A::S("0"),
            A::S("0"),
            A::S("_2"),
            A::S("m2"),
            A::S("Save"),
            A::S(""),
        ],
    ),
    ("setSaveLoadHelpText", &[A::S("Select"), A::S("2")]),
    ("showSaveLoad", &[]),
    ("setSaveLoadFocus", &[A::S("0")]),
    ("showPopUpStd", &[A::S("Saving")]),
    (
        "showPopUpWithBtn",
        &[A::S("Overwrite?"), A::S("Yes"), A::S("No"), A::B(true)],
    ),
    ("changeSelectedBtn", &[]),
];

const ESC: &[(&str, &[A])] = &[
    ("SetLanguage", &[A::S("INT")]),
    (
        "setHomePage",
        &[
            A::S("Resume"),
            A::S("Settings"),
            A::S("Quit"),
            A::S("Keys"),
            A::S("Pad"),
        ],
    ),
    (
        "setSysSettingPage",
        &[A::S("System"), A::S("Audio"), A::S("Video")],
    ),
    ("setAudioPage", &[A::S("Audio")]),
    ("setVideoPage", &[A::S("Video")]),
    ("setMouseVisible", &[A::B(true)]),
    (
        "addAudioPageItem",
        &[
            A::N(0.0),
            A::S("Music"),
            A::S("50"),
            A::S("100"),
            A::N(100.0),
            A::S("cb"),
        ],
    ),
    (
        "addVideoPageItem",
        &[
            A::N(0.0),
            A::S("toggle"),
            A::S("VSync"),
            A::S("On"),
            A::N(0.0),
            A::N(0.0),
        ],
    ),
    ("showEscMenu", &[]),
    ("setHelpText", &[A::S("Help text")]),
    ("nextItem", &[]),
    ("confirmSelect", &[]),
    ("showPopUpStd", &[A::S("Popup")]),
];

const PAUSE: &[(&str, &[A])] = &[("showPause", &[A::B(true)])];

/// `IggyPlayerCallFunctionRS(name)` with no arguments, or `(0, text)`.
unsafe fn call_as3(api: &Api, p: W, name: &str, text: Option<&str>) {
    // SAFETY: the player is live; the arguments are IggyDataValues (type 4
    // number, 5 UTF-8 string).
    unsafe {
        let fid = (api.fast_name)(p, name.as_ptr(), name.len() as i32);
        let mut args = [0u8; 32];
        let mut n = 0;
        if let Some(text) = text {
            args[0..4].copy_from_slice(&4u32.to_le_bytes());
            args[8..16].copy_from_slice(&0f64.to_le_bytes());
            args[16..20].copy_from_slice(&5u32.to_le_bytes());
            args[24..28].copy_from_slice(&(text.as_ptr() as W).to_le_bytes());
            args[28..32].copy_from_slice(&(text.len() as W).to_le_bytes());
            n = 2;
        }
        let mut res = [0u8; 16];
        let r = (api.call_fn)(p, res.as_mut_ptr(), fid, n, args.as_ptr());
        log(format!(
            "{{\"f\":\"CallFunctionRS\",\"name\":{name:?},\"text\":{text:?},\"r\":{r}}}"
        ));
    }
}

#[allow(clippy::too_many_lines)]
pub fn main(args: &[String]) -> Result<()> {
    let out = PathBuf::from(args.first().map_or("iggydump-out", String::as_str));
    let frames: u32 = args.get(1).map_or(Ok(60), |a| a.parse())?;
    let text = args.get(2).map_or("Turbo x2", String::as_str).to_owned();
    let game = PathBuf::from(std::env::var_os("FFX_GAME_DIR").context("set FFX_GAME_DIR")?);
    *ST.lock().unwrap() = Some(State::default());

    // SAFETY: loading the game's DLL (its CRT, msvcr110, next to it).
    // SAFETY: a diagnostic handler that only reads.
    unsafe { AddVectoredExceptionHandler(1, on_crash as usize) };
    let api = unsafe {
        SetDllDirectoryW(wide(&game).as_ptr());
        let m = LoadLibraryExW(
            wide(&game.join("iggy_w32.dll")).as_ptr(),
            std::ptr::null_mut(),
            8,
        );
        if m.is_null() {
            bail!("LoadLibrary iggy_w32.dll failed");
        }
        if std::env::var_os("IGGYDUMP_NO_HOOKS").is_none() {
            crate::hooks::install(m);
            crate::fillstyle::install(m);
            crate::screen::install(m);
            crate::filterhook::install(m);
        }
        Api::load(m)?
    };
    let api = API.get_or_init(|| api);
    let table: &'static [usize] = Vec::leak(table());
    // SAFETY: the same set-up order as FFX.exe: IggyInit (Iggy_init_00a3e6d0),
    // warning and trace callbacks, IggySetGDraw (IggyGDraw_setup_00a3baf0),
    // the AS3 callback.
    unsafe {
        (api.init)(allocator().as_ptr().cast());
        (api.set_warning)(on_warning as usize, 0);
        (api.set_trace)(on_trace as usize, 0);
        (api.set_gdraw)(table.as_ptr());
        (api.set_as3)(on_as3 as usize, 0);
    }
    let mut summary = String::new();
    let only: Option<Vec<String>> = std::env::var("IGGYDUMP_MOVIES").ok().map(|v| {
        v.split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .collect()
    });
    for &(name, suffix, script) in MOVIES {
        if only
            .as_ref()
            .is_some_and(|o| !o.iter().any(|m| name.starts_with(m.as_str())))
        {
            continue;
        }
        let data = crate::movie(name)?;
        crate::hooks::set_movie(&data);
        let dir = out.join(name.trim_end_matches(".swf"));
        std::fs::create_dir_all(&dir)?;
        with(|s| {
            s.dir.clone_from(&dir);
            s.suffix = suffix;
        });
        // SAFETY: Iggy calls in the game's order (IggyPlayer_create_00a3d900,
        // TipSystem_PlayTip, IggyPlayer_tickDraw_00a3d9f0).
        unsafe {
            let p = (api.create)(data.as_ptr(), data.len() as W, 0);
            if p == 0 {
                bail!("IggyPlayerCreateFromMemory({name}) failed");
            }
            (api.init_tick)(p);
            (api.play)(p);
            let props = words((api.properties)(p), 8);
            let pf: Vec<String> = props
                .iter()
                .map(|x| format!("{}", f32::from_bits(*x)))
                .collect();
            log(format!(
                "{{\"f\":\"Properties\",\"w\":{},\"f32\":[{}]}}",
                hexw(&props),
                pf.join(",")
            ));
            (api.set_display)(p, 1280, 720);
            match script {
                Script::OnPlay => {
                    call_as3(api, p, "OnPlay", Some(&text));
                    let r = (api.goto)(p, 0, 0);
                    log(format!("{{\"f\":\"GotoFrameRS\",\"frame\":0,\"r\":{r}}}"));
                }
                Script::Call(f) => call_as3(api, p, f, None),
                Script::Seq(list) => {
                    for (n, a) in list {
                        call_args(api, p, n, a);
                    }
                }
                Script::Nothing => {}
            }
            let l = flush("setup.jsonl", &format!("{name} setup"));
            println!("{l}");
            let _ = writeln!(summary, "{l}");
            for f in 0..frames {
                (api.set_display)(p, 1280, 720);
                let ready = (api.ready)(p);
                (api.tick)(p);
                log(format!(
                    "{{\"f\":\"TickRS\",\"frame\":{f},\"ready\":{ready}}}"
                ));
                (api.draw)(p);
                crate::hooks::mask_frame();
                let l = flush(&format!("frame{f:03}.jsonl"), &format!("{name} frame {f}"));
                println!("{l}");
                let _ = writeln!(summary, "{l}");
            }
            // The font cache and other textures as they ended up.
            let texs: Vec<(String, Vec<u8>)> = with(|s| {
                s.texs
                    .values()
                    .filter(|t| !t.data.is_empty())
                    .map(|t| {
                        (
                            format!("tex{}_{}x{}_f{}_final.raw", t.id, t.w, t.h, t.fmt),
                            t.data[..t.data.len() / 2].to_vec(),
                        )
                    })
                    .collect()
            });
            for (n, b) in texs {
                write_raw(&n, &b);
            }
            (api.destroy)(p);
            let stages = crate::hooks::take_lines();
            if !stages.is_empty() {
                std::fs::write(
                    dir.join("stages.jsonl"),
                    stages.join(
                        "
",
                    ) + "
",
                )?;
            }
            let l = format!("{name} port: {}", crate::hooks::take_tally());
            println!("{l}");
            let _ = writeln!(summary, "{l}");
            let l = flush("destroy.jsonl", &format!("{name} destroy"));
            let _ = writeln!(summary, "{l}");
        }
    }
    std::fs::write(out.join("summary.txt"), summary)?;
    Ok(())
}

/// Filter stage: decodes a `FilterQuad` call's state (`mode` byte `+0xc`,
/// `kind` `+0xe`, `flags` `+0xf`, premultiplied colors at `+0x88`/`+0xa8`)
/// and checks it against `ffx_iggy_draw::filter`: a filter pass (mode 4,
/// kind 2 or 3) must hold colors that the port's `premultiply` gives back
/// from the RGBA bytes recovered from the floats, and its flags byte must
/// fit the port's flag layout (four bits for kind 3, kind 2 likewise).
/// Tallies `filter-kind-K` per kind and `filter-color` per checked pass.
fn filter_stage(w: &[W]) {
    use ffx_iggy_draw::filter::premultiply;
    let b = |o: usize| (w[o / 4] >> ((o % 4) * 8)) as u8;
    let (mode, kind, flags) = (b(0xc), b(0xe), b(0xf));
    let f = |o: usize| f32::from_bits(w[o / 4]);
    crate::hooks::tally(&format!("filter-mode{mode}-kind{kind}"), true);
    if mode == 4 && kind == 1 {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| eprintln!("kind1 +0x88: {:x?} flags {flags:x}", &w[34..48]));
    }
    if mode != 4 || !(2..=3).contains(&kind) {
        return;
    }
    let back = |o: usize| -> [u8; 4] {
        let a = f(o + 12);
        let ab = (a * 255.0).round().clamp(0.0, 255.0);
        let un = |c: f32| {
            if a > 0.0 {
                (c / a * 255.0).round().clamp(0.0, 255.0) as u8
            } else {
                0
            }
        };
        [un(f(o)), un(f(o + 4)), un(f(o + 8)), ab as u8]
    };
    let same = |o: usize| {
        let c = premultiply(back(o));
        (0..4).all(|i| c[i].to_bits() == f(o + 4 * i).to_bits())
    };
    let mut ok = same(0x88);
    if kind == 2 {
        ok &= same(0xa8);
    }
    ok &= flags < 16;
    crate::hooks::tally("filter-color", ok);
}
