//! Small helpers of the render layer that decide results game code reads:
//! a clip-space outcode, `std` container steps the compiler instanced for
//! its maps and heaps, and copies.

/// The originals, over game memory.
#[allow(clippy::many_single_char_names)] // vector components, string bytes
pub mod bridge {
    use crate::host::{Conv, Host};
    use ffx_bridge::{Global, Mem, x87};

    /// The map id `graphicIsMapInList` (`0x00642610`) tests.
    pub const MAP_ID: Global<u32> = Global::new(0x0133_0844);

    /// The maps `graphicIsMapInList` lists.
    pub const LISTED_MAPS: [u32; 16] = [
        0x118, 0x52, 0x51, 0xde, 0x13c, 0x17d, 0x5d, 0x12, 0x15d, 0xf8, 0x99, 0xb3, 0x50, 0x137,
        0x16b, 0x84,
    ];

    /// `ClipOutcode(v)` (`0x00652470`): the outcode of a homogeneous
    /// point `(x, y, z, w)`: bits 0-2 for `x`, `y`, `z` above `w`, bits 3-5
    /// for them below `-w` (each difference or sum stored as a float
    /// first; a NaN sets nothing).
    pub fn clip_outcode(m: &impl Mem, v: u32) -> u32 {
        let f = |i: u32| x87::load(x87::store(x87::load(m.read(v + 4 * i))));
        outcode_f64([f(0), f(1), f(2), f(3)])
    }

    /// [`clip_outcode`] of a point already in registers: `p` is what
    /// the original's four `fld dword` loads leave (a float or a quiet
    /// NaN, as `x87::load` returns it).
    fn outcode_f64(p: [f64; 4]) -> u32 {
        let [x, y, z, w] = p;
        let st = |a: f64| x87::load(x87::store(a));
        let above = [st(x87::sub(x, w)), st(x87::sub(y, w)), st(x87::sub(z, w))];
        let below = [st(x87::add(w, x)), st(x87::add(w, y)), st(x87::add(w, z))];
        let mut code = 0;
        for (i, d) in (0u32..).zip(above) {
            if d > 0.0 {
                code |= 1 << i;
            }
        }
        for (i, s) in (3u32..).zip(below) {
            if s < 0.0 {
                code |= 1 << i;
            }
        }
        code
    }

    /// `graphicIsMapInList()` (`0x00642610`): 1 when the current map
    /// (`0x01330844`) is one of [`LISTED_MAPS`], else 0.
    pub fn is_map_in_list(m: &impl Mem) -> u32 {
        let id = MAP_ID.get(m);
        u32::from(LISTED_MAPS.contains(&id))
    }

    /// `Vec3_UninitializedCopy(first, last, dest)` (`0x006b4f80`): copies
    /// the 12-byte elements `[first, last)` to `dest` (a null `dest`
    /// copies nothing but still advances). Returns the end of `dest`.
    pub fn vec3_uninitialized_copy(m: &mut impl Mem, first: u32, last: u32, dest: u32) -> u32 {
        let (mut from, mut to) = (first, dest);
        while from != last {
            if to != 0 {
                for k in 0..3 {
                    let w: u32 = m.read(from + 4 * k);
                    m.write(to + 4 * k, w);
                }
            }
            from = from.wrapping_add(12);
            to = to.wrapping_add(12);
        }
        to
    }

    /// `ShadowManager_GetCascadeMatrix(this, out, i)` (`0x006d23a0`): the
    /// 4x4 matrix at `this +0x210 + 64 i` to `out`. Returns `out`.
    pub fn shadow_get_cascade_matrix(m: &mut impl Mem, this: u32, out: u32, i: u32) -> u32 {
        let from = this.wrapping_add(0x210).wrapping_add(i << 6);
        for k in 0..16 {
            let w: u32 = m.read(from + 4 * k);
            m.write(out + 4 * k, w);
        }
        out
    }

