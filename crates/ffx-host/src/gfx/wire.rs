//! The back end's calls as bytes: the records of the trace file
//! ([`super::trace`]) and of the queue to the render worker
//! ([`super::async_backend`]). One record per call: a tag byte and the
//! call's fields, numbers little-endian, byte strings with a 32-bit length.
//!
//! A context call (`OP`) carries its own tag; the two ways to write a
//! mapped subresource's bytes (`Op::Unmapped`) differ: the trace keeps
//! only what changed since the last map ([`Unmapped::Diff`], a decoder that
//! keeps the copies), the queue sends the spans or the whole map
//! ([`Unmapped::Direct`], no state between records).

// Lengths are those of the game's buffers and lists (far below 4 GiB);
// one arm per call.
#![allow(clippy::cast_possible_truncation, clippy::too_many_lines)]

use ffx_gfx::{DrawKind, Element, StateKind};

use super::{Backend, Create, Op};

/// How [`encode_op`] writes `Op::Unmapped`.
pub(super) enum Unmapped<'a> {
    /// The runs that changed against the last map of the same subresource
    /// (the trace file).
    Diff(&'a mut Maps),
    /// The spans' bytes, or all of them when there are none (the queue).
    Direct,
}

/// `Op::Unmapped` in [`Unmapped::Direct`] form (an `OP` record's sub-tag).
const DIRECT_UNMAPPED: u8 = 27;

/// Writes the fields of one record.
#[derive(Default)]
pub(super) struct Enc(pub(super) Vec<u8>);

impl Enc {
    pub(super) fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    pub(super) fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub(super) fn f32(&mut self, v: f32) -> &mut Self {
        self.u32(v.to_bits())
    }
    pub(super) fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.u32(u32::try_from(b.len()).unwrap_or(u32::MAX));
        self.0.extend_from_slice(b);
        self
    }
    /// Bytes without a length (the caller's record says how many).
    pub(super) fn raw(&mut self, b: &[u8]) -> &mut Self {
        self.0.extend_from_slice(b);
        self
    }
    pub(super) fn words(&mut self, w: &[u32]) -> &mut Self {
        self.u32(u32::try_from(w.len()).unwrap_or(u32::MAX));
        for &x in w {
            self.u32(x);
        }
        self
    }
    pub(super) fn opt<T>(&mut self, v: Option<T>, f: impl FnOnce(&mut Self, T)) -> &mut Self {
        match v {
            Some(v) => {
                self.u8(1);
                f(self, v);
            }
            None => {
                self.u8(0);
            }
        }
        self
    }
}

/// Reads the fields of the records.
pub(super) struct Dec<'a> {
    pub(super) b: &'a [u8],
    pub(super) at: usize,
}

impl<'a> Dec<'a> {
    pub(super) fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.at..self.at + n)?;
        self.at += n;
        Some(s)
    }
    pub(super) fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|s| s[0])
    }
    pub(super) fn u32(&mut self) -> Option<u32> {
        self.take(4)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    pub(super) fn f32(&mut self) -> Option<f32> {
        self.u32().map(f32::from_bits)
    }
    pub(super) fn bytes(&mut self) -> Option<Vec<u8>> {
        self.bytes_ref().map(<[u8]>::to_vec)
    }
    /// A length-prefixed byte string, borrowed from the record.
    pub(super) fn bytes_ref(&mut self) -> Option<&'a [u8]> {
        let n = self.u32()? as usize;
        let s = self.b.get(self.at..self.at + n)?;
        self.at += n;
        Some(s)
    }
    pub(super) fn words(&mut self) -> Option<Vec<u32>> {
        let n = self.u32()? as usize;
        (0..n).map(|_| self.u32()).collect()
    }
    pub(super) fn arr<const N: usize>(&mut self) -> Option<[u32; N]> {
        let mut a = [0; N];
        for x in &mut a {
            *x = self.u32()?;
        }
        Some(a)
    }
    pub(super) fn opt(&mut self) -> Option<bool> {
        self.u8().map(|v| v != 0)
    }
}