    /// `FloatHeap_AdjustHeap(base, hole, len, &value, less)` (`0x006c7250`):
    /// `std::_Adjust_heap` on floats with a `bool less(a, b)` (cdecl):
    /// sifts the hole down to a leaf, then pushes `value` up from there.
    /// Returns `&value`.
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_wrap)] // signed indices
    pub fn float_adjust_heap(
        h: &mut impl Host,
        base: u32,
        hole: u32,
        len: u32,
        value: u32,
        less: u32,
    ) -> u32 {
        let at = |i: i32| base.wrapping_add((i as u32).wrapping_mul(4));
        let top = hole as i32;
        let len = len as i32;
        let mut hole = top;
        let mut child = hole.wrapping_mul(2).wrapping_add(2);
        while child < len {
            let a = rt(h.read(at(child)));
            let b = rt(h.read(at(child - 1)));
            if less_than(h, less, a, b) {
                child -= 1;
            }
            let v = rt(h.read(at(child)));
            h.write(at(hole), v);
            hole = child;
            child = child.wrapping_mul(2).wrapping_add(2);
        }
        if child == len {
            let v = rt(h.read(at(len - 1)));
            h.write(at(hole), v);
            hole = len - 1;
        }
        let mut parent = (hole - 1) / 2;
        while top < hole {
            let a = rt(h.read(at(parent)));
            let b = rt(h.read(value));
            if !less_than(h, less, a, b) {
                break;
            }
            let v = rt(h.read(at(parent)));
            h.write(at(hole), v);
            hole = parent;
            parent = (hole - 1) / 2;
        }
        let v = rt(h.read(value));
        h.write(at(hole), v);
        value
    }

    /// The heap's `bool less(a, b)`: its `al`.
    fn less_than(h: &mut impl Host, less: u32, a: u32, b: u32) -> bool {
        h.call(less, Conv::Cdecl, &[a, b]).to_le_bytes()[0] != 0
    }

    /// A float as `fld`/`fstp` moves it.
    fn rt(bits: u32) -> u32 {
        x87::round_trip(f32::from_bits(bits)).to_bits()
    }

    /// Whether the `std::map` node is the head (its `+0xd` byte).
    fn is_nil(m: &impl Mem, node: u32) -> bool {
        m.read::<u8>(node + 0xd) != 0
    }

    /// `MapIterator_Decrement(it)` (`0x0064f360`, fastcall): `--it` of a
    /// `std::map` iterator (nodes `+0` left, `+4` parent, `+8` right):
    /// from the head to the last node, else the left subtree's last node,
    /// else up past the parents it is the left child of. Returns `it`.
    pub fn map_iterator_decrement(m: &mut impl Mem, it: u32) -> u32 {
        let node: u32 = m.read(it);
        if is_nil(m, node) {
            let last: u32 = m.read(node + 8);
            m.write(it, last);
            return it;
        }
        let left: u32 = m.read(node);
        if !is_nil(m, left) {
            let mut n = left;
            loop {
                let r: u32 = m.read(n + 8);
                if is_nil(m, r) {
                    break;
                }
                n = r;
            }
            m.write(it, n);
            return it;
        }
        let mut p: u32 = m.read(node + 4);
        while !is_nil(m, p) && m.read::<u32>(it) == m.read::<u32>(p) {
            m.write(it, p);
            p = m.read(p + 4);
        }
        let cur: u32 = m.read(it);
        if !is_nil(m, cur) {
            m.write(it, p);
        }
        it
    }

    /// A `PString`'s text: the pointer with its flag bit 0 cleared.
    fn pstring_text(m: &impl Mem, at: u32) -> u32 {
        let p: u32 = m.read(at);
        p.wrapping_sub(p & 1)
    }

    /// `a < b` for two `PString` texts: by pointer when either is null,
    /// else as `strcmp`.
    fn pstring_less(m: &impl Mem, a: u32, b: u32) -> bool {
        if a == 0 || b == 0 {
            return a < b;
        }
        let mut i = 0u32;
        loop {
            let (x, y) = (m.read::<u8>(a + i), m.read::<u8>(b + i));
            if x != y {
                return x < y;
            }
            if x == 0 {
                return false;
            }
            i += 1;
        }
    }

    /// `PStringTree_Find(this, &key)` (`0x006be750`): a search tree under
    /// the head `this` (root `+0xc`; nodes `+0` lower, `+4` higher, `+0xc`
    /// a `PString` key) by text. The node, else 0.
    pub fn pstring_tree_find(m: &impl Mem, this: u32, key: u32) -> u32 {
        let k = pstring_text(m, key);
        let mut node: u32 = m.read(this + 0xc);
        while node != this {
            let nk = pstring_text(m, node + 0xc);
            node = if pstring_less(m, k, nk) {
                m.read(node)
            } else if pstring_less(m, nk, k) {
                m.read(node + 4)
            } else {
                return node;
            };
        }
        0
    }

    // ---- round 7 ----

    /// `ShadowManager_SetQuality(this, q)` (`0x006ceaa0`): `+0x4060 = q`,
    /// the changed byte `+0x4064`, and `g_ShadowSize` 4096, 2048 or 1024
    /// for quality 1, 2, 3. Returns `q - 3` for another quality, else 0.
    pub fn shadow_set_quality(m: &mut impl Mem, this: u32, q: u32) -> u32 {
        use crate::managers::bridge::SHADOW_SIZE;
        m.write(this + 0x4060, q);
        m.write(this + 0x4064, 1u8);
        let size = match q {
            1 => 0x1000,
            2 => 0x800,
            3 => 0x400,
            _ => return q.wrapping_sub(3),
        };
        SHADOW_SIZE.set(m, size);
        0
    }

    /// `BlurEffectEx_SetPositiveParams(this, a, b, c, d)` (`0x006c4620`): each
    /// float above 0 to `+0x5c` .. `+0x68`.
    pub fn set_positive_floats(m: &mut impl Mem, this: u32, v: [f32; 4]) {
        for (i, x) in (0u32..).zip(v) {
            let b = x87::load(x.to_bits());
            if b > 0.0 {
                m.write(this + 0x5c + 4 * i, x87::store(b));
            }
        }
    }

    /// `SetFields_006c47a0(this)` (`0x006c47a0`): clears the byte `+0x58`
    /// and the words `+0..+0x20` and `+0x48..+0x54`. Returns 0.
    pub fn render_params_reset(m: &mut impl Mem, this: u32) -> u32 {
        m.write(this + 0x58, 0u8);
        for off in [
            0, 4, 8, 0xc, 0x14, 0x20, 0x18, 0x10, 0x1c, 0x48, 0x4c, 0x50, 0x54,
        ] {
            m.write(this + off, 0u32);
        }
        0
    }

    /// `FloatHeap_PushHeap(base, hole, top, &value, less)` (`0x006c7730`):
    /// `std::_Push_heap` on floats: moves parents down while `less(parent,
    /// value)`, then stores `value`. Returns `&value`, or `base` when
    /// `hole <= top` from the start.
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_wrap)] // signed indices
    pub fn float_push_heap(
        h: &mut impl Host,
        base: u32,
        hole: u32,
        top: u32,
        value: u32,
        less: u32,
    ) -> u32 {
        let at = |i: i32| base.wrapping_add((i as u32).wrapping_mul(4));
        let (mut hole, top) = (hole as i32, top as i32);
        let mut parent = (hole - 1) / 2;
        if top >= hole {
            let v = rt(h.read(value));
            h.write(at(hole), v);
            return base;
        }
        loop {
            let a = rt(h.read(at(parent)));
            let b = rt(h.read(value));
            if !less_than(h, less, a, b) {
                break;
            }
            let v = rt(h.read(at(parent)));
            h.write(at(hole), v);
            hole = parent;
            parent = (hole - 1) / 2;
            if top >= hole {
                break;
            }
        }
        let v = rt(h.read(value));
        h.write(at(hole), v);
        value
    }

    /// `FloatSort_Median3(a, b, c, less)` (`0x006c74d0`): orders the three
    /// floats so `*a <= *b <= *c` by `less` (swaps through `fld`/`fstp`).
    /// Returns the last `less` call's `eax`.
    pub fn float_median3(h: &mut impl Host, a: u32, b: u32, c: u32, less: u32) -> u32 {
        let mut r = h.call(less, Conv::Cdecl, &[rt(h.read(b)), rt(h.read(a))]);
        if r.to_le_bytes()[0] != 0 {
            let t = rt(h.read(b));
            let v = rt(h.read(a));
            h.write(b, v);
            h.write(a, t);
        }
        let x = rt(h.read(c));
        let y = rt(h.read(b));
        r = h.call(less, Conv::Cdecl, &[x, y]);
        if r.to_le_bytes()[0] != 0 {
            let t = rt(h.read(c));
            let v = rt(h.read(b));
            h.write(c, v);
            let t = rt(t);
            h.write(b, t);
            let av = rt(h.read(a));
            r = h.call(less, Conv::Cdecl, &[t, av]);
            if r.to_le_bytes()[0] != 0 {
                let t = rt(h.read(b));
                let v = rt(h.read(a));
                h.write(b, v);
                h.write(a, t);
            }
        }
        r
    }

    /// `g_ChrTexAnim` entry `i`'s work animation `which` (`0x34` bytes)
    /// restarted at `pos` (`u16 +0x24`): `+0xc`, `+0x1c`, `+0x20` 0 and
    /// the floats `+0x2c` .. `+0x38` 0; in the new-format half (`base` 0,
    /// `TexAnim_StartNew` `0x0077fc90`) or the old one (`base` 0x400,
    /// `TexAnim_StartOld` `0x00780750`). Returns 0, or `i` for an unloaded
    /// entry.
    pub fn tex_anim_start(m: &mut impl Mem, base: u32, i: u32, which: u32, pos: u32) -> u32 {
        use crate::texanim::bridge::CHR_TEXANIM;
        let e = CHR_TEXANIM.ptr(m).addr.wrapping_add(i.wrapping_mul(0x30));
        if m.read::<u32>(e) == 0 {
            return i;
        }
        let work: u32 = m.read(e + 4);
        let a = work
            .wrapping_add(which.wrapping_mul(0x34))
            .wrapping_add(base);
        #[allow(clippy::cast_possible_truncation)] // the u16 store
        m.write(a + 0x24, pos as u16);
        for off in [0x2c, 0x30, 0xc, 0x34, 0x1c, 0x38, 0x20] {
            m.write(a + off, 0u32);
        }
        0
    }

    /// `SetFields_006f7700(this)` (`0x006f7700`, fastcall): the
    /// cheat-overlay icons' Iggy movie paths (`freecamera.swf`,
    /// `time_stop.swf`, `speed_2/4.swf`, `invincible.swf`, `enemy_0/1.swf`,
    /// `autobattle.swf`, `autobattle_disable.swf`) and their byte table.
    /// Returns `this`.
    pub fn init_flash_table(m: &mut impl Mem, this: u32) -> u32 {
        for off in (0..0x1c).step_by(4) {
            m.write(this + off, 0u32);
        }
        for (off, s) in [
            (0x3c, 0x00b4_bff8),
            (0x40, 0x00b4_c028),
            (0x1c, 0x00b4_bf98),
            (0x20, 0x00b4_bfc8),
            (0x24, 0x00b4_c058),
            (0x28, 0x00b4_c088),
            (0x2c, 0x00b4_c0b8),
            (0x30, 0x00b4_c0e8),
            (0x34, 0x00b4_c118),
        ] {
            let p = m.rebase(s);
            m.write(this + off, p);
        }
        m.write(this + 0x38, 0x0201_0000u32);
        m.write(this + 0x3c, 0x0103_0302u32);
        m.write(this + 0x40, 0x504u16);
        this
    }

    /// `ShadowEntry_Init(this, owner)` (`0x006d3560`): owner at `+0`,
    /// kind 2 at `+4`, a scale of 1 at `+0x30` .. `+0x3c`, the rest
    /// cleared. Returns `this`.
    pub fn shadow_entry_init(m: &mut impl Mem, this: u32, owner: u32) -> u32 {
        for off in (0xc..0x30).step_by(4) {
            m.write(this + off, 0u32);
        }
        for off in [0x30, 0x34, 0x38, 0x3c] {
            m.write(this + off, 1f32.to_bits());
        }
        m.write(this, owner);
        m.write(this + 0xa0, 0u32);
        m.write(this + 0xa4, 0u32);
        m.write(this + 4, 2u32);
        for off in [0x40, 0x44, 0x48, 0x4c, 0x50] {
            m.write(this + off, 0u32);
        }
        this
    }

    /// `strcmp(a, b) == 0` as the inlined loops do (no null checks).
    fn str_eq(m: &impl Mem, a: u32, b: u32) -> bool {
        let mut i = 0u32;
        loop {
            let (x, y) = (m.read::<u8>(a + i), m.read::<u8>(b + i));
            if x != y {
                return false;
            }
            if x == 0 {
                return true;
            }
            i += 1;
        }
    }

    /// `TextureAnimationManager_FindMaterialIndex(this, name)`
    /// (`0x006b20a0`): the index of the first non-null material (`+0x78`,
    /// `+0x74` of them, bit 31 a flag) whose `PString` name (`+0x10`) is
    /// `name`, else -1.
    pub fn tex_anim_material_index(m: &impl Mem, this: u32, name: u32) -> u32 {
        let n = m.read::<u32>(this + 0x74) & 0x7fff_ffff;
        let list: u32 = m.read(this + 0x78);
        for i in 0..n {
            let mat: u32 = m.read(list + 4 * i);
            if mat != 0 && str_eq(m, pstring_text(m, mat + 0x10), name) {
                return i;
            }
        }
        u32::MAX
    }

    /// `TextureAnimationManager_FindAnimation(this, name)` (`0x006b1ef0`):
    /// the first animation (`+0x68`, 0x20 bytes each, `+0x64` of them, bit
    /// 31 a flag) whose `PString` name (`+0x18`, skipped when null) is
    /// `name`, else 0 (also for a null `name`).
    pub fn tex_anim_find_animation(m: &impl Mem, this: u32, name: u32) -> u32 {
        if name == 0 {
            return 0;
        }
        let n = m.read::<u32>(this + 0x64) & 0x7fff_ffff;
        let list: u32 = m.read(this + 0x68);
        for i in 0..n {
            let text = pstring_text(m, list + 0x20 * i + 0x18);
            if text != 0 && str_eq(m, text, name) {
                let list: u32 = m.read(this + 0x68);
                return list + 0x20 * i;
            }
        }
        0
    }

    /// `ParamList_SetAllFloat(this, v)` (`0x006b47e0`): each parameter of
    /// `+0x80` (0x20 bytes each, `+0x7c` of them, bit 31 a flag) gets
    /// `v` through its virtual 1.
    pub fn set_all_params(h: &mut impl Host, this: u32, v: f32) {
        let v = rt(v.to_bits());
        let mut i = 0;
        while i < h.read::<u32>(this + 0x7c) & 0x7fff_ffff {
            let list: u32 = h.read(this + 0x80);
            h.call_virtual(list + 0x20 * i, 1, &[v]);
            i += 1;
        }
    }

    /// `ReturnConst180_006c26d0()` and `ReturnConst51_006c2700()`
    /// : constants the distortion set-up asks for.
    pub const RENDER_CONST_180: u32 = 0x180;
    pub const RENDER_CONST_51: u32 = 0x51;

    /// The byte `ReturnGlobalSx8_006bc960` (`0x006bc960`) returns sign-extended.
    pub const RENDER_FLAG: Global<u8> = Global::new(0x00cc_cab8);

    /// `ReturnGlobalSx8_006bc960()`.
    pub fn render_flag(m: &impl Mem) -> u32 {
        #[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)] // movsx
        let v = i32::from(RENDER_FLAG.get(m) as i8) as u32;
        v
    }

    /// `LoadCompute_006f7bd0(this)` (and its copy `LoadCompute_006f7c00`;
    /// fastcall): `(+0x30 + +0x34) * 4`.
    pub fn buffer_size_bytes(m: &impl Mem, this: u32) -> u32 {
        let a: u32 = m.read(this + 0x34);
        let b: u32 = m.read(this + 0x30);
        a.wrapping_add(b).wrapping_mul(4)
    }

    /// `g_PrxState`: the PRX loader's state (1 loading, 2 loading
    /// asynchronously, 3 done, 0 unloaded).
    pub const PRX_STATE: Global<u32> = Global::new(0x00ce_83c4);
    /// `g_PrxModule`: the loaded PRX library (`HMODULE`).
    pub const PRX_MODULE: Global<u32> = Global::new(0x00ce_83c0);

    /// `Compare_006f9b70()`: the PRX load completed.
    pub fn prx_complete(m: &impl Mem) -> u32 {
        u32::from(PRX_STATE.get(m) == 3)
    }

    /// `PhyreFIOS_LoadPrxIdle()` (`0x006f9b80`): complete and no
    /// library held.
    pub fn prx_idle(m: &impl Mem) -> u32 {
        u32::from(PRX_STATE.get(m) == 3 && PRX_MODULE.get(m) == 0)
    }

    // ---- round 9 ----

    /// The game's import thunks of the CRT's `_CIsin` and `_CIcos`.
    pub const CI_SIN: u32 = 0x0094_98c8;
    pub const CI_COS: u32 = 0x0094_98c2;

    /// `sin` and `cos` of the float angle at `angle` as the originals take
    /// them: `fld m32`, the intrinsic, `fstp m32`, and once more through
    /// `fld`/`fstp`.
    fn sin_cos(h: &mut impl Host, angle: u32) -> (u32, u32) {
        let a = x87::load(angle);
        let sin = h.rebase(CI_SIN);
        let s = rt(h.call_intrinsic(sin, a).to_bits());
        let cos = h.rebase(CI_COS);
        let c = rt(h.call_intrinsic(cos, a).to_bits());
        (s, c)
    }

    /// `Matrix_RotationX(out, angle)` (`0x0066c8a0`) and
    /// `Matrix_RotationY(out, angle)` (`0x0066c920`): the 4x4 rotation about
    /// x (rows `[1 0 0 0] [0 c s 0] [0 -s c 0] [0 0 0 1]`) or y (`[c 0 -s 0]
    /// [0 1 0 0] [s 0 c 0] [0 0 0 1]`). Returns `out`.
    pub fn rotation(h: &mut impl Host, out: u32, angle: u32, y_axis: bool) -> u32 {
        let (s, c) = sin_cos(h, angle);
        let ns = s ^ 0x8000_0000;
        let (one, z) = (1f32.to_bits(), 0u32);
        let m = if y_axis {
            [c, z, ns, z, z, one, z, z, s, z, c, z, z, z, z, one]
        } else {
            [one, z, z, z, z, c, s, z, z, ns, c, z, z, z, z, one]
        };
        for (i, v) in (0u32..).zip(m) {
            h.write(out + 4 * i, v);
        }
        out
    }

    /// `PhyreSceneCursor_SetNode(cursor, node)` (`0x00441dc0`): the cursor
    /// from the node: `+8` the stride (`*(node +0x2c) +0x1c`), `+0` the
    /// position (`node +0x34`), `+0xc` the count (`node +0x3c`), `+0x10`
    /// (`*(node +0x2c) +0x8c`), `+4` the next link (`node +8`); then while
    /// counted and the link equals the position, the position steps by the
    /// stride and the link follows itself. Returns the last value moved
    /// into `eax`.
    pub fn cursor_set_node(m: &mut impl Mem, cur: u32, node: u32) -> u32 {
        let obj: u32 = m.read(node + 0x2c);
        let stride: u32 = m.read(obj + 0x1c);
        m.write(cur + 8, stride);
        let pos: u32 = m.read(node + 0x34);
        m.write(cur, pos);
        let count: u32 = m.read(node + 0x3c);
        m.write(cur + 0xc, count);
        let zero = m.read::<u32>(cur + 0xc) == 0;
        let v: u32 = m.read(obj + 0x8c);
        m.write(cur + 0x10, v);
        let mut eax: u32 = m.read(node + 8);
        m.write(cur + 4, eax);
        if zero {
            return eax;
        }
        loop {
            let link: u32 = m.read(cur + 4);
            let pos: u32 = m.read(cur);
            if link != pos {
                return eax;
            }
            eax = m.read::<u32>(cur + 8).wrapping_add(pos);
            let n = m.read::<u32>(cur + 0xc).wrapping_sub(1);
            m.write(cur + 0xc, n);
            m.write(cur, eax);
            eax = m.read(link);
            m.write(cur + 4, eax);
            if n == 0 {
                return eax;
            }
        }
    }

    /// `ResetAndConstruct_006c40c0(this)` (`0x006c40c0`): the fields reset
    /// (`SetFields_006c47a0`), then the member at `+0x24` set up
    /// (`0x00585230`, a tail call: its `eax`).
    pub fn reset_and_construct(h: &mut impl Host, this: u32) -> u32 {
        h.call_sym(RESET_FIELDS, Conv::Thiscall(this), &[]);
        h.call_sym(MEMBER_INIT_585230, Conv::Thiscall(this + 0x24), &[])
    }

    /// `SetFields_006c47a0`.
    pub const RESET_FIELDS: u32 = 0x006c_47a0;
    /// The `+0x24` member's set-up `0x00585230`.
    pub const MEMBER_INIT_585230: u32 = 0x0058_5230;
    /// The list cursor's advance `0x00464f30` (fastcall).
    pub const CURSOR_NEXT_464F30: u32 = 0x0046_4f30;

    /// `PostProcessManager_SetFirstEntry(this, list)` (`0x00698400`):
    /// `+0x1200` cleared, then with a list, a cursor on it (its node
    /// `list +0x1c`, the end `*(list +0x1c)` unless that is the node itself)
    /// is advanced (`0x00464f30`) and, when it has a count, `+0x1200` gets
    /// its position plus its first word. Returns 0.
    pub fn post_process_set_first_entry(h: &mut impl Host, this: u32, list: u32) -> u32 {
        h.write(this + 0x1200, 0u32);
        if list == 0 {
            return 0;
        }
        let node = list + 0x1c;
        let next: u32 = h.read(node);
        let end = if next == node { 0 } else { next };
        let cur = h.scratch();
        let tag = h.rebase(0x00ca_37d0);
        for (i, v) in (0u32..).zip([0, 0, 0, 0, 0, node, end, tag]) {
            h.write(cur + 4 * i, v);
        }
        h.call_sym(CURSOR_NEXT_464F30, Conv::Fastcall, &[cur]);
        if h.read::<u32>(cur + 0xc) != 0 {
            let v = h.read::<u32>(cur + 0x10).wrapping_add(h.read(cur));
            h.write(this + 0x1200, v);
        }
        0
    }

    /// `TextureAnimationManager_SetFrame(this, i, frame, absolute)`
    /// (`0x006b42c0`): material `i` (offset by `+8 + +0xc` unless
    /// `absolute`) names a texture animation (`TextureAnimation_FindByName`),
    /// which is unpaused (`+0x1c`) and, when `frame` is below its frame
    /// count (`+8`, bit 31 a flag), set to it (`+0x18`). Returns `eax`: 1
    /// in `al` (0 when the name finds no animation), over the frame count,
    /// the material count, or 0.
    pub fn tex_anim_set_frame(
        m: &mut impl Mem,
        this: u32,
        i: u32,
        frame: u32,
        absolute: u32,
    ) -> u32 {
        use crate::managers::bridge::find_by_name;
        let i = if absolute == 0 {
            let a: u32 = m.read(this + 0xc);
            let b: u32 = m.read(this + 8);
            i.wrapping_add(a.wrapping_add(b))
        } else {
            i
        };
        let count = m.read::<u32>(this + 0x74) & 0x7fff_ffff;
        if i >= count {
            return (count & !0xff) | 1;
        }
        let list: u32 = m.read(this + 0x78);
        let mat: u32 = m.read(list + 4 * i);
        if mat == 0 {
            return 1;
        }
        let name = pstring_text(m, mat + 0x10);
        let anim = find_by_name(m, this, name);
        if anim == 0 {
            return 0;
        }
        let n = m.read::<u32>(anim + 8) & 0x7fff_ffff;
        m.write(anim + 0x1c, 0u8);
        if frame < n {
            m.write(anim + 0x18, frame);
        }
        (n & !0xff) | 1
    }

    // ---- round 10 ----

    /// `FloatHeap_MakeHeap(first, last, less)` (`0x006c7410`):
    /// `std::_Make_heap` on floats: from the last parent down, each value
    /// is sifted to a leaf and pushed back up (`FloatHeap_PushHeap`).
    /// Returns `eax`: the last parent index (0 after any work).
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_wrap)] // signed indices
    pub fn float_make_heap(h: &mut impl Host, first: u32, last: u32, less: u32) -> u32 {
        let at = |i: i32| first.wrapping_add((i as u32).wrapping_mul(4));
        let n = (last.wrapping_sub(first) as i32) >> 2;
        let mut half = n / 2;
        if half <= 0 {
            return half as u32;
        }
        let mut edx = half * 2 + 2;
        let value = h.scratch() + 0x100;
        while half > 0 {
            let v = rt(h.read(at(half - 1)));
            h.write(value, v);
            half -= 1;
            edx -= 2;
            let mut hole = half;
            let mut child = edx;
            while child < n {
                let a = rt(h.read(at(child)));
                let b = rt(h.read(at(child - 1)));
                if less_than(h, less, a, b) {
                    child -= 1;
                }
                let v = rt(h.read(at(child)));
                h.write(at(hole), v);
                hole = child;
                child = child * 2 + 2;
            }
            if child == n {
                let v = rt(h.read(at(n - 1)));
                h.write(at(hole), v);
                hole = n - 1;
            }
            float_push_heap(h, first, hole as u32, half as u32, value, less);
        }
        half as u32
    }

    /// `FloatSort_Insertion(first, last, less)` (`0x006c7320`):
    /// `std::_Insertion_sort` on floats: a value less than the first moves
    /// the run up by one with `memmove` (bytes unchanged) and goes first;
    /// otherwise it sinks past larger neighbours (moved through
    /// `fld`/`fstp`).
    pub fn float_insertion_sort(h: &mut impl Host, first: u32, last: u32, less: u32) {
        if first == last {
            return;
        }
        let mut cur = first + 4;
        while cur != last {
            let v = rt(h.read(cur));
            let f = rt(h.read(first));
            if less_than(h, less, v, f) {
                let n = cur - first;
                let mut run = vec![0u8; n as usize];
                h.read_bytes(first, &mut run);
                h.write_bytes(first + 4, &run);
                h.write(first, rt(v));
            } else {
                let mut hole = cur;
                let mut prev = cur - 4;
                loop {
                    let p = rt(h.read(prev));
                    if !less_than(h, less, v, p) {
                        break;
                    }
                    let p = rt(h.read(prev));
                    h.write(hole, p);
                    hole = prev;
                    prev -= 4;
                }
                h.write(hole, rt(v));
            }
            cur += 4;
        }
    }

    /// The `PArray` growths `0x0066c700` and `0x0066c690` (`thiscall(array,
    /// capacity)`).
    pub const ARRAY_GROW_3890: u32 = 0x0066_c700;
    pub const ARRAY_GROW_3898: u32 = 0x0066_c690;

    /// `PhyreScene_PushPair3890(this, a, b)` (`0x00656b90`): `a` and `b`
    /// appended at the count `+0x38a0` to the arrays `+0x3894` and
    /// `+0x389c`; when the first array (`+0x3890` capacity, bit 31 a flag)
    /// is full both grow by 0x400. Returns the second growth's `eax`, or
    /// the first array's capacity.
    pub fn scene_push_pair(h: &mut impl Host, this: u32, a: u32, b: u32) -> u32 {
        let n: u32 = h.read(this + 0x38a0);
        let arr: u32 = h.read(this + 0x3894);
        h.write(arr + 4 * n, a);
        let n: u32 = h.read(this + 0x38a0);
        let arr: u32 = h.read(this + 0x389c);
        h.write(arr + 4 * n, b);
        let cap = h.read::<u32>(this + 0x3890) & 0x7fff_ffff;
        let n = h.read::<u32>(this + 0x38a0).wrapping_add(1);
        h.write(this + 0x38a0, n);
        if n < cap {
            return cap;
        }
        h.call_sym(
            ARRAY_GROW_3890,
            Conv::Thiscall(this + 0x3890),
            &[cap + 0x400],
        );
        let cap2 = h.read::<u32>(this + 0x3898) & 0x7fff_ffff;
        h.call_sym(
            ARRAY_GROW_3898,
            Conv::Thiscall(this + 0x3898),
            &[cap2 + 0x400],
        )
    }

    /// The grad-mesh pool's current set (`0x00cdec24`).
    pub const GRAD_MESH_SET: Global<u32> = Global::new(0x00cd_ec24);
    /// The CRT `printf` import slot.
    pub const PRINTF_SLOT: u32 = 0x00b0_c380;

    /// `GetASpareGradMeshInstance(this, &extra)` (`0x006cc980`): the first
    /// free one of the current set's 16 slots (bytes `+0xdc4`, 16 per set)
    /// is taken; `extra` gets its `+0xd44` word and its `+0xcc4` word is
    /// returned. With none free, a message (`GetASpareGradMeshInstance() , Shouldn't
    /// get here, contact cg please`) is printed and 0 returned.
    pub fn get_spare_grad_mesh(h: &mut impl Host, this: u32, out: u32) -> u32 {
        let set = GRAD_MESH_SET.get(h);
        let base = this.wrapping_add(set.wrapping_mul(16));
        for i in 0..16 {
            if h.read::<u8>(base + 0xdc4 + i) == 0 {
                h.write(base + 0xdc4 + i, 1u8);
                let set = GRAD_MESH_SET.get(h);
                let k = set.wrapping_mul(16).wrapping_add(i);
                let extra: u32 = h.read(this.wrapping_add(4 * k) + 0xd44);
                h.write(out, extra);
                let set = GRAD_MESH_SET.get(h);
                let k = set.wrapping_mul(16).wrapping_add(i);
                return h.read(this.wrapping_add(4 * k) + 0xcc4);
            }
        }
        let slot = h.rebase(PRINTF_SLOT);
        let printf: u32 = h.read(slot);
        let msg = h.rebase(0x00b4_97c0);
        h.call(printf, Conv::Cdecl, &[msg]);
        0
    }

    // ---- round 11 ----

    /// `TkMenuGetCurrentPlayerPos` and `TkMenuGetPlayerFromIndex2_008a9b00`.
    pub const MENU_CURRENT_PLAYER_POS: u32 = 0x008a_9870;
    pub const MENU_PLAYER_FROM_INDEX: u32 = 0x008a_9b00;

    /// `graphicGetCurrentFrame()` (`0x008e1c50`): the menu's player at its
    /// current position. Returns its `eax`.
    pub fn get_current_frame(h: &mut impl Host) -> u32 {
        let pos = h.call_sym(MENU_CURRENT_PLAYER_POS, Conv::Cdecl, &[]);
        h.call_sym(MENU_PLAYER_FROM_INDEX, Conv::Cdecl, &[pos])
    }

    /// `TextureAnimationManager_GetInstance` and `TextureAnimationManager_SetFrame`.
    pub const TEX_ANIM_GET_INSTANCE: u32 = 0x006b_02e0;
    pub const TEX_ANIM_SET_FRAME: u32 = 0x006b_42c0;

    /// `graphicTextureAnimationSetFrame(i, frame)` (`0x00643a20`):
    /// `TextureAnimationManager_SetFrame(i, frame, 0)` on the manager.
    pub fn graphic_tex_anim_set_frame(h: &mut impl Host, i: u32, frame: u32) -> u32 {
        let mgr = h.call_sym(TEX_ANIM_GET_INSTANCE, Conv::Cdecl, &[]);
        h.call_sym(TEX_ANIM_SET_FRAME, Conv::Thiscall(mgr), &[i, frame, 0])
    }

    /// `TexAnim_ResetPos` and `tex_anim_pos_set_old`.
    pub const TEX_ANIM_RESET_POS: u32 = 0x0077_fda0;
    pub const TEX_ANIM_POS_SET_OLD: u32 = 0x0078_08f0;

    /// `TexAnim_PosSet(i, which, v)` (`0x0077e9a0`): by `g_ChrTexAnim[i]`'s
    /// format (`+0xd`): old (0) `tex_anim_pos_set_old`, new (1)
    /// `TexAnim_ResetPos` (tail calls: their `eax`); else nothing
    /// (`eax` the format - 1).
    pub fn tex_anim_pos_set(h: &mut impl Host, i: u32, which: u32, v: u32) -> u32 {
        use crate::texanim::bridge::CHR_TEXANIM;
        let e = CHR_TEXANIM.ptr(h).addr.wrapping_add(i.wrapping_mul(0x30));
        #[allow(clippy::cast_sign_loss)] // movsx
        let fmt = i32::from(h.read::<i8>(e + 0xd)) as u32;
        match fmt {
            0 => h.call_sym(TEX_ANIM_POS_SET_OLD, Conv::Cdecl, &[i, which, v]),
            1 => h.call_sym(TEX_ANIM_RESET_POS, Conv::Cdecl, &[i, which, v]),
            _ => fmt.wrapping_sub(1),
        }
    }

    /// The CRT `sprintf` import slot.
    pub const SPRINTF_SLOT: u32 = 0x00b0_c3dc;

    /// `PhyreScene_SetNumberText(this, n)` (`0x0066e5e0`): with `+0xfc00`
    /// set, `+0xfc64 = n` and its decimal text (`sprintf "%d"`) at `+0xfc68`.
    pub fn scene_set_number_text(h: &mut impl Host, scene: u32, n: u32) {
        if h.read::<u8>(scene + 0xfc00) == 0 {
            return;
        }
        h.write(scene + 0xfc64, n);
        let slot = h.rebase(SPRINTF_SLOT);
        let sprintf: u32 = h.read(slot);
        let fmt = h.rebase(0x00b0_f604);
        h.call(sprintf, Conv::Cdecl, &[scene + 0xfc68, fmt, n]);
    }

    /// `TextureAnimationManager_SetPaused(this, i, paused)` (`0x006b3600`):
    /// the animation named by material `i + +8 + +0xc` gets its `+0x1c`
    /// byte.
    pub fn tex_anim_set_paused(m: &mut impl Mem, this: u32, i: u32, paused: u32) {
        use crate::managers::bridge::find_by_name;
        let a: u32 = m.read(this + 0xc);
        let b: u32 = m.read(this + 8);
        let i = i.wrapping_add(a.wrapping_add(b));
        if i >= m.read::<u32>(this + 0x74) & 0x7fff_ffff {
            return;
        }
        let list: u32 = m.read(this + 0x78);
        let mat: u32 = m.read(list + 4 * i);
        if mat == 0 {
            return;
        }
        let name = pstring_text(m, mat + 0x10);
        let anim = find_by_name(m, this, name);
        if anim != 0 {
            #[allow(clippy::cast_possible_truncation)] // the byte argument
            m.write(anim + 0x1c, paused as u8);
        }
    }

    /// `BrokenScreenEffect_GetInstance`.
    pub const BROKEN_SCREEN_GET_INSTANCE: u32 = 0x006d_4de0;

    /// `BrokenScreenEffect_BufferSize(n)` (`0x006393c0`): the vertex bytes
    /// for `n` pieces, `((8n-1)/16 + 5 + (24n-49)/16 + 2*((12n-1)/16) +
    /// (16n-1)/16) * 32` in unsigned arithmetic (after the instance getter).
    pub fn broken_screen_buffer_size(h: &mut impl Host, n: u32) -> u32 {
        h.call_sym(BROKEN_SCREEN_GET_INSTANCE, Conv::Cdecl, &[]);
        let a = n.wrapping_mul(24).wrapping_sub(0x31) >> 4;
        let b = n.wrapping_mul(12).wrapping_sub(1) >> 4;
        let c = n.wrapping_mul(16).wrapping_sub(1) >> 4;
        let d = (n.wrapping_mul(8).wrapping_sub(1) >> 4).wrapping_add(5);
        let sum = a
            .wrapping_add(b.wrapping_mul(2))
            .wrapping_add(c)
            .wrapping_add(d);
        sum << 5
    }

    /// The scene's draw check `0x006721b0` (`thiscall(scene)`).
    pub const SCENE_CHECK_6721B0: u32 = 0x0067_21b0;

    /// `PhyreScene_AddDrawEntry(this, e, kind)` (`0x00656c10`): up to 0xc00
    /// entries each: with `kind`, `e`'s `+0xc` to the list `+0x38cc` (count
    /// `+0xf8cc`); else `e` to `+0x68cc` (count `+0xf8d0`), and a set
    /// `0x006721b0` check sets the byte `+0x10d2c`.
    #[allow(clippy::cast_possible_wrap)] // signed counts
    pub fn scene_add_draw_entry(h: &mut impl Host, scene: u32, e: u32, kind: u32) {
        if kind & 0xff != 0 {
            let n: u32 = h.read(scene + 0xf8cc);
            if (n as i32) < 0xc00 {
                let v: u32 = h.read(e + 0xc);
                h.write(scene.wrapping_add(n.wrapping_mul(4)) + 0x38cc, v);
                h.write(scene + 0xf8cc, n.wrapping_add(1));
            }
            return;
        }
        let n: u32 = h.read(scene + 0xf8d0);
        if (n as i32) >= 0xc00 {
            return;
        }
        h.write(scene.wrapping_add(n.wrapping_mul(4)) + 0x68cc, e);
        let n = h.read::<u32>(scene + 0xf8d0).wrapping_add(1);
        h.write(scene + 0xf8d0, n);
        if h.call_sym(SCENE_CHECK_6721B0, Conv::Thiscall(scene), &[]) != 0 {
            h.write(scene + 0x10d2c, 1u8);
        }
    }

    /// The scene calls of `ShadowManager_ResetSolution`.
    pub const SCENE_UPDATE_SHADOW_CLUSTERS: u32 = 0x0065_7920;
    pub const SCENE_FORCE_SET_SHADOW_SOLUTION: u32 = 0x0065_13f0;

    /// `ShadowManager_ResetSolution(this, keep)` (`0x006ceb10`): the shadow
    /// state reset (`+0x403c` from `0x00c34400`, flags `+0x4030`/`+0x4044`/
    /// `+0x404c`/`+0x4054`, the compare callback `+0x4048` =
    /// `Compute_006cc8b0`, `+0x4058`/`+0x405c` 0); without `keep` also
    /// `+0x4034` = -10, `+0x400c` set and `+0x403c` again. Then the scene's
    /// shadow clusters and `PhyreScene_ForceSetShadowSolution(keep ? 0 :
    /// 2)` (a tail call: its `eax`).
    pub fn shadow_reset_solution(h: &mut impl Host, this: u32, keep: u32) -> u32 {
        let d = rt(h.read(h.rebase(0x00c3_4400)));
        h.write(this + 0x403c, d);
        h.write(this + 0x4030, 0u8);
        h.write(this + 0x4044, 1u8);
        let cb = h.rebase(0x006c_c8b0);
        h.write(this + 0x4048, cb);
        h.write(this + 0x404c, 1u8);
        h.write(this + 0x4054, 0u8);
        h.write(this + 0x4058, 0u32);
        h.write(this + 0x405c, 0u32);
        let arg = if keep != 0 {
            0
        } else {
            h.write(this + 0x404c, 1u8);
            let k = rt(h.read(h.rebase(0x00b3_04fc)));
            h.write(this + 0x4034, k);
            let d = rt(h.read(h.rebase(0x00c3_4400)));
            h.write(this + 0x400c, 1u8);
            h.write(this + 0x403c, d);
            2
        };
        let scene = crate::scene::bridge::SCENE.get(h);
        h.call_sym(SCENE_UPDATE_SHADOW_CLUSTERS, Conv::Thiscall(scene), &[]);
        let scene = crate::scene::bridge::SCENE.get(h);
        h.call_sym(
            SCENE_FORCE_SET_SHADOW_SOLUTION,
            Conv::Thiscall(scene),
            &[arg],
        )
    }

    // ---- round 12 ----

    /// `PhyreFIOS_LoadPrxInProgress()` (`0x006f9ba0`): the PRX loader's
    /// state is 1 (a synchronous load) or 2 (an asynchronous one).
    pub fn prx_in_progress(m: &impl Mem) -> u32 {
        u32::from(matches!(PRX_STATE.get(m), 1 | 2))
    }

    /// `TextureAnimationInfo_update(this, dt)` (`0x006b4450`, slot 1 of
    /// `TextureAnimationInfo_vftable` and `..Char_vftable`): while playing
    /// (byte `+0x1c`), the timer `+0x14` grows by `dt` (stored as a float);
    /// once it reaches the period `+0x10` (an ordered compare) it restarts
    /// at 0 and the frame `+0x18` steps by one modulo the count (`+8`,
    /// bit 31 a flag; `(frame + 1 + count) % count`, unsigned). With a
    /// count of 0 the original faults (`div`); this leaves the frame.
    pub fn tex_anim_info_update(m: &mut impl Mem, this: u32, dt: f32) {
        if m.read::<u8>(this + 0x1c) == 0 {
            return;
        }
        let t = x87::Reg::load(dt).add_m32(m.read(this + 0x14)).store();
        m.write(this + 0x14, t);
        let period: f32 = m.read(this + 0x10);
        let reached = matches!(
            x87::load(period.to_bits()).partial_cmp(&x87::load(t.to_bits())),
            Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal)
        );
        if !reached {
            return;
        }
        m.write(this + 0x14, 0u32);
        let count = m.read::<u32>(this + 8) & 0x7fff_ffff;
        let v = m
            .read::<u32>(this + 0x18)
            .wrapping_add(1)
            .wrapping_add(count);
        if let Some(r) = v.checked_rem(count) {
            m.write(this + 0x18, r);
        }
    }

    /// `TextureAnimationManager_GetByIndexList(this, list, i, absolute)`
    /// (`0x006b2140`): entry `i` of the index list (`+8` count, bit 31 a
    /// flag; `+0xc` the indices), unless -1, plus `+0x10` unless
    /// `absolute`, picks a word of `+0x60` (`+0x5c` count, bit 31 a flag);
    /// 0 for a null list or any index out of range.
    pub fn tex_anim_by_index_list(
        m: &impl Mem,
        this: u32,
        list: u32,
        i: u32,
        absolute: u32,
    ) -> u32 {
        if list == 0 || i >= m.read::<u32>(list + 8) & 0x7fff_ffff {
            return 0;
        }
        let indices: u32 = m.read(list + 0xc);
        let mut k: u32 = m.read(indices.wrapping_add(i.wrapping_mul(4)));
        if k == u32::MAX {
            return 0;
        }
        if absolute == 0 {
            k = k.wrapping_add(m.read(this + 0x10));
        }
        if k >= m.read::<u32>(this + 0x5c) & 0x7fff_ffff {
            return 0;
        }
        let words: u32 = m.read(this + 0x60);
        m.read(words.wrapping_add(k.wrapping_mul(4)))
    }

    /// `tex_anim_no_set_old(i, a, v)` (`0x007807c0`): for `a == 4` and a
    /// loaded `g_ChrTexAnim[i]` (`+0` set), `+8 = v` and the eight old-format
    /// animations of its work buffer (`0x34` bytes each from `+0x400`) get
    /// `+0xc`, `+0x1c`, `+0x20`, `+0x34` and `+0x38` zeroed. Returns its
    /// `eax`: the work buffer then, `i` for an empty entry, and for
    /// `a != 4` the `eax` it was called with, which its one caller
    /// (`tex_anim_no_set`) sets to `v` before the call.
    pub fn tex_anim_no_set_old(m: &mut impl Mem, i: u32, a: u32, v: u32) -> u32 {
        use crate::texanim::bridge::CHR_TEXANIM;
        if a != 4 {
            return v;
        }
        let e = CHR_TEXANIM.ptr(m).addr.wrapping_add(i.wrapping_mul(0x30));
        if m.read::<u32>(e) == 0 {
            return i;
        }
        m.write(e + 8, v);
        let work: u32 = m.read(e + 4);
        for k in 0..8u32 {
            let at = work.wrapping_add(0x400 + 0x34 * k);
            for off in [0xc, 0x1c, 0x20, 0x34, 0x38] {
                m.write(at.wrapping_add(off), 0u32);
            }
        }
        work
    }

    /// `dbgPrintf` and the format `texanim_malloc_memory_set` passes it.
    pub const DBG_PRINTF: u32 = 0x0062_f500;
    pub const MALLOC_MOVE_FORMAT: u32 = 0x00b5_4480;

    /// `texanim_malloc_memory_set(i, delta)` (`0x0077ea10`): prints the
    /// delta, then moves `g_ChrTexAnim[i]`'s work buffer (`+4`) by it.
    /// Returns `i * 0x30` (`eax`).
    pub fn texanim_malloc_memory_set(h: &mut impl Host, i: u32, delta: u32) -> u32 {
        use crate::texanim::bridge::CHR_TEXANIM;
        let fmt = h.rebase(MALLOC_MOVE_FORMAT);
        h.call_sym(DBG_PRINTF, Conv::Cdecl, &[fmt, delta]);
        let off = i.wrapping_mul(0x30);
        let at = CHR_TEXANIM.ptr(h).addr.wrapping_add(off) + 4;
        let v = h.read::<u32>(at).wrapping_add(delta);
        h.write(at, v);
        off
    }

    /// `Sg_SetMuteSound`.
    pub const SG_SET_MUTE_SOUND: u32 = 0x0082_1c60;
    /// The speed control's state (`SpdCtrl_Init`): three words, a byte
    /// flag, a word.
    pub const SPD_CTRL_B4: Global<u32> = Global::new(0x00ce_82b4);
    pub const SPD_CTRL_B8: Global<u32> = Global::new(0x00ce_82b8);
    pub const SPD_CTRL_ENABLED: Global<u8> = Global::new(0x00ce_82bc);
    pub const SPD_CTRL_C0: Global<u32> = Global::new(0x00ce_82c0);

    /// `SpdCtrl_Init()` (`0x006f72f0`): the speed control's state cleared,
    /// the sound unmuted (`Sg_SetMuteSound(0)`), then `+0xc0` cleared again
    /// and the enabled byte set. Returns the mute call's `eax`.
    pub fn spd_ctrl_init(h: &mut impl Host) -> u32 {
        SPD_CTRL_C0.set(h, 0);
        SPD_CTRL_B8.set(h, 0);
        SPD_CTRL_B4.set(h, 0);
        let r = h.call_sym(SG_SET_MUTE_SOUND, Conv::Cdecl, &[0]);
        SPD_CTRL_C0.set(h, 0);
        SPD_CTRL_ENABLED.set(h, 1);
        r
    }

    /// `inputIsPressButton`.
    pub const INPUT_IS_PRESS_BUTTON: u32 = 0x0063_0cf0;
    /// `CheckAutobtlKey`'s and `CheckInvincibleKey`'s flags and buttons.
    pub const AUTOBTL_KEY: Global<u32> = Global::new(0x00ce_82c8);
    pub const INVINCIBLE_KEY: Global<u32> = Global::new(0x00ce_82cc);
    pub const AUTOBTL_BUTTON: u32 = 0x2_0000;
    pub const INVINCIBLE_BUTTON: u32 = 0x20_0000;

    /// `CheckAutobtlKey()` (`0x006f7580`) and `CheckInvincibleKey()`
    /// (`0x006f76c0`): the flag is cleared, then set (and 1 returned)
    /// while `button` is pressed; else the flag (0).
    pub fn check_key(h: &mut impl Host, flag: Global<u32>, button: u32) -> u32 {
        flag.set(h, 0);
        if h.call_sym(INPUT_IS_PRESS_BUTTON, Conv::Cdecl, &[button]) != 0 {
            flag.set(h, 1);
            return 1;
        }
        flag.get(h)
    }

    /// `setLuluODKeyboardInput(left, right)` (`0x00645eb0`): with exactly
    /// one of buttons 0x8000 (to `*left`) and 0x2000 (to `*right`)
    /// pressed, that word becomes 1.
    pub fn set_lulu_od_keyboard_input(h: &mut impl Host, left: u32, right: u32) {
        let a = h.call_sym(INPUT_IS_PRESS_BUTTON, Conv::Cdecl, &[0x8000]) != 0;
        let b = h.call_sym(INPUT_IS_PRESS_BUTTON, Conv::Cdecl, &[0x2000]) != 0;
        match (a, b) {
            (true, false) => h.write(left, 1u32),
            (false, true) => h.write(right, 1u32),
            _ => {}
        }
    }

    /// `PhyreScene_GetSplitScreenStat`, `..SetSplitScreenStat`,
    /// `..SetSplitScreenType`.
    pub const SCENE_GET_SPLIT_SCREEN_STAT: u32 = 0x0065_17d0;
    pub const SCENE_SET_SPLIT_SCREEN_STAT: u32 = 0x0065_4550;
    pub const SCENE_SET_SPLIT_SCREEN_TYPE: u32 = 0x0065_4570;

    /// `SplitScreenStart(kind)` (`0x00638d40`): when the scene is not split
    /// yet, it becomes split (stat 1) of type 1 for `kind == 1`, else 0.
    /// Returns the last call's `eax`.
    pub fn split_screen_start(h: &mut impl Host, kind: u32) -> u32 {
        use crate::scene::bridge::SCENE;
        let scene = SCENE.get(h);
        let stat = h.call_sym(SCENE_GET_SPLIT_SCREEN_STAT, Conv::Thiscall(scene), &[]);
        if stat != 0 {
            return stat;
        }
        let scene = SCENE.get(h);
        h.call_sym(SCENE_SET_SPLIT_SCREEN_STAT, Conv::Thiscall(scene), &[1]);
        let scene = SCENE.get(h);
        h.call_sym(
            SCENE_SET_SPLIT_SCREEN_TYPE,
            Conv::Thiscall(scene),
            &[u32::from(kind == 1)],
        )
    }

    /// `PhyreScene_SetByte03`.
    pub const SCENE_SET_BYTE_03: u32 = 0x0066_d1b0;

    /// `graphicMagic0146SetKey(v)` (`0x00641e40`): the scene's byte `+3`
    /// (`PhyreScene_SetByte03`) and `g_GraphicLevelFilter` get `v`'s low
    /// byte. Returns the call's `eax`.
    pub fn magic_0146_set_key(h: &mut impl Host, v: u32) -> u32 {
        use crate::scene::bridge::SCENE;
        let scene = SCENE.get(h);
        let r = h.call_sym(SCENE_SET_BYTE_03, Conv::Thiscall(scene), &[v]);
        #[allow(clippy::cast_possible_truncation)] // the byte store
        crate::vfx::bridge::LEVEL_FILTER.set(h, v as u8);
        r
    }

    /// `g_LoadingScreen` and its `setParameterManually` and `Reset_006e4fd0`.
    pub const LOADING_SCREEN: Global<u32> = Global::new(0x00ce_517c);
    pub const LOADING_SCREEN_SET_PARAMETER: u32 = 0x006e_4ff0;
    pub const LOADING_SCREEN_RESET: u32 = 0x006e_4fd0;

    /// `graphicResetLoadingScreen()` (`0x00642c80`): by the loading
    /// screen's state (`+0x10`): 3 becomes 1 (`setParameterManually(null,
    /// &1, null)`), 0 resets it; others stay.
    pub fn reset_loading_screen(h: &mut impl Host) {
        let ls = LOADING_SCREEN.get(h);
        match h.read::<u32>(ls + 0x10) {
            3 => {
                let one = h.scratch();
                h.write(one, 1u32);
                h.call_sym(
                    LOADING_SCREEN_SET_PARAMETER,
                    Conv::Thiscall(ls),
                    &[0, one, 0],
                );
            }
            0 => {
                h.call_sym(LOADING_SCREEN_RESET, Conv::Thiscall(ls), &[]);
            }
            _ => {}
        }
    }

    /// `PostProcessManager_renderScreenFade` and the byte it gets last.
    pub const POST_PROCESS_RENDER_SCREEN_FADE: u32 = 0x0069_7490;
    pub const SCREEN_FADE_BYTE: Global<u8> = Global::new(0x00cc_caa4);

    /// `ScreenFadeDelegations_processRenderDelegation(d)` (`0x006ae5b0`):
    /// for a delegation `d` (words `+0..+8`, floats `+0xc..+0x18`, a word
    /// `+0x1c`), unless the post-process's colour is locked (byte
    /// `+0x123a0`): `+0x1c` to its `+0x1239c` and the four floats (through
    /// the x87) to `+0x1238c..+0x12398`; then
    /// `renderScreenFade(d[0], d[1], d[2], g_ScreenFadeByte)`. Returns
    /// what `renderScreenFade` returns (its eax), or 0 (`d` itself) for a
    /// null `d`.
    pub fn screen_fade_process(h: &mut impl Host, d: u32) -> u32 {
        use crate::managers::bridge::POST_PROCESS;
        if d == 0 {
            return 0;
        }
        let mut floats = [0u32; 4];
        for (k, f) in (0u32..).zip(floats.iter_mut()) {
            *f = rt(h.read(d + 0xc + 4 * k));
        }
        let (a, b, c, last): (u32, u32, u32, u32) =
            (h.read(d), h.read(d + 4), h.read(d + 8), h.read(d + 0x1c));
        let pp = POST_PROCESS.get(h);
        if h.read::<u8>(pp + 0x123a0) == 0 {
            h.write(pp + 0x1239c, last);
        }
        let pp = POST_PROCESS.get(h);
        if h.read::<u8>(pp + 0x123a0) == 0 {
            for (k, f) in (0u32..).zip(floats) {
                h.write(pp + 0x1238c + 4 * k, f);
            }
        }
        let byte = u32::from(SCREEN_FADE_BYTE.get(h));
        let pp = POST_PROCESS.get(h);
        h.call_sym(
            POST_PROCESS_RENDER_SCREEN_FADE,
            Conv::Thiscall(pp),
            &[a, b, c, byte],
        )
    }

    // ---- round 13 ----

    /// `ShadowManager_AverageCasterValue(this)` (`0x006ccad0`, fastcall):
    /// a float of the shadow casters (`mesh->+4->[0]->+4` then `+0x24`)
    /// in the 64 slots (`+0xde8` meshes, `+0xfe8` and `+0x10e8` flags
    /// that must be 1, `+0x2ba8` kinds, 12 bytes each). The slot
    /// `+0x4010 * 8 + +0x4014`, when both are non-negative, gives its own
    /// value if its mesh is set and both its flags are 1 (0 for an empty
    /// mesh); else the mean of the `'c'` slots, or failing those of the
    /// `'n'` slots (with `+0x4030` set, only those the callback `+0x4048`
    /// accepts for the word `+0x2ea8`), each sum and the mean stored as
    /// floats. 0 when nothing counts.
    pub fn shadow_average_caster_value<H: Host>(h: &mut H, this: u32) -> f32 {
        let row: u32 = h.read(this + 0x4010);
        let col: u32 = h.read(this + 0x4014);
        #[allow(clippy::cast_possible_wrap)] // `js`
        if (row as i32) < 0 || (col as i32) < 0 {
            return 0.0;
        }
        let value = |h: &H, mesh: u32| -> f32 {
            let a: u32 = h.read(mesh + 4);
            let b: u32 = h.read(a);
            let c: u32 = h.read(b + 4);
            h.read(c + 0x24)
        };
        let count_of = |h: &H, mesh: u32| h.read::<u32>(mesh) & 0x7fff_ffff;
        let slot = col.wrapping_add(row.wrapping_mul(8)).wrapping_mul(4);
        let mesh: u32 = h.read(this.wrapping_add(slot) + 0xde8);
        if mesh != 0
            && h.read::<u32>(this.wrapping_add(slot) + 0xfe8) == 1
            && h.read::<u32>(this.wrapping_add(slot) + 0x10e8) == 1
        {
            if count_of(h, mesh) == 0 {
                return 0.0;
            }
            return x87::round_trip(value(h, mesh));
        }
        for kind in *b"cn" {
            let mut sum = 0f32;
            let mut n = 0u32;
            for i in 0..64u32 {
                let mesh: u32 = h.read(this + 0xde8 + 4 * i);
                if mesh == 0
                    || h.read::<u32>(this + 0xfe8 + 4 * i) != 1
                    || h.read::<u32>(this + 0x10e8 + 4 * i) != 1
                    || h.read::<u8>(this + 0x2ba8 + 0xc * i) != kind
                {
                    continue;
                }
                if kind == b'n' && h.read::<u8>(this + 0x4030) != 0 {
                    let cb: u32 = h.read(this + 0x4048);
                    let arg: u32 = h.read(this + 0x2ea8 + 4 * i);
                    #[allow(clippy::cast_possible_truncation)] // `test al, al`
                    let accepted = h.call(cb, Conv::Cdecl, &[arg]) as u8;
                    if accepted == 0 {
                        continue;
                    }
                }
                if count_of(h, mesh) == 0 {
                    continue;
                }
                sum = x87::Reg::load(value(h, mesh)).add_m32(sum).store();
                n += 1;
            }
            if n != 0 {
                #[allow(clippy::cast_precision_loss)] // at most 64
                let d = n as f32;
                return x87::Reg::load(sum).div_m32(d).store();
            }
        }
        0.0
    }

    /// `PhyreScene_PushMeshMatrix`: `thiscall(scene, mesh, matrix)`.
    pub const SCENE_PUSH_MESH_MATRIX: u32 = 0x0065_6780;

    /// `graphicAddMeshMatrix(list, matrix, id)` (`0x00639170`): for each
    /// mesh instance of `list` (`+0` count, bit 31 a flag; `+4` the
    /// array), each segment of its mesh (`*inst`: count, `+4` segments of
    /// `0x6c` bytes, `+0x18` the id): with `id == -1` the instance's
    /// matrix is pushed once per segment; else at the first segment whose
    /// id matches it is pushed once and the walk ends.
    pub fn add_mesh_matrix(h: &mut impl Host, list: u32, matrix: u32, id: u32) {
        use crate::scene::bridge::SCENE;
        if list == 0 {
            return;
        }
        let mut i = 0u32;
        while i < h.read::<u32>(list) & 0x7fff_ffff {
            let arr: u32 = h.read(list + 4);
            let inst: u32 = h.read(arr.wrapping_add(4 * i));
            let mesh: u32 = h.read(inst);
            let n = h.read::<u32>(mesh) & 0x7fff_ffff;
            for k in 0..n {
                let segs: u32 = h.read(mesh + 4);
                let sid: u32 = h.read(segs.wrapping_add(0x6c * k) + 0x18);
                if id == u32::MAX || id == sid {
                    let arr: u32 = h.read(list + 4);
                    let inst: u32 = h.read(arr.wrapping_add(4 * i));
                    let scene = SCENE.get(h);
                    h.call_sym(
                        SCENE_PUSH_MESH_MATRIX,
                        Conv::Thiscall(scene),
                        &[inst, matrix],
                    );
                    if id != u32::MAX {
                        return;
                    }
                }
            }
            i += 1;
        }
    }

    /// `TextureAnimationManager_FindMaterialIndex`,
    /// `PhyreScene_getCurrentLevelName`, and the message
    /// `graphicSetTextureAnimationFrameByName` prints.
    pub const TEX_ANIM_FIND_MATERIAL_INDEX: u32 = 0x006b_20a0;
    pub const SCENE_GET_CURRENT_LEVEL_NAME: u32 = 0x0065_de70;
    pub const MSG_TEX_ANIM_NAME: u32 = 0x00b4_1700;

    /// `graphicSetTextureAnimationFrameByName(frame, name)` (`0x00643a40`):
    /// the material named `name` gets `frame` (`SetFrame(i, frame, 1)`);
    /// 1 when set. When it is found but not set, prints the level and the
    /// name to `stdout`; 0.
    pub fn tex_anim_set_frame_by_name(h: &mut impl Host, frame: u32, name: u32) -> u32 {
        use crate::managers::bridge::{FPRINTF_SLOT, IOB_FUNC_SLOT, call_import};
        use crate::scene::bridge::SCENE;
        let mgr = h.call_sym(TEX_ANIM_GET_INSTANCE, Conv::Cdecl, &[]);
        let i = h.call_sym(TEX_ANIM_FIND_MATERIAL_INDEX, Conv::Thiscall(mgr), &[name]);
        #[allow(clippy::cast_possible_wrap)] // `js`
        if (i as i32) < 0 {
            return 0;
        }
        let mgr = h.call_sym(TEX_ANIM_GET_INSTANCE, Conv::Cdecl, &[]);
        if h.call_sym(TEX_ANIM_SET_FRAME, Conv::Thiscall(mgr), &[i, frame, 1]) & 0xff != 0 {
            return 1;
        }
        let scene = SCENE.get(h);
        let level = h.call_sym(SCENE_GET_CURRENT_LEVEL_NAME, Conv::Thiscall(scene), &[]);
        let msg = h.rebase(MSG_TEX_ANIM_NAME);
        let iob = call_import(h, IOB_FUNC_SLOT, &[]);
        call_import(h, FPRINTF_SLOT, &[iob.wrapping_add(0x20), msg, level, name]);
        0
    }

    /// `graphicSetColourPair_00643b30(r, g, b, r2, g2, b2, second)`:
    /// `PhyreScene_SetColourPair` on the scene with `second != 0`. Returns
    /// that flag (`eax`, which the callee leaves).
    pub fn graphic_set_colour_pair(h: &mut impl Host, c: [f32; 6], second: u32) -> u32 {
        use crate::scene::bridge::SCENE;
        let flag = u32::from(second != 0);
        let scene = SCENE.get(h);
        crate::state::bridge::scene_set_colour_pair(h, scene, c, flag);
        flag
    }

    // ---- round 15 ----

    /// `Ch_GetChrRenderInstance` and the bounds' starting values (the
    /// `f32`s `16777216` and `-16777216`).
    pub const CH_GET_CHR_RENDER_INSTANCE: u32 = 0x0082_6b70;
    pub const BOUNDS_START_MIN: u32 = 0x00b4_1da0;
    pub const BOUNDS_START_MAX: u32 = 0x00b4_1db4;

    /// `graphicCharacterInstanceGetBoundingBox(chr, max, min)`
    /// (`0x0063a2b0`): over the character's mesh instances (`+0x1c` their
    /// bounds: the corner `+0..+8`, the extent `+0x10..+0x18`), the largest
    /// `corner + extent` (stored as a float) and the smallest corner per
    /// axis, from `-16777216` and `16777216`; ordered compares (a NaN never
    /// wins). Nothing without a render instance.
    pub fn character_bounding_box(h: &mut impl Host, chr: u32, max: u32, min: u32) {
        let list = h.call_sym(CH_GET_CHR_RENDER_INSTANCE, Conv::Cdecl, &[chr]);
        if list == 0 {
            return;
        }
        let lo = rt(h.read(h.rebase(BOUNDS_START_MIN)));
        for k in [8, 4, 0] {
            h.write(min + k, lo);
        }
        let hi = rt(h.read(h.rebase(BOUNDS_START_MAX)));
        for k in [8, 4, 0] {
            h.write(max + k, hi);
        }
        let mut i = 0;
        while i < h.read::<u32>(list) & 0x7fff_ffff {
            for c in 0..3u32 {
                let arr: u32 = h.read(list + 4);
                let inst: u32 = h.read(arr.wrapping_add(4 * i));
                let b: u32 = h.read(inst + 0x1c);
                // the sum of the copies (each a float store), stored
                let s = x87::store(x87::add(
                    x87::load(rt(h.read(b + 4 * c))),
                    x87::load(rt(h.read(b + 0x10 + 4 * c))),
                ));
                if x87::load(s) > x87::load(h.read(max + 4 * c)) {
                    let s = x87::store(x87::add(
                        x87::load(rt(h.read(b + 4 * c))),
                        x87::load(rt(h.read(b + 0x10 + 4 * c))),
                    ));
                    h.write(max + 4 * c, s);
                }
                let arr: u32 = h.read(list + 4);
                let inst: u32 = h.read(arr.wrapping_add(4 * i));
                let b: u32 = h.read(inst + 0x1c);
                let corner = rt(h.read(b + 4 * c));
                if x87::load(corner) < x87::load(h.read(min + 4 * c)) {
                    let corner = rt(h.read(b + 4 * c));
                    h.write(min + 4 * c, corner);
                }
            }
            i += 1;
        }
    }

    /// `sceVu0InversMatrix4x4(dst, m)` and `PMatrix4_toWorldMatrix3x4(dst,
    /// m)` (`thiscall`).
    pub const VU0_INVERSE_MATRIX: u32 = 0x006e_d460;
    pub const TO_WORLD_MATRIX_3X4: u32 = 0x0045_1190;

    /// `SplitScreenSetCamera(m)` (`0x00638aa0`): the inverse of the 4x4
    /// `m` (`sceVu0InversMatrix4x4` on a copy) with the signs of elements
    /// 0, 1, 6, 10, 12 and 13 flipped (4, 5, 8 and 9 are flipped twice), as
    /// a 3x4 world matrix (`PMatrix4_toWorldMatrix3x4`, first of the
    /// identity, then of it) into the scene's `+0x10d94..+0x10dc0`. The
    /// original's locals live in [`Host::scratch`].
    pub fn split_screen_set_camera(h: &mut impl Host, m: u32) {
        let s = h.scratch();
        let (inv, ident, out) = (s, s + 0x40, s + 0x80);
        for k in 0..16 {
            let v = rt(h.read(m + 4 * k));
            h.write(inv + 4 * k, v);
        }
        h.call_sym(VU0_INVERSE_MATRIX, Conv::Cdecl, &[inv, inv]);
        // fld; fchs; fstp, in the original's order
        for k in [0u32, 1, 4, 5, 8, 9, 12, 13, 4, 5, 6, 8, 9, 10] {
            let v = rt(h.read(inv + 4 * k)) ^ 0x8000_0000;
            h.write(inv + 4 * k, v);
        }
        for k in 0..16 {
            let one = if k % 5 == 0 { 1f32.to_bits() } else { 0 };
            h.write(ident + 4 * k, one);
        }
        h.call_sym(TO_WORLD_MATRIX_3X4, Conv::Thiscall(out), &[ident]);
        h.call_sym(TO_WORLD_MATRIX_3X4, Conv::Thiscall(out), &[inv]);
        let scene = crate::scene::bridge::SCENE.get(h);
        for k in 0..12 {
            let v = rt(h.read(out + 4 * k));
            h.write(scene + 0x10d94 + 4 * k, v);
        }
    }

    // ---- round 16 ----

    /// `g_GraphicAbmap` (the sphere grid's render object).
    pub const ABMAP: Global<u32> = Global::new(0x00cc_c838);

    /// `graphicAbmapResetSegments()` (`0x006390c0`, which jumps to the
    /// manager's body at `0x006853d0`): by the state `+4` (signed): 1
    /// resets the render data at `+0xb0`, `+0xb4`, `+0xbc`, `+0xb8`,
    /// `+0xc4`, `+0xc0`, 0 or below those at `+0x98`, `+0x9c`, `+0xa4`,
    /// `+0xac`, `+0xa0`, `+0xa8`, 2 and above none: each segment (`0x6c`
    /// bytes from `+0x94`, `+0x90` of them, signed) gets `+4` and `+8`
    /// zeroed.
    #[allow(clippy::cast_possible_wrap)] // signed counts
    pub fn abmap_reset_segments(m: &mut impl Mem) {
        let abmap = ABMAP.get(m);
        if abmap == 0 {
            return;
        }
        let state = m.read::<u32>(abmap + 4) as i32;
        let offsets: [u32; 6] = match state {
            2.. => return,
            1 => [0xb0, 0xb4, 0xbc, 0xb8, 0xc4, 0xc0],
            _ => [0x98, 0x9c, 0xa4, 0xac, 0xa0, 0xa8],
        };
        for off in offsets {
            let mut i = 0u32;
            loop {
                let rd: u32 = m.read(abmap + off);
                if (i as i32) >= m.read::<u32>(rd + 0x90) as i32 {
                    break;
                }
                let seg = |m: &mut _| -> u32 {
                    let rd: u32 = Mem::read(m, abmap + off);
                    let segs: u32 = Mem::read(m, rd + 0x94);
                    segs.wrapping_add(0x6c * i)
                };
                let at = seg(m);
                m.write(at + 4, 0u32);
                let at = seg(m);
                m.write(at + 8, 0u32);
                i += 1;
            }
        }
    }

    /// `Phyre_CharacterLighting_GetInstance`, `..._setLightMatrix`, the
    /// `_CIsqrt` import thunk and the `0.0001` (`f64`) below which a
    /// direction is left unnormalised.
    pub const LIGHTING_GET_INSTANCE: u32 = 0x006a_6e30;
    pub const LIGHTING_SET_LIGHT_MATRIX: u32 = 0x006a_abf0;
    pub const CI_SQRT: u32 = 0x0094_97b8;
    pub const LIGHT_MIN_LENGTH2: u32 = 0x00b3_eb50;

    /// `graphicCharacterLightingSetLightMatrix(list, dirs, colours)`
    /// (`0x0063cb80`): four lights (`dirs`: x, y, z, w; `colours`: four
    /// words each, 16-byte rows) as two 4x4 matrices with one light per
    /// column: the directions normalised when their squared length (each
    /// partial sum stored as a float) is above `0.0001` (`1 / sqrt`, both
    /// stored), `w` kept; the colours as they are. Then
    /// `setLightMatrix(inst, dirs, colours)` on the lighting for every
    /// instance of `list`. The matrices live in [`Host::scratch`].
    pub fn set_light_matrix(h: &mut impl Host, list: u32, dirs: u32, colours: u32) {
        if list == 0 {
            return;
        }
        let a = h.scratch();
        let b = a + 0x40;
        let min = f64::from_bits(h.read(h.rebase(LIGHT_MIN_LENGTH2)));
        let sqrt = h.rebase(CI_SQRT);
        for k in 0..4u32 {
            for j in 0..4u32 {
                let c = rt(h.read(colours + 0x10 * k + 4 * j));
                h.write(b + 0x10 * j + 4 * k, c);
            }
            let d = dirs + 0x10 * k;
            let mut v = [rt(h.read(d)), rt(h.read(d + 4)), rt(h.read(d + 8))];
            let [x, y, z] = v.map(x87::load);
            let xx = x87::store(x87::mul(x, x));
            let s = x87::store(x87::add(x87::load(xx), x87::mul(y, y)));
            let len2 = x87::store(x87::add(x87::load(s), x87::mul(z, z)));
            if x87::load(len2) > min {
                let r = h.call_intrinsic(sqrt, x87::load(len2));
                let inv = x87::load(x87::store(x87::div(1.0, x87::load(r.to_bits()))));
                v = [
                    x87::store(x87::mul(x, inv)),
                    x87::store(x87::mul(y, inv)),
                    x87::store(x87::mul(inv, z)),
                ];
            }
            let w = rt(h.read(d + 0xc));
            for (j, val) in (0u32..).zip([v[0], v[1], v[2], w]) {
                h.write(a + 0x10 * j + 4 * k, val);
            }
        }
        let mut i = 0;
        while i < h.read::<u32>(list) & 0x7fff_ffff {
            let arr: u32 = h.read(list + 4);
            let inst: u32 = h.read(arr.wrapping_add(4 * i));
            let lighting = h.call_sym(LIGHTING_GET_INSTANCE, Conv::Cdecl, &[]);
            h.call_sym(
                LIGHTING_SET_LIGHT_MATRIX,
                Conv::Thiscall(lighting),
                &[inst, a, b],
            );
            i += 1;
        }
    }

    // ---- round 17 ----

    /// `PhyreScene_getCurrentLevelNameHash`, the lighting's
    /// `setShadeCoeff` and `resetShadeCoeff`, the tweak utility's getter
    /// and `setShadeCoeff_dbgHook`.
    pub const SCENE_GET_LEVEL_HASH: u32 = 0x0065_de90;
    pub const LIGHTING_SET_SHADE_COEFF: u32 = 0x006a_aef0;
    pub const LIGHTING_RESET_SHADE_COEFF: u32 = 0x006a_afa0;
    pub const LIGHTING_TWEAK_GET_INSTANCE: u32 = 0x006a_6e40;
    pub const LIGHTING_TWEAK_SET_SHADE_COEFF: u32 = 0x006a_afc0;
    /// The levels whose characters get a shade coefficient of 1.
    pub const FLAT_SHADE_LEVELS: [u32; 3] = [0x226d, 0x1739, 0x869];

    /// `graphicCharacterLightingSetShadeCoeff_debug(list)` (`0x0063cec0`):
    /// each instance's shade coefficient: 1 on three levels
    /// ([`FLAT_SHADE_LEVELS`], by the current level hash), else the
    /// default (`resetShadeCoeff`); then the tweak utility's debug hook
    /// `(inst, 0.0, 0)`.
    pub fn set_shade_coeff_debug(h: &mut impl Host, list: u32) {
        use crate::scene::bridge::SCENE;
        if list == 0 {
            return;
        }
        let scene = SCENE.get(h);
        let hash = h.call_sym(SCENE_GET_LEVEL_HASH, Conv::Thiscall(scene), &[]);
        let mut i = 0;
        while i < h.read::<u32>(list) & 0x7fff_ffff {
            let arr: u32 = h.read(list + 4);
            let inst: u32 = h.read(arr.wrapping_add(4 * i));
            let lighting = h.call_sym(LIGHTING_GET_INSTANCE, Conv::Cdecl, &[]);
            if FLAT_SHADE_LEVELS.contains(&hash) {
                h.call_sym(
                    LIGHTING_SET_SHADE_COEFF,
                    Conv::Thiscall(lighting),
                    &[inst, 1f32.to_bits()],
                );
            } else {
                h.call_sym(
                    LIGHTING_RESET_SHADE_COEFF,
                    Conv::Thiscall(lighting),
                    &[inst],
                );
            }
            let tweak = h.call_sym(LIGHTING_TWEAK_GET_INSTANCE, Conv::Cdecl, &[]);
            h.call_sym(
                LIGHTING_TWEAK_SET_SHADE_COEFF,
                Conv::Thiscall(tweak),
                &[inst, 0, 0],
            );
            i += 1;
        }
    }

    // ---- round 18 ----

    /// `SpecularMapParamsManager_AddSpecularEvent` and
    /// `SpecularMapParamsManager_UpdateParams_006c6c30` (`thiscall`, ten
    /// words, `this` unused).
    pub const SPECULAR_ADD_EVENT: u32 = 0x006c_56f0;
    pub const SPECULAR_UPDATE_PARAMS: u32 = 0x006c_6c30;

    /// `SpecularMapParamsManager_SetParams(this, id, a, f0, f1, f2, b, g0,
    /// g1, g2, g3)` (`0x006c7090`): unless the frame is skipped, an `id`
    /// not among the four slots (`+0`) takes the first empty one (its flag
    /// `+0x5a0` set) and gets a specular event (`AddSpecularEvent(id)`,
    /// even when no slot was free); then `UpdateParams` with the same
    /// words, the seven floats through the x87.
    pub fn specular_set_params(h: &mut impl Host, this: u32, p: [u32; 10]) {
        use crate::state::bridge::SKIP_FRAME;
        if SKIP_FRAME.get(h) != 0 {
            return;
        }
        let id = p[0];
        if !(0..4u32).any(|i| h.read::<u32>(this + 4 * i) == id) {
            if let Some(i) = (0..4u32).find(|&i| h.read::<u32>(this + 4 * i) == 0) {
                h.write(this + 4 * i, id);
                h.write(this + 0x5a0 + 4 * i, 1u32);
            }
            h.call_sym(SPECULAR_ADD_EVENT, Conv::Thiscall(this), &[id]);
        }
        let mut args = p;
        for k in [2, 3, 4, 6, 7, 8, 9] {
            args[k] = rt(args[k]);
        }
        h.call_sym(SPECULAR_UPDATE_PARAMS, Conv::Thiscall(this), &args);
    }

    // ---- round 19 ----

    /// `PMatrix4_TransformPoint_004c9cb0(m, out, p)` (`thiscall`): `out`
    /// = the point `p` (x, y, z, 1) times the 4x4 `m`.
    pub const TRANSFORM_POINT: u32 = 0x004c_9cb0;

    /// How a box's eight clip outcodes combine.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum BoxTest {
        /// `BoundingBox_IsVisible_00663a30`: AND (no plane has every
        /// corner outside).
        Visible,
        /// `BoundingBox_IsInside_006d27e0`: OR (every corner inside).
        Inside,
    }

    /// `BoundingBox_IsVisible_00663a30(box, m)` and
    /// `BoundingBox_IsInside_006d27e0(box, m)` (`thiscall`, `ret 4`): the
    /// box (corner `+0..+8`, extent `+0x10..+0x18`) in clip space by the
    /// 4x4 `m`: the corner through `PMatrix4_TransformPoint` (`t`), the
    /// extent's axes as `ext.x * row 0` (`a`), `ext.y * row 1` (`b`),
    /// `ext.z * row 2` (`c`), and the eight corners `t`, `t+a`, `t+b`,
    /// `t+c`, `(t+a)+b`, `(t+a)+c`, `(t+b)+c`, `((t+a)+b)+c`, every product
    /// and sum stored as a float. Their `ClipOutcode`s combined by `test`;
    /// 1 when that is 0. The original's locals live in [`Host::scratch`].
    pub fn box_clip_test(h: &mut impl Host, bx: u32, m: u32, test: BoxTest) -> u32 {
        let st = |x: f64| x87::load(x87::store(x));
        let ext: [f64; 3] = std::array::from_fn(|k| {
            #[allow(clippy::cast_possible_truncation)] // 0..3
            let k = k as u32;
            x87::load(rt(h.read(bx + 0x10 + 4 * k)))
        });
        let mut rows = [[0f64; 4]; 3];
        for (r, out) in (0u32..).zip(rows.iter_mut()) {
            for (k, v) in (0u32..).zip(out.iter_mut()) {
                *v = st(x87::mul(
                    ext[r as usize],
                    x87::load(h.read(m + 0x10 * r + 4 * k)),
                ));
            }
        }
        let [a, b, c] = rows;
        let s = h.scratch();
        let (centre, tp) = (s, s + 0x10);
        for k in 0..3 {
            let v = rt(h.read(bx + 4 * k));
            h.write(centre + 4 * k, v);
        }
        h.call_sym(TRANSFORM_POINT, Conv::Thiscall(m), &[tp, centre]);
        let t: [f64; 4] = std::array::from_fn(|k| {
            #[allow(clippy::cast_possible_truncation)] // 0..4
            let k = k as u32;
            x87::load(h.read(tp + 4 * k))
        });
        let add = |p: [f64; 4], q: [f64; 4]| -> [f64; 4] {
            std::array::from_fn(|k| st(x87::add(p[k], q[k])))
        };
        let ta = add(t, a);
        let tb = add(t, b);
        let tab = add(ta, b);
        // in the original's order of outcodes
        let corners = [
            add(tab, c),
            add(tb, c),
            add(ta, c),
            add(t, c),
            tab,
            tb,
            ta,
            t,
        ];
        let at = s + 0x20;
        let mut acc = match test {
            BoxTest::Visible => u32::MAX,
            BoxTest::Inside => 0,
        };
        for p in corners {
            // what the original's four stores and loads of the corner
            // give `ClipOutcode` (the slot is written once, below)
            let f = |v: f64| x87::load(x87::store(x87::load(x87::store(v))));
            let code = outcode_f64([f(p[0]), f(p[1]), f(p[2]), f(p[3])]);
            acc = match test {
                BoxTest::Visible => acc & code,
                BoxTest::Inside => acc | code,
            };
        }
        // the slot holds the last corner (`t`), as the loop left it
        h.write(at, t.map(x87::store));
        u32::from(acc == 0)
    }

    /// `SpecularMapParamsManager_GetInstance`.
    pub const SPECULAR_GET_INSTANCE: u32 = 0x006c_57e0;

    /// `graphicSetSpecularMapParamsEx(id, a, f0, f1, f2, b, g0, g1, g2,
    /// g3)` (`0x006439b0`): [`specular_set_params`] on the manager.
    pub fn graphic_set_specular_params_ex(h: &mut impl Host, p: [u32; 10]) {
        let mgr = h.call_sym(SPECULAR_GET_INSTANCE, Conv::Cdecl, &[]);
        specular_set_params(h, mgr, p);
    }

    // ---- round 20 ----

    /// `PMatrix4_RowTimes_004c9c20(m, out, v)` (`thiscall`): `out` = the
    /// row vector `v` (4 floats) times the 4x4 `m`.
    pub const ROW_TIMES: u32 = 0x004c_9c20;
    /// The `4/3` (`f32`) and the `0.33333337` (`f64`) of the screen
    /// adjustment.
    pub const SCREEN_ADJUST_ASPECT: u32 = 0x00b4_3d34;
    pub const SCREEN_ADJUST_THIRD: u32 = 0x00b4_3d40;

    /// `PhyreScene_GetScreenAdjustedView_00651650(scene, out)`
    /// (`0x00651650`, `thiscall`, `ret 4`): `out` = the camera's 4x4 at
    /// `*(scene +0xdc) +0x34` times `[1 0 0 0; 0 4/3 0 0; 0 0 1 0; 0 d 0
    /// 1]`, `d = 0.33333337 - 2 * (scene +0xf9c0 + +0xf9bc)` (stored as a
    /// float). The adjustment is built in `out` itself, each row product
    /// (`PMatrix4_RowTimes`, bottom row first) goes to a temporary in
    /// [`Host::scratch`], then all four are copied over it. Returns `out`.
    pub fn scene_screen_adjusted_view(h: &mut impl Host, scene: u32, out: u32) -> u32 {
        let k = rt(h.read(h.rebase(SCREEN_ADJUST_ASPECT)));
        let third = f64::from_bits(h.read(h.rebase(SCREEN_ADJUST_THIRD)));
        let a = x87::load(h.read(scene + 0xf9c0));
        let s = x87::add(a, x87::load(h.read(scene + 0xf9bc)));
        let d = x87::store(x87::sub(third, x87::add(s, s)));
        let one = 1f32.to_bits();
        let p = [one, 0, 0, 0, 0, k, 0, 0, 0, 0, one, 0, 0, d, 0, one];
        for (i, v) in (0u32..).zip(p) {
            h.write(out + 4 * i, v);
        }
        let view = h.read::<u32>(scene + 0xdc).wrapping_add(0x34);
        let tmp = h.scratch();
        for r in (0..4u32).rev() {
            h.call_sym(
                ROW_TIMES,
                Conv::Thiscall(out),
                &[tmp + 0x10 * r, view + 0x10 * r],
            );
        }
        for i in 0..16 {
            let v = rt(h.read(tmp + 4 * i));
            h.write(out + 4 * i, v);
        }
        out
    }

    // ---- round 21 ----

    /// `Phyre_CharacterLighting_setLightColor_006aa940(lighting, kind, r,
    /// g, b)` (`ret 0x10`), `Phyre_CharacterLightingTweakUtil_syncIntensity_006aa260(tweak)`
    /// and `Phyre_CharacterLighting_balanceLumWithGlow(lighting)`.
    pub const LIGHTING_SET_LIGHT_COLOR: u32 = 0x006a_a940;
    pub const LIGHTING_TWEAK_SYNC_INTENSITY: u32 = 0x006a_a260;
    pub const LIGHTING_BALANCE_LUM_WITH_GLOW: u32 = 0x006a_7550;

    /// `graphicCharacterLightingSetLightColor(kind, r, g, b)`
    /// (`0x0063cb00`): `setLightColor(kind, r, g, b)` (the floats through
    /// the x87) on the lighting, `syncIntensity` on the tweak utility,
    /// and for `kind` 3 (the ambient) `balanceLumWithGlow` (a tail call).
    /// Returns the last callee's `eax` (`Sg_LightSetColor` returns it).
    pub fn set_light_colour(h: &mut impl Host, kind: u32, c: [u32; 3]) -> u32 {
        let [r, g, b] = c.map(rt);
        let lighting = h.call_sym(LIGHTING_GET_INSTANCE, Conv::Cdecl, &[]);
        h.call_sym(
            LIGHTING_SET_LIGHT_COLOR,
            Conv::Thiscall(lighting),
            &[kind, r, g, b],
        );
        let tweak = h.call_sym(LIGHTING_TWEAK_GET_INSTANCE, Conv::Cdecl, &[]);
        let ret = h.call_sym(LIGHTING_TWEAK_SYNC_INTENSITY, Conv::Thiscall(tweak), &[]);
        if kind != 3 {
            return ret;
        }
        let lighting = h.call_sym(LIGHTING_GET_INSTANCE, Conv::Cdecl, &[]);
        h.call_sym(
            LIGHTING_BALANCE_LUM_WITH_GLOW,
            Conv::Thiscall(lighting),
            &[],
        )
    }

    /// `Phyre_CharacterShaderManager_setShaderParameterVector_006dfa30(inst,
    /// name, x, y, z, w)` (cdecl; the four by pointer).
    pub const SHADER_SET_PARAMETER_VECTOR: u32 = 0x006d_fa30;

    /// `graphicCharacterShaderSetParameterVector_0063d940(chr, name, x, y,
    /// z, w)` (`0x0063d940`): `setShaderParameterVector(inst, name, x, y,
    /// z, w)` for each instance of `Ch_GetChrRenderInstance(chr)` (count
    /// `& 0x7fffffff`, array `+4`, both read again each time). Returns 0.
    pub fn chr_shader_set_parameter_vector(h: &mut impl Host, chr: u32, p: [u32; 5]) -> u32 {
        let list = h.call_sym(CH_GET_CHR_RENDER_INSTANCE, Conv::Cdecl, &[chr]);
        if list == 0 {
            return 0;
        }
        let mut i = 0u32;
        while i < h.read::<u32>(list) & 0x7fff_ffff {
            let arr: u32 = h.read(list + 4);
            let inst: u32 = h.read(arr.wrapping_add(4 * i));
            let [a, b, c, d, e] = p;
            h.call_sym(
                SHADER_SET_PARAMETER_VECTOR,
                Conv::Cdecl,
                &[inst, a, b, c, d, e],
            );
            i += 1;
        }
        0
    }

    /// `PMatrix4_FromMatrix3x4_00451080(out, m)` (`thiscall`, `ret 4`)
    /// and `PMatrix4_Multiply_004ca360(out, a, b)` (cdecl, returns `out`).
    pub const MATRIX4_FROM_3X4: u32 = 0x0045_1080;
    pub const MATRIX4_MULTIPLY: u32 = 0x004c_a360;

    /// `BoundingBox_IsInsideTransformed_006d2a70(this, m)` (`0x006d2a70`,
    /// `thiscall`, `ret 4`): with a transform at `+0xc` (a 3x4), the box
    /// test of `BoundingBox_IsInside_006d27e0` by `m` times it (made a 4x4
    /// by `PMatrix4_FromMatrix3x4`, the product by `PMatrix4_Multiply`
    /// into a temporary); without one, by a copy of `m`. The temporaries
    /// lie in [`Host::scratch`] past the box test's own.
    pub fn box_inside_transformed(h: &mut impl Host, this: u32, m: u32) -> u32 {
        let s = h.scratch();
        let (local, prod) = (s + 0x40, s + 0x80);
        let xf: u32 = h.read(this + 0xc);
        let mat = if xf == 0 {
            for i in 0..16 {
                let v: u32 = h.read(m + 4 * i);
                h.write(local + 4 * i, v);
            }
            local
        } else {
            h.call_sym(MATRIX4_FROM_3X4, Conv::Thiscall(local), &[xf]);
            h.call_sym(MATRIX4_MULTIPLY, Conv::Cdecl, &[prod, m, local])
        };
        box_clip_test(h, this, mat, BoxTest::Inside)
    }

    // ---- round 22 ----

    /// `PMatrix4_Identity_00451bb0(out)` (cdecl), `PMatrix4_Inverse_004cc0c0(out,
    /// m)` (cdecl, returns `out`), and the two 4x4 copies
    /// `PMatrix4_Copy_004c9430(out, m)` and `PMatrix4_Copy_00453340(out, m)`
    /// (`thiscall`, `ret 4`).
    pub const MATRIX4_IDENTITY: u32 = 0x0045_1bb0;
    pub const MATRIX4_INVERSE: u32 = 0x004c_c0c0;
    pub const MATRIX4_COPY_4C9430: u32 = 0x004c_9430;
    pub const MATRIX4_COPY_453340: u32 = 0x0045_3340;
    /// `graphicFontGetScreenWH(w*, h*)` (cdecl).
    pub const FONT_GET_SCREEN_WH: u32 = 0x0064_0db0;
    /// The `f64`s of the projection: `3.75` and `2.8125` (the PS2 point
    /// scaled to 1920 x 1170), `512` and `416` (the PS2 screen), `0.5`.
    pub const PROJECT_SCALE_X: u32 = 0x00b4_1d18;
    pub const PROJECT_SCALE_Y: u32 = 0x00b4_3d78;
    pub const PROJECT_PS2_W: u32 = 0x00b4_1d38;
    pub const PROJECT_PS2_H: u32 = 0x00b4_1d30;
    pub const PROJECT_HALF: u32 = 0x00b9_2220;

    /// `PhyreScene_Project3DPointOntoScreen(scene, out, p, mode)`
    /// (`0x006526a0`, `thiscall`, `ret 0xc`): the point `p` on the screen.
    ///
    /// The matrix: for `mode` 2 the scene's own at `+0xc50` (and `p.x`,
    /// `p.y` first scaled in place by 3.75 and 2.8125); with a 2D scene
    /// (`g_PhyreScene3D` clear) and a `mode` other than 0, the screen-
    /// adjusted view (`PhyreScene_GetScreenAdjustedView_00651650`) times
    /// the inverse of the camera's world transform (its 3x4 at
    /// `*(scene +0xdc) +0xb4` made a 4x4, or the identity without one);
    /// else the camera's at `*(scene +0xdc) +0x74`. Copied into a local by
    /// `PMatrix4_Copy_00453340`, it takes the row vector `(-p.x, -p.y,
    /// p.z, 1)` (`PMatrix4_RowTimes`) to `(x, y, z, w)`; `x / w` and `y /
    /// w` (floats, negated for `w < 0`), times 512 x -416 for `mode` 2 or
    /// the screen's width x -height (`graphicFontGetScreenWH`, as floats)
    /// else, times 0.5 and truncated (`ftol2_sse`), go to `out[0]`,
    /// `out[1]`. Returns `1 / w` (as a float, in `ST0`).
    ///
    /// The original's locals live in [`Host::scratch`] from `+0x40` (the
    /// screen-adjusted view keeps its temporary below), reused once dead.
    pub fn scene_project_point(h: &mut impl Host, scene: u32, out: u32, p: u32, mode: u32) -> f32 {
        let constant = |h: &mut _, sym: u32| -> f64 {
            let at = Mem::rebase(h, sym);
            f64::from_bits(Mem::read(h, at))
        };
        let copy16 = |h: &mut _, to: u32, from: u32| {
            for i in 0..16 {
                let v: u32 = Mem::read(h, from + 4 * i);
                Mem::write(h, to + 4 * i, v);
            }
        };
        let s = h.scratch();
        // the 4x4 locals (`product` reuses the identity's)
        let identity = s + 0x40;
        let world = s + 0x80;
        let world_copy = s + 0xc0;
        let inverse_out = s + 0x100;
        let inverse = s + 0x140;
        let view = s + 0x180;
        let matrix = if mode == 2 {
            let kx = constant(h, PROJECT_SCALE_X);
            let x = x87::store(x87::mul(x87::load(h.read(p)), kx));
            h.write(p, x);
            let ky = constant(h, PROJECT_SCALE_Y);
            let y = x87::store(x87::mul(x87::load(h.read(p + 4)), ky));
            h.write(p + 4, y);
            scene + 0xc50
        } else if crate::scene::bridge::IS_3D.get(h) == 0 && mode != 0 {
            h.call_sym(MATRIX4_IDENTITY, Conv::Cdecl, &[identity]);
            let camera: u32 = h.read(scene + 0xdc);
            let transform: u32 = h.read(camera.wrapping_add(0xb4));
            if transform == 0 {
                copy16(h, world, identity);
            } else {
                h.call_sym(MATRIX4_FROM_3X4, Conv::Thiscall(world), &[transform]);
            }
            copy16(h, world_copy, world);
            let inv = h.call_sym(MATRIX4_INVERSE, Conv::Cdecl, &[inverse_out, world_copy]);
            h.call_sym(MATRIX4_COPY_4C9430, Conv::Thiscall(inverse), &[inv]);
            let adjusted = scene_screen_adjusted_view(h, scene, view);
            let product = identity;
            h.call_sym(MATRIX4_MULTIPLY, Conv::Cdecl, &[product, adjusted, inverse])
        } else {
            h.read::<u32>(scene + 0xdc).wrapping_add(0x74)
        };
        // the frame's last locals: the matrix copy, the vector and its image
        let (m, v, r) = (world, world_copy, world_copy + 0x10);
        h.call_sym(MATRIX4_COPY_453340, Conv::Thiscall(m), &[matrix]);
        let neg = |bits: u32| x87::store(-x87::load(bits));
        let vx = neg(h.read(p));
        let vy = neg(h.read(p + 4));
        let vz = rt(h.read(p + 8));
        for (k, word) in (0u32..).zip([vx, vy, vz, 1f32.to_bits()]) {
            h.write(v + 4 * k, word);
        }
        h.call_sym(ROW_TIMES, Conv::Thiscall(m), &[r, v]);
        let w = x87::load(h.read(r + 0xc));
        let mut sx = x87::store(x87::div(x87::load(h.read(r)), w));
        let mut sy = x87::store(x87::div(x87::load(h.read(r + 4)), w));
        if 0.0 > w {
            sx ^= 0x8000_0000;
            sy ^= 0x8000_0000;
        }
        let half = constant(h, PROJECT_HALF);
        let (width, height) = if mode == 2 {
            (constant(h, PROJECT_PS2_W), constant(h, PROJECT_PS2_H))
        } else {
            let (wp, hp) = (s + 0xe0, s + 0xe4);
            h.call_sym(FONT_GET_SCREEN_WH, Conv::Cdecl, &[wp, hp]);
            // `fild`, then stored as a float
            #[allow(clippy::cast_possible_wrap)]
            let fild = |n: u32| x87::load(x87::store(f64::from(n as i32)));
            (fild(h.read(wp)), fild(h.read(hp)))
        };
        let x = x87::mul(x87::mul(x87::load(sx), width), half);
        h.write(out, x87::ftol(h, x));
        let y = x87::mul(x87::mul(-x87::load(sy), height), half);
        h.write(out + 4, x87::ftol(h, y));
        f32::from_bits(x87::store(x87::div(1.0, w)))
    }

    /// `graphicProject3DPointOntoScreenConsider2DScene(out, p)` (mode 1)
    /// and `graphicProject3DPointOntoScreenAbmap(out, p)` (mode 2):
    /// [`scene_project_point`] on `g_PhyreScene`; `1 / w` in `ST0`.
    pub fn project_point(h: &mut impl Host, out: u32, p: u32, mode: u32) -> f32 {
        let scene = crate::scene::bridge::SCENE.get(h);
        scene_project_point(h, scene, out, p, mode)
    }

    // ---- round 22, group 2 ----

    /// `SheetCellUV_00684b00(kind, u, v, &u_out, &v_out)` (`ret 0x14`; it
    /// ignores the `ecx` its caller sets).
    pub const SHEET_CELL_UV: u32 = 0x0068_4b00;

    /// `graphicGetAbmapUV_006410a0(kind, u, v, &u_out, &v_out)`
    /// (`0x006410a0`, cdecl): `SheetCellUV_00684b00` with `ecx` =
    /// `g_GraphicAbmap` and the two floats moved through the x87. Returns
    /// its `eax`.
    pub fn abmap_sheet_cell_uv(h: &mut impl Host, p: [u32; 5]) -> u32 {
        let [kind, u, v, u_out, v_out] = p;
        let abmap = crate::ui::bridge::ABMAP.get(h);
        h.call_sym(
            SHEET_CELL_UV,
            Conv::Thiscall(abmap),
            &[kind, rt(u), rt(v), u_out, v_out],
        )
    }

    /// `IggyPlayerOpenScaled_006e9250(path, x, y, w, h)` (cdecl) and
    /// `IggyMenu_setEnable(menu, on)` (`thiscall`, `ret 4`).
    pub const IGGY_PLAYER_OPEN_SCALED: u32 = 0x006e_9250;
    pub const IGGY_MENU_SET_ENABLE: u32 = 0x00a2_8ef0;

    /// `IconPanel_showIcon(panel, i)` (`0x006f7970`, `thiscall`, `ret 4`):
    /// icon `i` (signed, 0-6; 0 above) of the panel, opened first when its
    /// word (`+4 i`) is 0 by `IggyPlayerOpenScaled(path, 10 + 0x35 * slot,
    /// 10, 0x2b, 0x2b)` (the path at `+0x1c + 4 i`, the slot the byte at
    /// `+0x38 + i`), then enabled as the panel is
    /// (`IggyMenu_setEnable(icon, +0x3f)`).
    pub fn icon_panel_show_icon(h: &mut impl Host, panel: u32, i: u32) -> u32 {
        #[allow(clippy::cast_possible_wrap)] // jl
        if i as i32 >= 7 {
            return 0;
        }
        let at = panel.wrapping_add(i.wrapping_mul(4));
        if h.read::<u32>(at) == 0 {
            let path: u32 = h.read(at.wrapping_add(0x1c));
            let slot = u32::from(h.read::<u8>(panel.wrapping_add(i).wrapping_add(0x38)));
            let x = slot * 0x35 + 10;
            let icon = h.call_sym(
                IGGY_PLAYER_OPEN_SCALED,
                Conv::Cdecl,
                &[path, x, 10, 0x2b, 0x2b],
            );
            h.write(at, icon);
            let on = u32::from(h.read::<u8>(panel.wrapping_add(0x3f)));
            h.call_sym(IGGY_MENU_SET_ENABLE, Conv::Thiscall(icon), &[on]);
        }
        h.read(at)
    }

    /// The callees of `SpdCtrl_ScaleElapsedTime`: `MsBattleGetStatus`,
    /// `getUCStatus`, `SpdCtrl_IsMapExcluded(map)`, `SpdCtrl_IsMagicExcluded`
    /// (both `al`), `graphicGetAbmap`, and
    /// `IggyMenu_callIggyAS3External(menu, 0, name, 0, 0, 1)` (`thiscall`).
    pub const MS_BATTLE_GET_STATUS: u32 = 0x0078_16f0;
    pub const GET_UC_STATUS: u32 = 0x0082_2460;
    pub const SPD_CTRL_IS_MAP_EXCLUDED: u32 = 0x006f_6fa0;
    pub const SPD_CTRL_IS_MAGIC_EXCLUDED: u32 = 0x006f_6ff0;
    pub const GRAPHIC_GET_ABMAP: u32 = 0x0064_1060;
    pub const IGGY_CALL_AS3_EXTERNAL: u32 = 0x00a2_8ba0;
    /// `"OnEnable"` and `"OnDisable"`.
    pub const SPD_CTRL_ON_ENABLE: u32 = 0x00b4_bf80;
    pub const SPD_CTRL_ON_DISABLE: u32 = 0x00b4_bf8c;
    /// `g_SpdCtrlScales`: the time scale of each speed level (1, 2, 4 in
    /// the image, indexed by `SPD_CTRL_B4`).
    pub const SPD_CTRL_SCALES: u32 = 0x00c3_8e1c;
    /// The globals that hold the speed-up off: `g_WaitFramesByTime`,
    /// `g_CurrentMapNo`, `g_BtlEndCtrlDone` (a byte: speed-up only while
    /// set), `g_SaveMachineBusy`, `g_MovieFading`.
    pub const WAIT_FRAMES_BY_TIME: Global<u32> = Global::new(0x0112_a008);
    pub const CURRENT_MAP_NO: Global<u32> = Global::new(0x012f_bc40);
    pub const BTL_END_CTRL_DONE: Global<u8> = Global::new(0x00c5_a068);
    pub const SAVE_MACHINE_BUSY: Global<u32> = Global::new(0x00ce_7310);
    pub const MOVIE_FADING: Global<u32> = Global::new(0x0134_0824);

    /// `SpdCtrl_ScaleElapsedTime(dt)` (`0x006f7340`, cdecl): `dt` times
    /// the level's scale (`g_SpdCtrlScales[SPD_CTRL_B4]`, stored as a
    /// float) while the speed control is enabled and may speed up, else
    /// `dt`; returns it in `ST0`.
    ///
    /// It may when the level is not 0 and: in battle
    /// (`MsBattleGetStatus() == 1`) or with `getUCStatus()`, no
    /// `g_WaitFramesByTime`, the map not excluded, not in battle with an
    /// excluded magic on show, `g_BtlEndCtrlDone` set, no save loading, no
    /// sphere grid (`graphicGetAbmap`), no movie fade. `SPD_CTRL_B8` holds
    /// whether it did last time: the first scaled call tells the HUD
    /// (`"OnEnable"`, when `SPD_CTRL_C0` holds a menu) and mutes the
    /// sound, the first unscaled one after `"OnDisable"` and unmutes.
    pub fn spd_ctrl_scale_elapsed_time(h: &mut impl Host, dt: u32) -> f32 {
        if SPD_CTRL_ENABLED.get(h) == 0 {
            return f32::from_bits(rt(dt));
        }
        let al = |r: u32| r.to_le_bytes()[0] != 0;
        let in_battle = h.call_sym(MS_BATTLE_GET_STATUS, Conv::Cdecl, &[]) == 1;
        let uc = h.call_sym(GET_UC_STATUS, Conv::Cdecl, &[]);
        let allowed = (uc != 0 || in_battle) && WAIT_FRAMES_BY_TIME.get(h) == 0 && {
            let map = CURRENT_MAP_NO.get(h);
            !al(h.call_sym(SPD_CTRL_IS_MAP_EXCLUDED, Conv::Cdecl, &[map]))
        };
        let magic_excluded =
            in_battle && al(h.call_sym(SPD_CTRL_IS_MAGIC_EXCLUDED, Conv::Cdecl, &[]));
        let abmap = h.call_sym(GRAPHIC_GET_ABMAP, Conv::Cdecl, &[]) != 0;
        let level = SPD_CTRL_B4.get(h);
        let speed_up = !magic_excluded
            && allowed
            && BTL_END_CTRL_DONE.get(h) != 0
            && SAVE_MACHINE_BUSY.get(h) == 0
            && !abmap
            && MOVIE_FADING.get(h) == 0
            && level != 0;
        let was = SPD_CTRL_B8.get(h) != 0;
        let (scaled, name) = if speed_up {
            let table = h.rebase(SPD_CTRL_SCALES);
            let scale = x87::load(h.read(table.wrapping_add(level.wrapping_mul(4))));
            let scaled = x87::store(x87::mul(scale, x87::load(dt)));
            (scaled, SPD_CTRL_ON_ENABLE)
        } else {
            (rt(dt), SPD_CTRL_ON_DISABLE)
        };
        if was != speed_up {
            let menu = SPD_CTRL_C0.get(h);
            if menu != 0 {
                let name = h.rebase(name);
                h.call_sym(
                    IGGY_CALL_AS3_EXTERNAL,
                    Conv::Thiscall(menu),
                    &[0, name, 0, 0, 1],
                );
            }
            h.call_sym(SG_SET_MUTE_SOUND, Conv::Cdecl, &[u32::from(speed_up)]);
        }
        SPD_CTRL_B8.set(h, u32::from(speed_up));
        f32::from_bits(scaled)
    }

    // ---- round 23, group 2: the 2D scene's layers ----

    /// `PhyreSceneCursor_Begin_00637730(cursor)` (`thiscall`): seeks the
    /// first valid node and sets the cursor up on it.
    pub const CURSOR_BEGIN: u32 = 0x0063_7730;
    /// `PhyreSceneCursor_Next_006377a0(cursor)` (`thiscall`): steps to the
    /// next valid node.
    pub const CURSOR_NEXT: u32 = 0x0063_77a0;
    /// The class descriptor the cursors filter on (`0x00ca7228`).
    pub const CURSOR_CLASS: u32 = 0x00ca_7228;

    /// The cursor's words (`PhyreSceneCursor_SetNode`, [`cursor_set_node`]).
    const POS: u32 = 0;
    const LINK: u32 = 4;
    const STRIDE: u32 = 8;
    const COUNT: u32 = 0xc;
    const OFFSET: u32 = 0x10;

    /// Visits the instances of every list of the scene's 2D level, as the
    /// three layer functions walk them: with the level loaded (byte
    /// `+0x93c`) and `+0x1128` set, each of the `+0x112c` lists at
    /// `+0x1134` gets a cursor (in [`Host::scratch`], as the original's on
    /// its stack: end node the list's `+0x1c`, node its first unless the
    /// list is empty, class [`CURSOR_CLASS`]), begun by [`CURSOR_BEGIN`].
    /// While it counts, the instance at `offset + pos` is visited; the
    /// position then steps by the stride, and where it meets the link the
    /// link follows itself and the step repeats (that slot is not
    /// visited); at the count's end [`CURSOR_NEXT`] moves to the next node.
    /// `visit` returning true ends the list.
    fn for_each_instance<H: Host>(
        h: &mut H,
        scene: u32,
        mut visit: impl FnMut(&mut H, u32) -> bool,
    ) {
        if h.read::<u8>(scene + 0x93c) == 0 || h.read::<u32>(scene + 0x1128) == 0 {
            return;
        }
        let cursor = h.scratch();
        let class = h.rebase(CURSOR_CLASS);
        let mut list = 0;
        while list < h.read::<u32>(scene + 0x112c) {
            let lists: u32 = h.read(scene + 0x1134);
            let end = h.read::<u32>(lists + 4 * list).wrapping_add(0x1c);
            let first: u32 = h.read(end);
            for k in 0..5 {
                h.write(cursor + 4 * k, 0u32);
            }
            h.write(cursor + 0x14, end);
            h.write(cursor + 0x18, if first == end { 0 } else { first });
            h.write(cursor + 0x1c, class);
            h.call_sym(CURSOR_BEGIN, Conv::Thiscall(cursor), &[]);
            'nodes: loop {
                let mut count: u32 = h.read(cursor + COUNT);
                if count == 0 {
                    break;
                }
                let mut pos: u32 = h.read(cursor + POS);
                let mut link: u32 = h.read(cursor + LINK);
                'instances: loop {
                    let instance = h.read::<u32>(cursor + OFFSET).wrapping_add(pos);
                    if visit(h, instance) {
                        break 'nodes;
                    }
                    // the original also stores the three back into the
                    // cursor, which the next node's set-up overwrites
                    loop {
                        pos = pos.wrapping_add(h.read(cursor + STRIDE));
                        count -= 1;
                        if link == pos {
                            link = h.read(link);
                            if count == 0 {
                                break 'instances;
                            }
                        } else if count == 0 {
                            break 'instances;
                        } else {
                            continue 'instances;
                        }
                    }
                }
                h.call_sym(CURSOR_NEXT, Conv::Thiscall(cursor), &[]);
            }
            list += 1;
        }
    }

    /// The original's two stack buffers, a name buffer of `name_len`
    /// bytes followed by the pattern's (`"scene%d"` / `"layer%d"`). The
    /// name is copied without a bound, so a long one runs into the pattern
    /// (and stays there for the next instances); one that reaches past
    /// both overwrites the stack cookie, and the original ends the process
    /// on return.
    struct NameFrame {
        bytes: Vec<u8>,
        name_len: usize,
    }

    impl NameFrame {
        /// The frame with `pattern` `sprintf`ed into its buffer of
        /// `pattern_len` bytes (cut there: the original's would run into
        /// its cookie).
        fn new(name_len: usize, pattern_len: usize, pattern: &str) -> Self {
            let mut bytes = vec![0; name_len + pattern_len];
            for (at, b) in bytes[name_len..].iter_mut().zip(pattern.bytes()) {
                *at = b;
            }
            Self { bytes, name_len }
        }

        /// The C string at `at` in the frame.
        fn c_str(&self, at: usize) -> &[u8] {
            let s = &self.bytes[at..];
            &s[..s.iter().position(|&b| b == 0).unwrap_or(s.len())]
        }

        /// Copies the instance's name (`+0x2c`, a pointer whose low bit is
        /// a flag) into the frame; whether the pattern is in it (`strstr`).
        fn name_matches(&mut self, m: &impl Mem, instance: u32) -> bool {
            let tagged: u32 = m.read(instance + 0x2c);
            let name = tagged - (tagged & 1);
            for (i, at) in (0u32..).zip(self.bytes.iter_mut()) {
                *at = m.read(name.wrapping_add(i));
                if *at == 0 {
                    break;
                }
            }
            let (hay, needle) = (self.c_str(0), self.c_str(self.name_len));
            needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle)
        }
    }

    /// `PhyreScene_change2DSceneNum(scene, n)` (`thiscall`, `ret 4`): sets
    /// `+0xf9c4` (byte) when `n` is 1 and `+0x11d8` = `n`; then every
    /// instance of the 2D level ([`for_each_instance`]) whose name holds
    /// `"scene<n>"` becomes its target's (`+0x1c`, when set) `+0x1c`, the
    /// others clear it.
    pub fn change_2d_scene_num(h: &mut impl Host, scene: u32, n: u32) {
        if n == 1 {
            h.write(scene + 0xf9c4, 1u8);
        }
        #[allow(clippy::cast_possible_wrap)] // `%d`
        let mut frame = NameFrame::new(100, 52, &format!("scene{}", n as i32));
        h.write(scene + 0x11d8, n);
        for_each_instance(h, scene, |h, instance| {
            let matched = frame.name_matches(h, instance);
            let target: u32 = h.read(instance + 0x1c);
            if target != 0 {
                h.write(target + 0x1c, if matched { instance } else { 0 });
            }
            false
        });
    }

    /// The 12 floats of the first instance named `"layer<layer>"` in each
    /// list (its `+4`), changed by `change`; that ends the list. The
    /// original copies them to its stack (`rep movs`) and back through the
    /// x87, so every one goes through [`x87::round_trip`] on the way back.
    fn change_layer<H: Host>(
        h: &mut H,
        scene: u32,
        layer: u32,
        mut change: impl FnMut(&mut [f32; 12]),
    ) {
        #[allow(clippy::cast_possible_wrap)] // `%d`
        let mut frame = NameFrame::new(52, 8, &format!("layer{}", layer as i32));
        for_each_instance(h, scene, |h, instance| {
            if !frame.name_matches(h, instance) {
                return false;
            }
            let at: u32 = h.read(instance + 4);
            let mut v = [0f32; 12];
            for (i, x) in (0u32..).zip(v.iter_mut()) {
                *x = f32::from_bits(h.read(at + 4 * i));
            }
            change(&mut v);
            // the changed ones come from `fstp` and pass unchanged
            for (i, x) in (0u32..).zip(v) {
                h.write(at + 4 * i, x87::round_trip(x).to_bits());
            }
            true
        });
    }

    /// `fild dword` then `fstp dword`: an int as the float the original
    /// keeps on its stack.
    #[allow(clippy::cast_possible_wrap)] // `fild` is signed
    fn int_float(v: u32) -> f32 {
        f32::from_bits(x87::store(f64::from(v as i32)))
    }

    /// `PhyreScene_changeLayerOffset_00658350(scene, layer, x, y)`
    /// (`thiscall`, `ret 0xc`; name ours): in [`change_layer`], `[8] +=
    /// x * [1]` and `[9] += y * [3]` (`x`, `y` ints made floats).
    pub fn change_layer_offset(h: &mut impl Host, scene: u32, layer: u32, x: u32, y: u32) {
        let (x, y) = (int_float(x), int_float(y));
        change_layer(h, scene, layer, |v| {
            v[8] = x87::Reg::load(x).mul_m32(v[1]).add_m32(v[8]).store();
            v[9] = (x87::Reg::load(y) * x87::Reg::load(v[3]) + x87::Reg::load(v[9])).store();
        });
    }

    /// `PhyreScene_changeLayerScale_00658570(scene, layer, x, y, sx, sy)`
    /// (`thiscall`, `ret 0x14`; name ours): in [`change_layer`], `[1] =
    /// -2.5 sx` and `[3] = -2.5 sy`, with `[8] += (2.5 sx + [1]) * x *
    /// 0.5` and `[9] += (2.5 sy + [3]) * y * 0.5` on the old `[1]`, `[3]`
    /// (`x`, `y` ints made floats; 2.5 and 0.5 the doubles at `0x00b43d70`
    /// and `0x00b92220`).
    pub fn change_layer_scale(
        h: &mut impl Host,
        scene: u32,
        layer: u32,
        x: u32,
        y: u32,
        sx: f32,
        sy: f32,
    ) {
        let k = x87::Reg::constant(2.5);
        let half = x87::Reg::constant(0.5);
        let (x, y) = (int_float(x), int_float(y));
        change_layer(h, scene, layer, |v| {
            let sx = x87::Reg::load(sx);
            let sy = x87::Reg::load(sy);
            let a = (sx * k).add_m32(v[1]);
            v[8] = (a * x87::Reg::load(x) * half + x87::Reg::load(v[8])).store();
            let b = (sy * k).add_m32(v[3]).mul_m32(y);
            v[9] = (half * b + x87::Reg::load(v[9])).store();
            v[1] = (-sx * k).store();
            v[3] = (k * -sy).store();
        });
    }

    /// `graphicChangeLayerOffset_00639d40(layer, x, y)` (cdecl; name ours):
    /// [`change_layer_offset`] on `g_PhyreScene`.
    pub fn graphic_change_layer_offset(h: &mut impl Host, layer: u32, x: u32, y: u32) {
        let scene = crate::scene::bridge::SCENE.get(h);
        change_layer_offset(h, scene, layer, x, y);
    }

    /// `graphicChangeLayerScale_00639d60(layer, x, y, sx, sy)` (cdecl; name
    /// ours): [`change_layer_scale`] on `g_PhyreScene`, the floats passed
    /// on through the x87.
    pub fn graphic_change_layer_scale(
        h: &mut impl Host,
        layer: u32,
        x: u32,
        y: u32,
        sx: f32,
        sy: f32,
    ) {
        let scene = crate::scene::bridge::SCENE.get(h);
        let (sx, sy) = (x87::round_trip(sx), x87::round_trip(sy));
        change_layer_scale(h, scene, layer, x, y, sx, sy);
    }

    /// `graphicChangeSceneNum_00639d90(n)` (cdecl; name ours):
    /// [`change_2d_scene_num`] on `g_PhyreScene`.
    pub fn graphic_change_scene_num(h: &mut impl Host, n: u32) {
        let scene = crate::scene::bridge::SCENE.get(h);
        change_2d_scene_num(h, scene, n);
    }
}