pub(super) const DEVICE: u8 = 1;
pub(super) const BACK_BUFFER: u8 = 2;
pub(super) const CREATE: u8 = 3;
pub(super) const RELEASE: u8 = 4;
pub(super) const OP: u8 = 5;
pub(super) const READ: u8 = 6;
pub(super) const QUERY: u8 = 7;
pub(super) const PRESENT: u8 = 8;
pub(super) const READ_TEXTURE: u8 = 9;

fn stage_kind(k: StateKind) -> u8 {
    match k {
        StateKind::Blend => 0,
        StateKind::Depth => 1,
        StateKind::Raster => 2,
        StateKind::Sampler => 3,
    }
}

fn kind_stage(k: u8) -> StateKind {
    match k {
        0 => StateKind::Blend,
        1 => StateKind::Depth,
        2 => StateKind::Raster,
        _ => StateKind::Sampler,
    }
}

fn draw_code(k: ffx_gfx::DrawKind) -> u8 {
    k as u8
}

fn code_draw(c: u8) -> DrawKind {
    match c {
        0 => DrawKind::Indexed,
        1 => DrawKind::Plain,
        2 => DrawKind::IndexedInstanced,
        _ => DrawKind::Instanced,
    }
}

pub(super) fn encode_create(e: &mut Enc, id: u32, what: &Create<'_>) {
    e.u8(CREATE).u32(id);
    match what {
        Create::Buffer { desc, init } => {
            e.u8(0).words(desc).opt(*init, |e, b| {
                e.bytes(b);
            });
        }
        Create::Texture { dims, desc, init } => {
            e.u8(1).u8(*dims).words(desc).u32(init.len() as u32);
            for (row, slice, data) in *init {
                e.u32(*row).u32(*slice).bytes(data);
            }
        }
        Create::View {
            class,
            resource,
            desc,
        } => {
            e.u8(2)
                .u32(*class as u32)
                .u32(*resource)
                .opt(*desc, |e, d| {
                    e.bytes(d);
                });
        }
        Create::Shader { stage, bytecode } => {
            e.u8(3).u8(*stage).bytes(bytecode);
        }
        Create::Layout { elements, bytecode } => {
            e.u8(4).u32(elements.len() as u32);
            for el in *elements {
                e.bytes(el.semantic.as_bytes())
                    .u32(el.index)
                    .u32(el.format)
                    .u32(el.slot)
                    .u32(el.offset)
                    .u8(u8::from(el.per_instance))
                    .u32(el.step);
            }
            e.bytes(bytecode);
        }
        Create::State { kind, desc } => {
            e.u8(5).u8(stage_kind(*kind)).bytes(desc);
        }
        Create::Query(q) => {
            e.u8(6).u32(q[0]).u32(q[1]);
        }
    }
}

/// The runs of 256-byte blocks where `new` differs from `old` (same
/// length): (offset, length).
fn changed_runs(old: &[u8], new: &[u8]) -> Vec<(u32, u32)> {
    const BLOCK: usize = 256;
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for (k, (a, b)) in old.chunks(BLOCK).zip(new.chunks(BLOCK)).enumerate() {
        if a != b {
            let at = (k * BLOCK) as u32;
            match runs.last_mut() {
                Some((o, n)) if *o + *n == at => *n += b.len() as u32,
                _ => runs.push((at, b.len() as u32)),
            }
        }
    }
    runs
}

/// The last bytes of each mapped subresource (the trace keeps changes).
pub(super) type Maps = std::collections::HashMap<(u32, u32), Vec<u8>>;