/// Round 24: the view-projection matrix and the speed control's tick.
#[allow(clippy::many_single_char_names)] // matrix rows
pub mod bridge24 {
    use super::bridge::TEX_ANIM_GET_INSTANCE;
    use super::bridge::{
        IGGY_CALL_AS3_EXTERNAL, INPUT_IS_PRESS_BUTTON, MATRIX4_COPY_453340, ROW_TIMES,
        SCREEN_ADJUST_ASPECT, SCREEN_ADJUST_THIRD, SPD_CTRL_B4, SPD_CTRL_B8, SPD_CTRL_C0,
        SPD_CTRL_ENABLED, SPD_CTRL_ON_DISABLE,
    };
    use crate::host::{Conv, Host};
    use crate::state::bridge::CAMERA_UPDATE_VIEW as CAMERA_UPDATE_VIEW_MATRICES;
    use ffx_bridge::{Global, x87};

    /// A float as `fld`/`fstp` moves it.
    fn rt(bits: u32) -> u32 {
        x87::round_trip(f32::from_bits(bits)).to_bits()
    }

    /// `g_FreeCamera` (`0x00ccc830`), `operator_new` and
    /// `FreeCamera_FreeCamera(this)` (`thiscall`, returns `this`).
    pub const FREE_CAMERA: Global<u32> = Global::new(0x00cc_c830);
    pub const OPERATOR_NEW: u32 = 0x0063_0310;
    pub const FREE_CAMERA_CTOR: u32 = 0x0067_fe70;
    /// The size `getViewProjectionMatrix` allocates for the free camera.
    pub const FREE_CAMERA_SIZE: u32 = 0x340;

    /// `out` = `out` times `m`, row by row as the original does it: each
    /// row of `out` (bottom first) through `PMatrix4_RowTimes(m, tmp, row)`
    /// into its own temporary, then the four results copied over `out`
    /// (`fld`/`fstp`).
    fn rows_times(h: &mut impl Host, out: u32, m: u32, tmp: u32) {
        for r in (0..4u32).rev() {
            h.call_sym(
                ROW_TIMES,
                Conv::Thiscall(m),
                &[tmp + 0x10 * r, out + 0x10 * r],
            );
        }
        for i in 0..16 {
            let v = rt(h.read(tmp + 4 * i));
            h.write(m + 4 * i, v);
        }
    }

    /// Writes `[1 0 0 0; 0 k 0 0; 0 0 1 0; x y 0 1]` at `m`.
    fn affine(h: &mut impl Host, m: u32, k: u32, x: u32, y: u32) {
        let one = 1f32.to_bits();
        let p = [one, 0, 0, 0, 0, k, 0, 0, 0, 0, one, 0, x, y, 0, one];
        for (i, v) in (0u32..).zip(p) {
            h.write(m + 4 * i, v);
        }
    }

    /// `PhyreScene_getViewProjectionMatrix(scene, out)` (`0x0065e660`,
    /// `thiscall`, `ret 4`): the camera's view-projection matrix, moved by
    /// the scene's screen offset and, in a 2D scene, adjusted to the
    /// screen. Returns `out`.
    ///
    /// The free camera is made on first use (`operator_new(0x340)`,
    /// `FreeCamera_FreeCamera`; 0 when the allocation fails). When it is
    /// off (bytes `+0x338` and `+0x33c` and word `+0` clear) the scene's
    /// camera (`*(scene +0xdc)`) takes `scene +0xfa04` as its transform
    /// (`+0xb4`) and updates its view matrices (`Phyre_PCamera_updateViewMatrices`
    /// on camera `+4`). `out` = the camera's 4x4 at `+0x74`
    /// (`PMatrix4_Copy_00453340`) times the translation by
    /// `(scene +0xfa34, scene +0xfa38)` (`[1 0 0 0; 0 1 0 0; 0 0 1 0; x y
    /// 0 1]`). Unless the scene draws as 3D (byte `+0xf9c7`, or
    /// `g_PhyreScene3D`), it then takes the screen adjustment of
    /// `PhyreScene_GetScreenAdjustedView_00651650` (`[1 0 0 0; 0 4/3 0 0;
    /// 0 0 1 0; 0 d 0 1]`, `d = 0.33333337 - 2 * (scene +0xf9c0 + scene
    /// +0xf9bc)` stored as a float), the result copied into `out` by
    /// `PMatrix4_Copy_00453340`. The products go row by row through
    /// `PMatrix4_RowTimes` ([`rows_times`]); the matrix and temporaries
    /// are the original's locals ([`Host::scratch`]).
    pub fn scene_view_projection(h: &mut impl Host, scene: u32, out: u32) -> u32 {
        let mut cam = FREE_CAMERA.get(h);
        if cam == 0 {
            let p = h.call_sym(OPERATOR_NEW, Conv::Cdecl, &[FREE_CAMERA_SIZE]);
            cam = if p == 0 {
                0
            } else {
                h.call_sym(FREE_CAMERA_CTOR, Conv::Thiscall(p), &[])
            };
            FREE_CAMERA.set(h, cam);
        }
        if h.read::<u8>(cam.wrapping_add(0x338)) == 0
            && h.read::<u8>(cam.wrapping_add(0x33c)) == 0
            && h.read::<u32>(cam) == 0
        {
            let camera: u32 = h.read(scene + 0xdc);
            h.write(camera.wrapping_add(0xb4), scene + 0xfa04);
            let camera: u32 = h.read(scene + 0xdc);
            h.call_sym(
                CAMERA_UPDATE_VIEW_MATRICES,
                Conv::Thiscall(camera.wrapping_add(4)),
                &[],
            );
        }
        let camera: u32 = h.read(scene + 0xdc);
        h.call_sym(
            MATRIX4_COPY_453340,
            Conv::Thiscall(out),
            &[camera.wrapping_add(0x74)],
        );
        let m = h.scratch();
        let tmp = m + 0x40;
        let x = rt(h.read(scene + 0xfa34));
        let y = rt(h.read(scene + 0xfa38));
        affine(h, m, 1f32.to_bits(), x, y);
        rows_times(h, out, m, tmp);
        for i in 0..16 {
            let v = rt(h.read(m + 4 * i));
            h.write(out + 4 * i, v);
        }
        if h.read::<u8>(scene + 0xf9c7) != 0 || crate::scene::bridge::IS_3D.get(h) != 0 {
            return out;
        }
        let k = rt(h.read(h.rebase(SCREEN_ADJUST_ASPECT)));
        let third = f64::from_bits(h.read(h.rebase(SCREEN_ADJUST_THIRD)));
        let a = x87::load(h.read(scene + 0xf9c0));
        let s = x87::add(a, x87::load(h.read(scene + 0xf9bc)));
        let d = x87::store(x87::sub(third, x87::add(s, s)));
        affine(h, m, k, 0, d);
        rows_times(h, out, m, tmp);
        h.call_sym(MATRIX4_COPY_453340, Conv::Thiscall(out), &[m]);
        out
    }