pub(super) fn encode_op(e: &mut Enc, op: &Op<'_>, unmapped: Unmapped<'_>) {
    e.u8(OP);
    match op {
        Op::InputLayout(l) => {
            e.u8(0).u32(*l);
        }
        Op::VertexBuffers(s, b, st, o) => {
            e.u8(1).u32(*s).words(b).words(st).words(o);
        }
        Op::IndexBuffer(b, f, o) => {
            e.u8(2).u32(*b).u32(*f).u32(*o);
        }
        Op::Topology(t) => {
            e.u8(3).u32(*t);
        }
        Op::Shader(s, id) => {
            e.u8(4).u8(*s).u32(*id);
        }
        Op::ConstantBuffers(s, start, b, r) => {
            e.u8(5).u8(*s).u32(*start).words(b).opt(*r, |e, (f, n)| {
                e.words(f).words(n);
            });
        }
        Op::Resources(s, start, v) => {
            e.u8(6).u8(*s).u32(*start).words(v);
        }
        Op::Samplers(s, start, v) => {
            e.u8(7).u8(*s).u32(*start).words(v);
        }
        Op::Targets(v, d) => {
            e.u8(8).words(v).u32(*d);
        }
        Op::Blend(s, f, m) => {
            e.u8(9).u32(*s);
            for x in f {
                e.f32(*x);
            }
            e.u32(*m);
        }
        Op::Depth(s, r) => {
            e.u8(10).u32(*s).u32(*r);
        }
        Op::Raster(s) => {
            e.u8(11).u32(*s);
        }
        Op::Viewports(v) => {
            e.u8(12).u32(v.len() as u32);
            for vp in *v {
                for x in vp {
                    e.f32(*x);
                }
            }
        }
        Op::Scissors(v) => {
            e.u8(13).u32(v.len() as u32);
            for r in *v {
                for x in r {
                    e.u32(x.cast_unsigned());
                }
            }
        }
        Op::Draw(k, p) => {
            e.u8(14).u8(draw_code(*k));
            for x in p {
                e.u32(*x);
            }
        }
        Op::ClearTarget(v, c) => {
            e.u8(15).u32(*v);
            for x in c {
                e.f32(*x);
            }
        }
        Op::ClearDepth(v, f, d, s) => {
            e.u8(16).u32(*v).u32(*f).f32(*d).u8(*s);
        }
        Op::Copy(d, s) => {
            e.u8(17).u32(*d).u32(*s);
        }
        Op::Resolve(w) => {
            e.u8(18).words(w);
        }
        Op::CopyRegion(w, b) => {
            e.u8(19).words(w).opt(*b, |e, b| {
                e.words(&b);
            });
        }
        Op::Update(d, sub, b, data, row, depth) => {
            e.u8(20).u32(*d).u32(*sub).opt(*b, |e, b| {
                e.words(&b);
            });
            e.bytes(data).u32(*row).u32(*depth);
        }
        Op::Unmapped(id, sub, row, depth, data, spans) => match unmapped {
            Unmapped::Diff(maps) => {
                // only the bytes that changed: the runs the layer names (a
                // discarding map), else what differs from the last map of
                // the same subresource; the replay keeps the whole copy
                e.u8(21)
                    .u32(*id)
                    .u32(*sub)
                    .u32(*row)
                    .u32(*depth)
                    .u32(data.len() as u32);
                let last = maps.entry((*id, *sub)).or_default();
                last.resize(data.len(), 0);
                let runs: Vec<(u32, u32)> = match spans {
                    Some(s) => s.to_vec(),
                    None => changed_runs(last, data),
                };
                e.opt(*spans, |e, s| {
                    e.u32(s.len() as u32);
                    for &(o, n) in s {
                        e.u32(o).u32(n);
                    }
                });
                e.u32(runs.len() as u32);
                for &(o, n) in &runs {
                    let (o, n) = (o as usize, n as usize);
                    let bytes = data.get(o..(o + n).min(data.len())).unwrap_or(&[]);
                    e.u32(o as u32).bytes(bytes);
                    last[o..o + bytes.len()].copy_from_slice(bytes);
                }
            }
            Unmapped::Direct => {
                // no state between records: the spans' bytes (a discarding
                // map; the rest is undefined) or all of them, for a queue
                // that runs the call later than the game rewrites the map
                e.u8(DIRECT_UNMAPPED)
                    .u32(*id)
                    .u32(*sub)
                    .u32(*row)
                    .u32(*depth)
                    .u32(data.len() as u32);
                e.opt(*spans, |e, s| {
                    e.u32(s.len() as u32);
                    for &(o, n) in s {
                        let (o, n) = (o as usize, n as usize);
                        e.u32(o as u32).u32(n as u32);
                        // a span past the data is skipped by the back end
                        // too: nothing to send
                        match data.get(o..o + n) {
                            Some(b) => e.u8(1).raw(b),
                            None => e.u8(0),
                        };
                    }
                });
                if spans.is_none() {
                    e.raw(data);
                }
            }
        },
        Op::Begin(q) => {
            e.u8(22).u32(*q);
        }
        Op::End(q) => {
            e.u8(23).u32(*q);
        }
        Op::GenerateMips(v) => {
            e.u8(24).u32(*v);
        }
        Op::ClearState => {
            e.u8(25);
        }
        Op::Flush => {
            e.u8(26);
        }
    }
}