    /// `g_IggyMenuManager` (`0x01984c6c`, `IggyMenuManager_createInstance`).
    pub const IGGY_MENU_MANAGER: Global<u32> = Global::new(0x0198_4c6c);
    /// Whether the battle subtitles are muted for the speed-up (a byte
    /// beside `SPD_CTRL_ENABLED`).
    pub const SPD_CTRL_SUBTITLE_MUTED: Global<u8> = Global::new(0x00ce_82bd);
    /// The speed-up button `SpdCtrl_Tick` checks.
    pub const SPD_CTRL_BUTTON: u32 = 0x1_0000;
    /// `TipSystem_Get()`, `TipSystem_PushTip(tips, id)` (`thiscall`).
    pub const TIP_SYSTEM_GET: u32 = 0x006e_8750;
    pub const TIP_SYSTEM_PUSH_TIP: u32 = 0x006e_8770;
    /// `IconPanel_get()`, `IconPanel_hideIcon(panel, i)` and
    /// `IconPanel_showIcon(panel, i)` (`thiscall`, `ret 4`).
    pub const ICON_PANEL_GET: u32 = 0x006f_78b0;
    pub const ICON_PANEL_HIDE_ICON: u32 = 0x006f_7900;
    pub const ICON_PANEL_SHOW_ICON: u32 = 0x006f_7970;
    /// `MsBattleCheck()` and `MsMuteBattleSubTitle(on)`.
    pub const MS_BATTLE_CHECK: u32 = 0x0078_0c90;
    pub const MS_MUTE_BATTLE_SUBTITLE: u32 = 0x0078_5990;
    /// The tips shown for speed levels 1, 2 and 0.
    pub const SPD_CTRL_TIPS: [u32; 3] = [0x2ff, 0x2fd, 0x2fe];

    /// `SpdCtrl_Tick()` (`0x006f7470`): once the speed control is ready,
    /// the speed-up button (`inputIsPressButton(0x10000)`) with the Iggy
    /// menus, the tips and the icon panel up steps the level (`SPD_CTRL_B4`,
    /// 0, 1, 2 round, a signed `% 3`): both icons hidden, the level's icon
    /// shown (its menu into `SPD_CTRL_C0`, else 0) and its tip pushed
    /// (`0x2fd`, `0x2fe`, or `0x2ff` for off); a shown icon while the
    /// speed-up is not running (`SPD_CTRL_B8`) gets `"OnDisable"`. Then
    /// (also without the button) [`spd_ctrl_update_subtitle_mute`].
    pub fn spd_ctrl_tick(h: &mut impl Host) {
        if SPD_CTRL_ENABLED.get(h) == 0 {
            return;
        }
        if h.call_sym(INPUT_IS_PRESS_BUTTON, Conv::Cdecl, &[SPD_CTRL_BUTTON]) != 0 {
            if IGGY_MENU_MANAGER.get(h) == 0
                || h.call_sym(TIP_SYSTEM_GET, Conv::Cdecl, &[]) == 0
                || h.call_sym(ICON_PANEL_GET, Conv::Cdecl, &[]) == 0
            {
                return;
            }
            #[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)] // idiv
            let level = (SPD_CTRL_B4.get(h).wrapping_add(1) as i32 % 3) as u32;
            SPD_CTRL_B4.set(h, level);
            for i in 0..2 {
                let panel = h.call_sym(ICON_PANEL_GET, Conv::Cdecl, &[]);
                h.call_sym(ICON_PANEL_HIDE_ICON, Conv::Thiscall(panel), &[i]);
            }
            let level = SPD_CTRL_B4.get(h);
            SPD_CTRL_C0.set(h, 0);
            let tip = if level == 1 || level == 2 {
                let panel = h.call_sym(ICON_PANEL_GET, Conv::Cdecl, &[]);
                let menu = h.call_sym(ICON_PANEL_SHOW_ICON, Conv::Thiscall(panel), &[level - 1]);
                SPD_CTRL_C0.set(h, menu);
                SPD_CTRL_TIPS[level as usize]
            } else {
                SPD_CTRL_TIPS[0]
            };
            let tips = h.call_sym(TIP_SYSTEM_GET, Conv::Cdecl, &[]);
            h.call_sym(TIP_SYSTEM_PUSH_TIP, Conv::Thiscall(tips), &[tip]);
            let menu = SPD_CTRL_C0.get(h);
            if SPD_CTRL_B8.get(h) == 0 && menu != 0 {
                let name = h.rebase(SPD_CTRL_ON_DISABLE);
                h.call_sym(
                    IGGY_CALL_AS3_EXTERNAL,
                    Conv::Thiscall(menu),
                    &[0, name, 0, 0, 1],
                );
            }
        }
        spd_ctrl_update_subtitle_mute(h);
    }