/// Reads one `Create` record's fields (after its tag and object id) and
/// hands the decoded call to `made`.
pub(super) fn decode_create<R>(d: &mut Dec<'_>, made: impl FnOnce(&Create<'_>) -> R) -> Option<R> {
    let r = match d.u8()? {
        0 => {
            let desc: [u32; 6] = d.words()?.try_into().ok()?;
            let init = if d.opt()? { Some(d.bytes()?) } else { None };
            made(&Create::Buffer {
                desc,
                init: init.as_deref(),
            })
        }
        1 => {
            let dims = d.u8()?;
            let desc = d.words()?;
            let n = d.u32()?;
            let mut init = Vec::new();
            for _ in 0..n {
                init.push((d.u32()?, d.u32()?, d.bytes()?));
            }
            made(&Create::Texture {
                dims,
                desc: &desc,
                init: &init,
            })
        }
        2 => {
            let class = d.u32()? as usize;
            let resource = d.u32()?;
            let desc = if d.opt()? { Some(d.bytes()?) } else { None };
            made(&Create::View {
                class,
                resource,
                desc: desc.as_deref(),
            })
        }
        3 => {
            let stage = d.u8()?;
            let code = d.bytes()?;
            made(&Create::Shader {
                stage,
                bytecode: &code,
            })
        }
        4 => {
            let n = d.u32()?;
            let mut elements = Vec::new();
            for _ in 0..n {
                elements.push(Element {
                    semantic: String::from_utf8_lossy(&d.bytes()?).into_owned(),
                    index: d.u32()?,
                    format: d.u32()?,
                    slot: d.u32()?,
                    offset: d.u32()?,
                    per_instance: d.u8()? != 0,
                    step: d.u32()?,
                });
            }
            let code = d.bytes()?;
            made(&Create::Layout {
                elements: &elements,
                bytecode: &code,
            })
        }
        5 => {
            let kind = kind_stage(d.u8()?);
            let desc = d.bytes()?;
            made(&Create::State { kind, desc: &desc })
        }
        6 => {
            let q = [d.u32()?, d.u32()?];
            made(&Create::Query(q))
        }
        _ => return None,
    };
    Some(r)
}

/// What a decoder keeps between records.
#[derive(Default)]
pub(super) struct OpState {
    /// The trace's copies of the mapped subresources ([`Unmapped::Diff`]).
    maps: Maps,
    /// A mapped buffer's bytes rebuilt from the spans of a direct record.
    scratch: Vec<u8>,
}

/// Reads one `Op` record's fields (after the tag) and runs the call on `b`.
pub(super) fn play_op(d: &mut Dec<'_>, b: &mut dyn Backend, st: &mut OpState) -> Option<()> {
    match d.u8()? {
        0 => b.op(&Op::InputLayout(d.u32()?)),
        1 => {
            let s = d.u32()?;
            let (bufs, st, o) = (d.words()?, d.words()?, d.words()?);
            b.op(&Op::VertexBuffers(s, &bufs, &st, &o));
        }
        2 => b.op(&Op::IndexBuffer(d.u32()?, d.u32()?, d.u32()?)),
        3 => b.op(&Op::Topology(d.u32()?)),
        4 => b.op(&Op::Shader(d.u8()?, d.u32()?)),
        5 => {
            let (s, start, bufs) = (d.u8()?, d.u32()?, d.words()?);
            let r = if d.opt()? {
                Some((d.words()?, d.words()?))
            } else {
                None
            };
            b.op(&Op::ConstantBuffers(
                s,
                start,
                &bufs,
                r.as_ref().map(|(f, n)| (f.as_slice(), n.as_slice())),
            ));
        }
        6 => {
            let (s, start, v) = (d.u8()?, d.u32()?, d.words()?);
            b.op(&Op::Resources(s, start, &v));
        }
        7 => {
            let (s, start, v) = (d.u8()?, d.u32()?, d.words()?);
            b.op(&Op::Samplers(s, start, &v));
        }
        8 => {
            let v = d.words()?;
            b.op(&Op::Targets(&v, d.u32()?));
        }
        9 => {
            let s = d.u32()?;
            let f = [d.f32()?, d.f32()?, d.f32()?, d.f32()?];
            b.op(&Op::Blend(s, f, d.u32()?));
        }
        10 => b.op(&Op::Depth(d.u32()?, d.u32()?)),
        11 => b.op(&Op::Raster(d.u32()?)),
        12 => {
            let n = d.u32()?;
            let mut v = Vec::new();
            for _ in 0..n {
                v.push([d.f32()?, d.f32()?, d.f32()?, d.f32()?, d.f32()?, d.f32()?]);
            }
            b.op(&Op::Viewports(&v));
        }
        13 => {
            let n = d.u32()?;
            let mut v = Vec::new();
            for _ in 0..n {
                let a = d.arr::<4>()?;
                v.push(a.map(u32::cast_signed));
            }
            b.op(&Op::Scissors(&v));
        }
        14 => {
            let k = code_draw(d.u8()?);
            b.op(&Op::Draw(k, d.arr::<5>()?));
        }
        15 => {
            let v = d.u32()?;
            let c = [d.f32()?, d.f32()?, d.f32()?, d.f32()?];
            b.op(&Op::ClearTarget(v, c));
        }
        16 => b.op(&Op::ClearDepth(d.u32()?, d.u32()?, d.f32()?, d.u8()?)),
        17 => b.op(&Op::Copy(d.u32()?, d.u32()?)),
        18 => {
            let w: [u32; 5] = d.words()?.try_into().ok()?;
            b.op(&Op::Resolve(w));
        }
        19 => {
            let w: [u32; 7] = d.words()?.try_into().ok()?;
            let bx = if d.opt()? {
                Some(<[u32; 6]>::try_from(d.words()?).ok()?)
            } else {
                None
            };
            b.op(&Op::CopyRegion(w, bx));
        }
        20 => {
            let (id, sub) = (d.u32()?, d.u32()?);
            let bx = if d.opt()? {
                Some(<[u32; 6]>::try_from(d.words()?).ok()?)
            } else {
                None
            };
            let data = d.bytes_ref()?;
            b.op(&Op::Update(id, sub, bx, data, d.u32()?, d.u32()?));
        }
        21 => {
            let (id, sub, row, depth, len) = (d.u32()?, d.u32()?, d.u32()?, d.u32()?, d.u32()?);
            let spans = if d.opt()? {
                let n = d.u32()?;
                let mut s = Vec::new();
                for _ in 0..n {
                    s.push((d.u32()?, d.u32()?));
                }
                Some(s)
            } else {
                None
            };
            let data = st.maps.entry((id, sub)).or_default();
            data.resize(len as usize, 0);
            for _ in 0..d.u32()? {
                let o = d.u32()? as usize;
                let bytes = d.bytes()?;
                data.get_mut(o..o + bytes.len())?.copy_from_slice(&bytes);
            }
            b.op(&Op::Unmapped(id, sub, row, depth, data, spans.as_deref()));
        }
        DIRECT_UNMAPPED => {
            let (id, sub, row, depth, len) = (d.u32()?, d.u32()?, d.u32()?, d.u32()?, d.u32()?);
            let len = len as usize;
            if d.opt()? {
                let n = d.u32()?;
                let mut spans = Vec::new();
                // the bytes outside the spans are whatever the last record
                // left: the back end reads only the spans
                st.scratch.resize(len, 0);
                for _ in 0..n {
                    let (o, n) = (d.u32()?, d.u32()?);
                    if d.u8()? != 0 {
                        let bytes = d.take(n as usize)?;
                        st.scratch
                            .get_mut(o as usize..o as usize + bytes.len())?
                            .copy_from_slice(bytes);
                    }
                    spans.push((o, n));
                }
                b.op(&Op::Unmapped(
                    id,
                    sub,
                    row,
                    depth,
                    &st.scratch,
                    Some(&spans),
                ));
            } else {
                let data = d.take(len)?;
                b.op(&Op::Unmapped(id, sub, row, depth, data, None));
            }
        }
        22 => b.op(&Op::Begin(d.u32()?)),
        23 => b.op(&Op::End(d.u32()?)),
        24 => b.op(&Op::GenerateMips(d.u32()?)),
        25 => b.op(&Op::ClearState),
        26 => b.op(&Op::Flush),
        _ => return None,
    }
    Some(())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::gfx::SwapChainDesc;

    /// A small deterministic generator (xorshift64*).
    pub(crate) struct Rng(pub u64);

    impl Rng {
        pub(crate) fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }
        pub(crate) fn u32(&mut self) -> u32 {
            (self.next() >> 32) as u32
        }
        pub(crate) fn below(&mut self, n: usize) -> usize {
            (self.next() >> 33) as usize % n
        }
        pub(crate) fn f32(&mut self) -> f32 {
            // finite: from a random fraction
            f32::from(u16::try_from(self.u32() % 60_001).unwrap_or(0)) / 30.0 - 1000.0
        }
        pub(crate) fn words(&mut self, max: usize) -> Vec<u32> {
            (0..self.below(max + 1)).map(|_| self.u32()).collect()
        }
        pub(crate) fn bytes(&mut self, max: usize) -> Vec<u8> {
            (0..self.below(max + 1)).map(|_| self.u32() as u8).collect()
        }
        pub(crate) fn arr<const N: usize>(&mut self) -> [u32; N] {
            std::array::from_fn(|_| self.u32())
        }
    }

    /// Everything a back end sees of a call, as text. A discarding map's
    /// bytes outside its spans are undefined, so only the spans' count.
    pub(crate) fn describe(op: &Op<'_>) -> String {
        match op {
            Op::Unmapped(id, sub, row, depth, data, spans) => {
                let body: Vec<&[u8]> = match spans {
                    Some(s) => s
                        .iter()
                        .filter_map(|&(o, n)| data.get(o as usize..o as usize + n as usize))
                        .collect(),
                    None => vec![data],
                };
                format!(
                    "Unmapped({id}, {sub}, {row}, {depth}, len {}, {spans:?}, {body:?})",
                    data.len()
                )
            }
            op => format!("{op:?}"),
        }
    }

    /// The data a random call borrows.
    #[derive(Default)]
    struct Store {
        words: [Vec<u32>; 3],
        bytes: Vec<u8>,
        spans: Vec<(u32, u32)>,
        vps: Vec<[f32; 6]>,
        rects: Vec<[i32; 4]>,
    }

    /// The number of shapes `with_op` makes.
    pub(crate) const SHAPES: usize = 27;

    /// Calls `f` with the op of shape `shape % SHAPES` filled with random
    /// values.
    pub(crate) fn with_op<R>(r: &mut Rng, shape: usize, f: impl FnOnce(&Op<'_>) -> R) -> R {
        let s = Store {
            words: [r.words(9), r.words(9), r.words(9)],
            bytes: r.bytes(700),
            ..Store::default()
        };
        let len = s.bytes.len();
        let s = Store {
            spans: (0..r.below(4))
                .map(|_| {
                    let o = r.below(len + 1);
                    (o as u32, r.below(len - o + 1) as u32)
                })
                .collect(),
            vps: (0..r.below(3))
                .map(|_| std::array::from_fn(|_| r.f32()))
                .collect(),
            rects: (0..r.below(3))
                .map(|_| std::array::from_fn(|_| r.u32().cast_signed()))
                .collect(),
            ..s
        };
        let [w0, w1, w2] = &s.words;
        let some = r.below(2) == 0;
        let (id, sub, row, depth) = (r.u32(), r.u32(), r.u32(), r.u32());
        let boxed = some.then(|| r.arr::<6>());
        let kind = [
            DrawKind::Indexed,
            DrawKind::Plain,
            DrawKind::IndexedInstanced,
            DrawKind::Instanced,
        ][r.below(4)];
        let stage = b"vpg"[r.below(3)];
        let color = [r.f32(), r.f32(), r.f32(), r.f32()];
        let spans = some.then_some(s.spans.as_slice());
        let op = match shape % SHAPES {
            0 => Op::InputLayout(id),
            1 => Op::VertexBuffers(id, w0, w1, w2),
            2 => Op::IndexBuffer(id, sub, row),
            3 => Op::Topology(id),
            4 => Op::Shader(stage, id),
            5 => Op::ConstantBuffers(
                stage,
                id,
                w0,
                some.then_some((w1.as_slice(), w2.as_slice())),
            ),
            6 => Op::Resources(stage, id, w0),
            7 => Op::Samplers(stage, id, w0),
            8 => Op::Targets(w0, id),
            9 => Op::Blend(id, color, sub),
            10 => Op::Depth(id, sub),
            11 => Op::Raster(id),
            12 => Op::Viewports(&s.vps),
            13 => Op::Scissors(&s.rects),
            14 => Op::Draw(kind, r.arr::<5>()),
            15 => Op::ClearTarget(id, color),
            16 => Op::ClearDepth(id, sub, color[0], row as u8),
            17 => Op::Copy(id, sub),
            18 => Op::Resolve(r.arr::<5>()),
            19 => Op::CopyRegion(r.arr::<7>(), boxed),
            20 => Op::Update(id, sub, boxed, &s.bytes, row, depth),
            21 => Op::Unmapped(id, sub, row, depth, &s.bytes, spans),
            22 => Op::Begin(id),
            23 => Op::End(id),
            24 => Op::GenerateMips(id),
            25 => Op::ClearState,
            _ => Op::Flush,
        };
        f(&op)
    }

    /// A back end that writes down the calls it gets.
    #[derive(Default)]
    struct Log(Vec<String>);

    impl Backend for Log {
        fn name(&self) -> &'static str {
            "log"
        }
        fn create_device(&mut self, _: &SwapChainDesc, _: u32) -> u32 {
            0
        }
        fn back_buffer(&mut self, _: u32) -> u32 {
            0
        }
        fn create(&mut self, _: u32, _: &Create<'_>) -> u32 {
            0
        }
        fn release(&mut self, _: u32) {}
        fn op(&mut self, op: &Op<'_>) {
            self.0.push(describe(op));
        }
        fn read(&mut self, _: u32, _: u32, _: u32, _: &mut [u8]) -> bool {
            false
        }
        fn query_data(&mut self, _: u32, _: &mut [u8]) -> u32 {
            0
        }
        fn present(&mut self, _: u32, _: u32) -> u32 {
            0
        }
    }

    /// Plays `bytes` (records of `OP`) into a log.
    fn play(bytes: &[u8]) -> Vec<String> {
        let mut d = Dec { b: bytes, at: 0 };
        let mut log = Log::default();
        let mut st = OpState::default();
        while d.at < bytes.len() {
            assert_eq!(d.u8(), Some(OP));
            assert!(play_op(&mut d, &mut log, &mut st).is_some(), "at {}", d.at);
        }
        log.0
    }

    /// Every shape of `Op`, many random values each, through the queue's
    /// encoding and back: the decoder hands the back end what the layer
    /// gave.
    #[test]
    fn every_op_survives_the_wire() {
        let mut r = Rng(0x9e37_79b9_7f4a_7c15);
        let mut enc = Enc::default();
        let mut want = Vec::new();
        for round in 0..40 {
            for shape in 0..SHAPES {
                with_op(&mut r, shape + round, |op| {
                    encode_op(&mut enc, op, Unmapped::Direct);
                    want.push(describe(op));
                });
            }
        }
        let got = play(&enc.0);
        assert_eq!(got.len(), want.len());
        for (i, (got, want)) in got.iter().zip(&want).enumerate() {
            assert_eq!(got, want, "call {i}");
        }
    }

    /// The trace's form and the queue's name the same calls.
    #[test]
    fn the_trace_form_and_the_queue_form_agree_on_the_calls() {
        let mut r = Rng(0x1234_5678_9abc_def1);
        let mut direct = Enc::default();
        let mut diff = Enc::default();
        let mut maps = Maps::new();
        let mut n = 0;
        for round in 0..20 {
            for shape in 0..SHAPES {
                with_op(&mut r, shape + round, |op| {
                    encode_op(&mut direct, op, Unmapped::Direct);
                    encode_op(&mut diff, op, Unmapped::Diff(&mut maps));
                    n += 1;
                });
            }
        }
        let (a, b) = (play(&direct.0), play(&diff.0));
        assert_eq!(a.len(), n);
        assert_eq!(a.len(), b.len());
        for (i, (x, y)) in a.iter().zip(&b).enumerate() {
            // a whole-map record carries the same bytes in both; for
            // spans, both keep each span's bytes
            assert_eq!(x, y, "call {i}");
        }
    }

    /// A record cut anywhere is refused, not read past its end.
    #[test]
    fn a_cut_record_is_refused() {
        let mut r = Rng(77);
        let mut enc = Enc::default();
        let mut ends = Vec::new();
        for shape in 0..SHAPES {
            with_op(&mut r, shape, |op| {
                encode_op(&mut enc, op, Unmapped::Direct);
            });
            ends.push(enc.0.len());
        }
        let mut start = 0;
        for end in ends {
            for cut in start + 1..end {
                let mut d = Dec {
                    b: &enc.0[start..cut],
                    at: 0,
                };
                assert_eq!(d.u8(), Some(OP));
                let mut log = Log::default();
                assert!(
                    play_op(&mut d, &mut log, &mut OpState::default()).is_none(),
                    "cut at {cut} of {start}..{end}"
                );
            }
            start = end;
        }
    }

    /// Every shape of `Create` through the encoding and back.
    #[test]
    fn every_create_survives_the_wire() {
        let mut r = Rng(0xdead_beef_cafe_f00d);
        for round in 0..60usize {
            let desc6 = r.arr::<6>();
            let init_bytes = r.bytes(300);
            let words = r.words(12);
            let subs: Vec<(u32, u32, Vec<u8>)> = (0..r.below(4))
                .map(|_| (r.u32(), r.u32(), r.bytes(100)))
                .collect();
            let els: Vec<Element> = (0..r.below(5))
                .map(|i| Element {
                    semantic: format!("SEM{i}"),
                    index: r.u32(),
                    format: r.u32(),
                    slot: r.u32(),
                    offset: r.u32(),
                    per_instance: r.below(2) == 0,
                    step: r.u32(),
                })
                .collect();
            let code = r.bytes(500);
            let dims = (round % 3 + 1) as u8;
            let q = r.arr::<2>();
            let kinds = [
                StateKind::Blend,
                StateKind::Depth,
                StateKind::Raster,
                StateKind::Sampler,
            ];
            let cases = [
                Create::Buffer {
                    desc: desc6,
                    init: None,
                },
                Create::Buffer {
                    desc: desc6,
                    init: Some(&init_bytes),
                },
                Create::Texture {
                    dims,
                    desc: &words,
                    init: &subs,
                },
                Create::View {
                    class: r.below(6),
                    resource: r.u32(),
                    desc: None,
                },
                Create::View {
                    class: r.below(6),
                    resource: r.u32(),
                    desc: Some(&init_bytes),
                },
                Create::Shader {
                    stage: b"vpghdc"[r.below(6)],
                    bytecode: &code,
                },
                Create::Layout {
                    elements: &els,
                    bytecode: &code,
                },
                Create::State {
                    kind: kinds[r.below(4)],
                    desc: &init_bytes,
                },
                Create::Query(q),
            ];
            for what in cases {
                let id = r.u32();
                let mut e = Enc::default();
                encode_create(&mut e, id, &what);
                let mut d = Dec { b: &e.0, at: 0 };
                assert_eq!(d.u8(), Some(CREATE));
                assert_eq!(d.u32(), Some(id));
                let got = decode_create(&mut d, |c| format!("{c:?}")).expect("a record");
                assert_eq!(got, format!("{what:?}"));
                assert_eq!(d.at, e.0.len(), "all of the record read: {what:?}");
            }
        }
    }
}