    /// `SpdCtrl_UpdateSubtitleMute_006f7230()` (name ours; Ghidra has no
    /// function there, only `SpdCtrl_Tick`'s tail jump reaches it): the
    /// battle subtitles muted (`MsMuteBattleSubTitle(1)`) while in battle
    /// (`MsBattleCheck`) at a speed level other than 0, unmuted otherwise;
    /// [`SPD_CTRL_SUBTITLE_MUTED`] keeps the state, set before each call,
    /// and only a change calls.
    pub fn spd_ctrl_update_subtitle_mute(h: &mut impl Host) {
        let mute = h.call_sym(MS_BATTLE_CHECK, Conv::Cdecl, &[]) != 0 && SPD_CTRL_B4.get(h) != 0;
        if (SPD_CTRL_SUBTITLE_MUTED.get(h) != 0) != mute {
            SPD_CTRL_SUBTITLE_MUTED.set(h, u8::from(mute));
            h.call_sym(MS_MUTE_BATTLE_SUBTITLE, Conv::Cdecl, &[u32::from(mute)]);
        }
    }

    // ---- round 24, group 2 ----

    /// Copies `n` bytes from `src` to `dst` as the CRT's `memcpy` does
    /// (overlap-safe in MSVC's).
    fn copy_bytes(h: &mut impl Host, dst: u32, src: u32, n: u32) {
        if n == 0 {
            return;
        }
        let mut buf = vec![0; n as usize];
        h.read_bytes(src, &mut buf);
        h.write_bytes(dst, &buf);
    }

    /// `ShadowDynamicMesh_updateBuffers_006789f0(_, src, streams, indices)`
    /// (`0x006789f0`, `ShadowDynamicMesh`'s vtable slot 5, `ret 0x10`,
    /// `ecx` unread; name ours): the mesh data `src` into the four vertex
    /// streams (`streams[0..4]`, each an object with its data at `+0x3c`
    /// and its count at `+4`, or 0) and the index buffer (`indices`: data
    /// `+0x38`, count `+8`). With `n` = `src +0x24` vertices: `12 n` bytes
    /// from `src +0x10` into stream 0, `16 n` from `+0x14` into stream 1
    /// (only when it has data), `8 n` from `+0x18` into stream 2 and `12 n`
    /// from `+0x1c` into stream 3 (`memcpy`, to a null destination too);
    /// each present stream's count = `n`. The `src +0x28` index words at
    /// `src +0x20` are copied one by one (the source pointer read again
    /// each time), the index count set, and `src +4` cleared. Returns 0.
    pub fn shadow_dynamic_mesh_update_buffers(
        h: &mut impl Host,
        src: u32,
        streams: u32,
        indices: u32,
    ) -> u32 {
        let data: [u32; 4] = std::array::from_fn(|k| {
            #[allow(clippy::cast_possible_truncation)] // 0..4
            let s: u32 = h.read(streams + 4 * k as u32);
            if s == 0 {
                0
            } else {
                h.read(s.wrapping_add(0x3c))
            }
        });
        let nidx: u32 = h.read(src.wrapping_add(0x28));
        let n: u32 = h.read(src.wrapping_add(0x24));
        let from = |off: u32| src.wrapping_add(off);
        let f = h.read(from(0x10));
        copy_bytes(h, data[0], f, n.wrapping_mul(12));
        if data[1] != 0 {
            let f = h.read(from(0x14));
            copy_bytes(h, data[1], f, n.wrapping_mul(16));
        }
        let f = h.read(from(0x18));
        copy_bytes(h, data[2], f, n.wrapping_mul(8));
        let f = h.read(from(0x1c));
        copy_bytes(h, data[3], f, n.wrapping_mul(12));
        for k in 0..4 {
            let s: u32 = h.read(streams + 4 * k);
            if s != 0 {
                h.write(s.wrapping_add(4), n);
            }
        }
        let out: u32 = h.read(indices.wrapping_add(0x38));
        for i in 0..nidx {
            let from: u32 = h.read(src.wrapping_add(0x20));
            let v: u32 = h.read(from.wrapping_add(4 * i));
            h.write(out.wrapping_add(4 * i), v);
        }
        h.write(indices.wrapping_add(8), nidx);
        // never 0 here: the original reads src +0x24 first
        if src != 0 {
            h.write(src.wrapping_add(4), 0u32);
        }
        0
    }

    /// The prefixes of the texture-animation names: pointers to `"G"`
    /// (`0x00c322a0`) and `"Animation"` (`0x00c322a4`), and the numbers
    /// `"0"`..`"19"` (`0x00c322b0`, 20 string pointers).
    pub const TEX_ANIM_PREFIX_G: u32 = 0x00c3_22a0;
    pub const TEX_ANIM_PREFIX_ANIMATION: u32 = 0x00c3_22a4;
    pub const TEX_ANIM_NUMBERS: u32 = 0x00c3_22b0;
    /// `TextureAnimationManager_setAnimatedMaterialsChar(mgr, s1, s2, c, u,
    /// v, w, h, d, e)` (`thiscall`, `ret 0x24`).
    pub const TEX_ANIM_SET_ANIMATED_MATERIALS_CHAR: u32 = 0x006b_3060;
    /// `TextureAnimationManager_setMaterialUV_006b33c0(mgr, s1, s2, u, v,
    /// key)` (`thiscall`, `ret 0x14`).
    pub const TEX_ANIM_SET_MATERIAL_UV: u32 = 0x006b_33c0;

    /// The C string at `at`, without its NUL.
    #[allow(clippy::cast_possible_truncation)] // 32-bit addresses
    fn c_str(h: &impl Host, at: u32) -> Vec<u8> {
        let mut s = Vec::new();
        loop {
            let c: u8 = h.read(at.wrapping_add(s.len() as u32));
            if c == 0 {
                return s;
            }
            s.push(c);
        }
    }

    /// `strcpy(dst, *prefix)` then `strcat(dst, number)`, the number as
    /// `sprintf(buf, "%d", n)` writes it (into `buf`); with `table`, the
    /// table's string for an `n` below 20 (signed) instead.
    fn tex_anim_name(h: &mut impl Host, dst: u32, prefix: u32, n: u32, table: bool, buf: u32) {
        let p: u32 = h.read(h.rebase(prefix));
        let mut s = c_str(h, p);
        s.push(0);
        h.write_bytes(dst, &s);
        #[allow(clippy::cast_possible_wrap)] // signed compare
        let src = if table && (n as i32) < 0x14 {
            let at = h.rebase(TEX_ANIM_NUMBERS).wrapping_add(n.wrapping_mul(4));
            h.read(at)
        } else {
            #[allow(clippy::cast_possible_wrap)] // %d
            let mut t = format!("{}", n as i32).into_bytes();
            t.push(0);
            h.write_bytes(buf, &t);
            buf
        };
        let mut t = c_str(h, src);
        t.push(0);
        #[allow(clippy::cast_possible_truncation)] // 32-bit addresses
        let end = dst.wrapping_add(c_str(h, dst).len() as u32);
        h.write_bytes(end, &t);
    }

    /// `a / b` as the x87 divides two floats, stored as a float; 0 when
    /// `b` is zero (a NaN divides).
    fn div_or_zero(a: u32, b: u32) -> u32 {
        let b = x87::load(b);
        if b == 0.0 {
            0
        } else {
            x87::store(x87::div(x87::load(a), b))
        }
    }

    /// `graphicTextureAnimationSetAnimatedMaterialsChar_00643eb0(a, b, c,
    /// x, y, w, h, sw, sh, d, e)` (`0x00643eb0`, cdecl; name ours, sorts
    /// before `graphicTextureAnimationSetMaterialVisiability`): the names
    /// `"G" + a` and `"Animation" + b` (a number below 20, signed, from the
    /// table at `0x00c322b0`, else `sprintf "%d"`) in `frame` (`+0x100`,
    /// `+0x200`; `+0` the `sprintf` buffer, as the original's 0x300-byte
    /// frame), then `setAnimatedMaterialsChar(s1, s2, c, x / sw, y / sh, w
    /// / sw, h / sh, d, e)` on `TextureAnimationManager_GetInstance()`,
    /// each quotient a float, 0 for a zero divisor. Returns its `eax`
    /// (the cookie check leaves it).
    pub fn graphic_tex_anim_set_animated_materials_char(
        h: &mut impl Host,
        frame: u32,
        p: [u32; 11],
    ) -> u32 {
        let (s1, s2) = (frame + 0x100, frame + 0x200);
        tex_anim_name(h, s1, TEX_ANIM_PREFIX_G, p[0], true, frame);
        tex_anim_name(h, s2, TEX_ANIM_PREFIX_ANIMATION, p[1], true, frame);
        let w = div_or_zero(p[5], p[7]);
        let hh = div_or_zero(p[6], p[8]);
        let u = div_or_zero(p[3], p[7]);
        let v = div_or_zero(p[4], p[8]);
        let mgr = h.call_sym(TEX_ANIM_GET_INSTANCE, Conv::Cdecl, &[]);
        // nine words: the game's host passes up to twelve to a thiscall
        // (`host.rs`), as `specular_set_params` does
        let args: [u32; 9] = [s1, s2, p[2], u, v, w, hh, p[9], p[10]];
        h.call_sym(
            TEX_ANIM_SET_ANIMATED_MATERIALS_CHAR,
            Conv::Thiscall(mgr),
            &args,
        )
    }

    /// `graphicTextureAnimationSetMaterialUV_00644150(a, b, u, v, key)`
    /// (`0x00644150`, cdecl; name ours): the names `"G" + a` and
    /// `"Animation" + b` (`sprintf "%d"`) in `frame` (`+0`, `+0x100`;
    /// `+0x200` the `sprintf` buffer), then
    /// `TextureAnimationManager_setMaterialUV_006b33c0(s1, s2, u, v, key)`
    /// on `TextureAnimationManager_GetInstance()`.
    pub fn graphic_tex_anim_set_material_uv(h: &mut impl Host, frame: u32, p: [u32; 5]) {
        let (s1, s2, buf) = (frame, frame + 0x100, frame + 0x200);
        tex_anim_name(h, s1, TEX_ANIM_PREFIX_G, p[0], false, buf);
        tex_anim_name(h, s2, TEX_ANIM_PREFIX_ANIMATION, p[1], false, buf);
        let mgr = h.call_sym(TEX_ANIM_GET_INSTANCE, Conv::Cdecl, &[]);
        h.call_sym(
            TEX_ANIM_SET_MATERIAL_UV,
            Conv::Thiscall(mgr),
            &[s1, s2, rt(p[2]), rt(p[3]), p[4]],
        );
    }

    /// `PArray_Data_004d45a0(array)` (`thiscall`; name ours): an array's
    /// elements (inline at `+4` for one, the pointer at `+4` for more, 0
    /// for none).
    pub const ARRAY_DATA: u32 = 0x004d_45a0;
    /// `TextureAnimation_FindMaterial(mgr, anim, list, key)`,
    /// `ShaderParam_CopyToBuffer_00698960(buffer, param, value)` and
    /// `ShaderParamBuffer_SetValue2(buffer, param, value)` (both
    /// `ret 8`, `ecx` the buffer as the original passes it).
    pub const TEX_ANIM_FIND_MATERIAL: u32 = 0x006b_1e40;
    pub const SHADER_PARAM_COPY_TO_BUFFER: u32 = 0x0069_8960;
    pub const SHADER_PARAM_SET_VALUE2: u32 = 0x0063_86c0;
    /// The `0.01` (`f64`) taken off the offsets and the `1.02` (`f32`)
    /// scale.
    pub const MATERIAL_UV_INSET: u32 = 0x00b1_f2b8;
    pub const MATERIAL_UV_SCALE: u32 = 0x00b4_8628;

    /// `TextureAnimationManager_setMaterialUV_006b33c0(mgr, _, _, u, v,
    /// key)` (`0x006b33c0`, `thiscall`, `ret 0x14`; name ours, the two
    /// name arguments unread): the entry of `key` in the manager's list
    /// (`+0x70`, `+0x6c` of them with a flag bit, 12 bytes each, the key at
    /// `+4`, its animation set's index at `+0`) picks the set (`+0x68`, 32
    /// bytes each); a set with slots (`+8`, flag bit) has its animation
    /// (`+0xc`) marked (byte `+0x34`). For each material `m` of the
    /// animation (`+0x38`: an array, count with a flag bit read again each
    /// pass) with texture index `+0x74` and object index `+0x78` both
    /// non-negative, the texture (`PArray_Data` of `key`'s object `+0x78`
    /// at `+0x10`, element `+0x74`) and the material
    /// (`TextureAnimation_FindMaterial(anim, anim +0x18, set +0x18` less
    /// its low bit`)`) both there, on the texture's buffer (`+4`, read
    /// again for each): the two samplers (`+4`, `+8`) get the record
    /// `(0xff, 0, mgr +0x38, material)` (`Render_SurfaceFormat_0066e4f0`),
    /// the scales (`+0x50`, `+0x54`) `(1.02, 1.02)`, the offsets `+0x38`
    /// `(u', v')` and `+0x3c` `(u', v' - 1)`, the values `+0x20`, `+0x24`
    /// 1.0 (`ShaderParamBuffer_SetValue2`), each only when its parameter is
    /// set, in that order (`+4`, `+0x50`, `+0x38`, `+0x20`, `+8`, `+0x54`,
    /// `+0x3c`, `+0x24`). `u'`, `v'` are `u - 0.01`, `v - 0.01` as floats.
    /// The records and values are the original's locals
    /// ([`Host::scratch`], at their frame offsets).
    pub fn tex_anim_set_material_uv(h: &mut impl Host, mgr: u32, u: u32, v: u32, key: u32) {
        let inset = f64::from_bits(h.read(h.rebase(MATERIAL_UV_INSET)));
        let u = x87::store(x87::sub(x87::load(u), inset));
        let v = x87::store(x87::sub(x87::load(v), inset));
        let n = h.read::<u32>(mgr + 0x6c) & 0x7fff_ffff;
        let list: u32 = h.read(mgr + 0x70);
        let entry = |i: u32| list.wrapping_add(i.wrapping_mul(12));
        let Some(i) = (0..n).find(|&i| h.read::<u32>(entry(i).wrapping_add(4)) == key) else {
            return;
        };
        let set = h.read::<u32>(entry(i)) << 5;
        let sets: u32 = h.read(mgr + 0x68);
        // the slot count, less its flag bit
        let slots = h.read::<u32>(sets.wrapping_add(set).wrapping_add(8)) & 0x7fff_ffff;
        if slots == 0 {
            return;
        }
        let anim: u32 = h.read(sets.wrapping_add(set).wrapping_add(0xc));
        h.write(anim.wrapping_add(0x34), 1u8);
        let set = (h.read::<u32>(entry(i)) << 5).wrapping_add(h.read(mgr + 0x68));
        if set == 0 {
            return;
        }
        // the original's frame from -0x54
        let frame = h.scratch();
        let local = |off: u32| frame + 0x54 - off;
        let scale = rt(h.read(h.rebase(MATERIAL_UV_SCALE)));
        let mut j = 0;
        loop {
            let mats: u32 = h.read(anim.wrapping_add(0x38));
            if j >= h.read::<u32>(mats) & 0x7fff_ffff {
                break;
            }
            let arr: u32 = h.read(mats.wrapping_add(4));
            let m: u32 = h.read(arr.wrapping_add(4 * j));
            j += 1;
            let ti: u32 = h.read(m.wrapping_add(0x74));
            let oi: u32 = h.read(m.wrapping_add(0x78));
            #[allow(clippy::cast_possible_wrap)] // signed indices
            if (ti as i32) < 0 || (oi as i32) < 0 {
                continue;
            }
            let objs: u32 = h.read(key.wrapping_add(4));
            let obj: u32 = h.read(objs.wrapping_add(oi.wrapping_mul(4)));
            let textures: u32 = h.read(obj.wrapping_add(0x10));
            let data = h.call_sym(ARRAY_DATA, Conv::Thiscall(textures), &[]);
            let tex: u32 = h.read(data.wrapping_add(ti.wrapping_mul(4)));
            if tex == 0 {
                continue;
            }
            let k = h
                .read::<u32>(set.wrapping_add(0x18))
                .wrapping_sub(u32::from(h.read::<u8>(set.wrapping_add(0x18)) & 1));
            let list: u32 = h.read(anim.wrapping_add(0x18));
            let material = h.call_sym(
                TEX_ANIM_FIND_MATERIAL,
                Conv::Thiscall(mgr),
                &[anim, list, k],
            );
            if material == 0 {
                continue;
            }
            let ctx = UvMaterial {
                m,
                tex,
                words: [0xff, 0, mgr + 0x38, material],
            };
            ctx.sampler(h, 4, local(0x44));
            ctx.pair(h, 0x50, local(0x1c), [scale, scale]);
            ctx.pair(h, 0x38, local(0x24), [rt(u), rt(v)]);
            ctx.value(h, 0x20, local(8));
            ctx.sampler(h, 8, local(0x54));
            ctx.pair(h, 0x54, local(0x2c), [scale, scale]);
            let v1 = x87::store(x87::sub(x87::load(v), 1.0));
            ctx.pair(h, 0x3c, local(0x34), [rt(u), v1]);
            ctx.value(h, 0x24, local(8));
        }
    }

    /// One material of [`tex_anim_set_material_uv`]: the material `m`, the
    /// texture `tex` and the sampler record's words.
    struct UvMaterial {
        m: u32,
        tex: u32,
        words: [u32; 4],
    }

    impl UvMaterial {
        /// The parameter at `m + off`, or `None`; and the texture's buffer.
        fn param(&self, h: &mut impl Host, off: u32) -> Option<(u32, u32)> {
            let param: u32 = h.read(self.m.wrapping_add(off));
            if param == 0 {
                return None;
            }
            Some((param, h.read(self.tex.wrapping_add(4))))
        }

        /// The sampler record at `rec`, by `Render_SurfaceFormat_0066e4f0`.
        fn sampler(&self, h: &mut impl Host, off: u32, rec: u32) {
            let Some((param, buffer)) = self.param(h, off) else {
                return;
            };
            for (w, v) in (0u32..).zip(self.words) {
                h.write(rec + 4 * w, v);
            }
            h.call_sym(
                crate::managers::bridge::SET_PARAM_VALUE,
                Conv::Thiscall(buffer),
                &[param, rec],
            );
        }

        /// Two floats at `at`, by `ShaderParam_CopyToBuffer_00698960`.
        fn pair(&self, h: &mut impl Host, off: u32, at: u32, xy: [u32; 2]) {
            let Some((param, buffer)) = self.param(h, off) else {
                return;
            };
            h.write(at, xy[0]);
            h.write(at + 4, xy[1]);
            h.call_sym(
                SHADER_PARAM_COPY_TO_BUFFER,
                Conv::Thiscall(buffer),
                &[param, at],
            );
        }

        /// 1.0 at `at` (stored first, parameter or not), by
        /// `ShaderParamBuffer_SetValue2`.
        fn value(&self, h: &mut impl Host, off: u32, at: u32) {
            h.write(at, 1f32.to_bits());
            if let Some((param, buffer)) = self.param(h, off) {
                h.call_sym(
                    SHADER_PARAM_SET_VALUE2,
                    Conv::Thiscall(buffer),
                    &[param, at],
                );
            }
        }
    }

    // ---- round 24, group 3 ----

    /// `graphicCameraGetViewProjectionMatrix(out)` (`0x00639590`, cdecl):
    /// [`scene_view_projection`] of `g_PhyreScene` into the local `tmp`
    /// (16 words, the original's frame), then copied to `out` word by word
    /// (`rep movsd`).
    pub fn graphic_camera_view_projection(h: &mut impl Host, tmp: u32, out: u32) {
        let scene = crate::scene::bridge::SCENE.get(h);
        scene_view_projection(h, scene, tmp);
        for i in 0..16 {
            let v: u32 = h.read(tmp + 4 * i);
            h.write(out.wrapping_add(4 * i), v);
        }
    }

    /// `TexAnim_SetMaterialsChar_0077fbf0(a, b, c, x, y, w, h, sw, sh, d,
    /// e)` (`0x0077fbf0`, cdecl; name ours, between `chr_texanim_set_new`
    /// and `TexAnim_StartNew`): unless `e` is 0 (returned then),
    /// [`graphic_tex_anim_set_animated_materials_char`] with the six
    /// signed 16-bit values `x`..`sh` made floats (`fild`, exact); returns
    /// its `eax`. `frame` is that callee's (0x300 bytes).
    pub fn tex_anim_set_materials_char(h: &mut impl Host, frame: u32, p: [u32; 11]) -> u32 {
        if p[10] == 0 {
            return 0;
        }
        let mut q = p;
        for v in &mut q[3..9] {
            #[allow(clippy::cast_possible_truncation)] // the low word, signed
            let w = (*v as u16).cast_signed();
            *v = f32::from(w).to_bits();
        }
        graphic_tex_anim_set_animated_materials_char(h, frame, q)
    }
}

#[cfg(test)]
mod box_clip_tests {
    use super::bridge::{BoxTest, TRANSFORM_POINT, box_clip_test, clip_outcode};
    use crate::host::{Conv, Host};
    use ffx_bridge::{Mem, VecMem, x87};

    const BASE: u32 = 0x2000;
    const SCRATCH: u32 = BASE + 0x400;
    const BOX: u32 = BASE;
    const MAT: u32 = BASE + 0x100;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        /// Float bits: mostly small numbers around the clip boundary,
        /// some specials, some any bit pattern (signalling NaNs too).
        fn float(&mut self) -> u32 {
            let r = self.next();
            let v = (r >> 8) as u32;
            match r % 16 {
                0 => v,
                1 => 0x7f80_0000,
                2 => 0xff80_0000,
                3 => 0x8000_0000,
                4 => 0x7fa0_0001 | (v & 0x8000_0000),
                5 => 0x7f7f_ffff,
                6 => v & 0x807f_ffff,
                7..=9 => (((v % 9) as f32) - 4.0).to_bits(),
                _ => (((v % 4001) as f32 - 2000.0) / 1000.0).to_bits(),
            }
        }
    }

    struct T {
        mem: VecMem,
        calls: Vec<(u32, Vec<u32>)>,
        rng: Rng,
    }
    impl Mem for T {
        fn read_bytes(&self, addr: u32, out: &mut [u8]) {
            self.mem.read_bytes(addr, out);
        }
        fn write_bytes(&mut self, addr: u32, data: &[u8]) {
            self.mem.write_bytes(addr, data);
        }
        fn image_base(&self) -> u32 {
            self.mem.image_base()
        }
    }
    impl Host for T {
        fn call(&mut self, addr: u32, conv: Conv, args: &[u32]) -> u32 {
            assert_eq!(addr, TRANSFORM_POINT);
            assert!(matches!(conv, Conv::Thiscall(m) if m == MAT));
            self.calls.push((addr, args.to_vec()));
            // out = a function of the matrix and the point
            for k in 0..4 {
                let w = self.rng.float();
                self.write(args[0] + 4 * k, w);
            }
            args[0]
        }
        fn scratch(&mut self) -> u32 {
            SCRATCH
        }
    }

    /// The code before the single write: every corner through memory.
    fn reference(h: &mut impl Host, bx: u32, m: u32, test: BoxTest) -> u32 {
        let rt = |bits: u32| x87::round_trip(f32::from_bits(bits)).to_bits();
        let st = |x: f64| x87::load(x87::store(x));
        let ext: [f64; 3] =
            std::array::from_fn(|k| x87::load(rt(h.read(bx + 0x10 + 4 * k as u32))));
        let mut rows = [[0f64; 4]; 3];
        for (r, out) in (0u32..).zip(rows.iter_mut()) {
            for (k, v) in (0u32..).zip(out.iter_mut()) {
                *v = st(x87::mul(
                    ext[r as usize],
                    x87::load(h.read(m + 0x10 * r + 4 * k)),
                ));
            }
        }
        let [a, b, c] = rows;
        let s = h.scratch();
        let (centre, tp) = (s, s + 0x10);
        for k in 0..3 {
            let v = rt(h.read(bx + 4 * k));
            h.write(centre + 4 * k, v);
        }
        h.call_sym(TRANSFORM_POINT, Conv::Thiscall(m), &[tp, centre]);
        let t: [f64; 4] = std::array::from_fn(|k| x87::load(h.read(tp + 4 * k as u32)));
        let add = |p: [f64; 4], q: [f64; 4]| -> [f64; 4] {
            std::array::from_fn(|k| st(x87::add(p[k], q[k])))
        };
        let ta = add(t, a);
        let tb = add(t, b);
        let tab = add(ta, b);
        let corners = [
            add(tab, c),
            add(tb, c),
            add(ta, c),
            add(t, c),
            tab,
            tb,
            ta,
            t,
        ];
        let at = s + 0x20;
        let mut acc = match test {
            BoxTest::Visible => u32::MAX,
            BoxTest::Inside => 0,
        };
        for p in corners {
            for (k, v) in (0u32..).zip(p) {
                h.write(at + 4 * k, x87::store(v));
            }
            let code = clip_outcode(h, at);
            acc = match test {
                BoxTest::Visible => acc & code,
                BoxTest::Inside => acc | code,
            };
        }
        u32::from(acc == 0)
    }

    #[test]
    fn single_slot_write_matches_the_per_corner_round_trip() {
        let mut seen = [[0u32; 2]; 2];
        for (ti, test) in [BoxTest::Visible, BoxTest::Inside].into_iter().enumerate() {
            let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ ti as u64);
            for _ in 0..30_000 {
                let mut mem = VecMem::new(BASE, 0x800);
                for off in (0..0x400).step_by(4) {
                    let w = rng.float();
                    mem.write(BASE + off, w);
                }
                let seed = rng.next() | 1;
                let mk = |mem: VecMem| T {
                    mem,
                    calls: Vec::new(),
                    rng: Rng(seed),
                };
                let (mut old, mut new) = (mk(mem.clone()), mk(mem));
                let a = reference(&mut old, BOX, MAT, test);
                let b = box_clip_test(&mut new, BOX, MAT, test);
                assert_eq!(a, b);
                assert_eq!(old.mem.bytes, new.mem.bytes, "memory after the test");
                assert_eq!(old.calls, new.calls);
                seen[ti][a as usize] += 1;
            }
        }
        for s in seen.iter().flatten() {
            assert!(*s > 50, "both answers must occur: {seen:?}");
        }
    }

    #[test]
    fn clip_outcode_over_memory_still_reads_its_four_words() {
        let mut rng = Rng(7);
        let mut mem = VecMem::new(BASE, 0x40);
        for _ in 0..50_000 {
            for k in 0..4 {
                let w = rng.float();
                mem.write(BASE + 4 * k, w);
            }
            let f = |i: u32| {
                let w: u32 = mem.read(BASE + 4 * i);
                x87::load(x87::store(x87::load(w)))
            };
            let (x, y, z, w) = (f(0), f(1), f(2), f(3));
            let mut code = 0;
            let st = |a: f64| x87::load(x87::store(a));
            for (i, d) in [x, y, z].into_iter().enumerate() {
                if st(x87::sub(d, w)) > 0.0 {
                    code |= 1 << i;
                }
                if st(x87::add(w, d)) < 0.0 {
                    code |= 1 << (i + 3);
                }
            }
            assert_eq!(clip_outcode(&mem, BASE), code);
        }
    }
}
