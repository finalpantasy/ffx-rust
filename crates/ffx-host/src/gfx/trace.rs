//! The back end's calls on file, and frames as pictures (docs/host.md,
//! "The wgpu back end"):
//!
//! - `FFX_HOST_GFX_TRACE=<file>`: every call the layer makes on its back
//!   end ([`super::Backend`]) goes into `<file>` as well ([`Tee`]), with
//!   its arguments and data. [`replay`] plays such a file into another back
//!   end: the same frames drawn by Direct3D 11 and by wgpu on one GPU, for
//!   pixel parity without a second run of the game (`examples/gfx-replay.rs`,
//!   `tools/m6/host-parity.py`).
//! - `FFX_HOST_GFX_SHOTS=<dir>`: the back buffer of every
//!   `FFX_HOST_GFX_SHOT_EVERY`-th `Present` (default 100) as
//!   `<dir>/present-NNNNN.png`, taken before the `Present` as the harness's
//!   shots are.
//! - `FFX_HOST_GFX_FRAMEHASH=<file>`: a line per `Present` (its number, the
//!   milliseconds since the first, a hash of the back buffer and how many
//!   pixels differ from the `Present` before): how often the picture really
//!   changes, for measuring motion that steps at the game's 30 Hz
//!   (docs/fps-unlock.md, "Smoothness"). A test switch; the back buffer is
//!   read back on every `Present`.
//!
//! The file is the magic, then one record per call: a tag byte and the
//! call's fields, numbers little-endian, byte strings with a 32-bit length.

// Lengths are those of the game's buffers and lists (far below 4 GiB);
// one arm per call.
#![allow(clippy::cast_possible_truncation, clippy::too_many_lines)]

use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use ffx_gfx::Subresource;

use super::wire::{
    BACK_BUFFER, CREATE, DEVICE, Dec, Enc, Maps, OP, OpState, PRESENT, QUERY, READ, READ_TEXTURE,
    RELEASE, Unmapped, decode_create, encode_create, encode_op, play_op,
};
use super::{Backend, Create, Op, SwapChainDesc};

/// The trace file's first bytes.
pub const MAGIC: &[u8; 8] = b"FFXGFXT1";

/// A back end that writes every call to a trace file before passing it
/// on.
pub struct Tee {
    inner: Box<dyn Backend>,
    out: Option<BufWriter<std::fs::File>>,
    buf: Enc,
    maps: Maps,
}

impl Tee {
    /// The trace file at `path`, begun.
    ///
    /// # Errors
    /// When the file can't be made.
    pub fn create(path: &Path) -> std::io::Result<BufWriter<std::fs::File>> {
        let mut out = BufWriter::with_capacity(1 << 20, std::fs::File::create(path)?);
        out.write_all(MAGIC)?;
        Ok(out)
    }

    /// `inner`, its calls also written to `out` (from [`Tee::create`]).
    #[must_use]
    pub fn wrap(inner: Box<dyn Backend>, out: BufWriter<std::fs::File>) -> Self {
        Self {
            inner,
            out: Some(out),
            buf: Enc::default(),
            maps: Maps::new(),
        }
    }

    fn emit(&mut self, f: impl FnOnce(&mut Enc)) {
        self.buf.0.clear();
        f(&mut self.buf);
        self.write_buf();
    }

    fn write_buf(&mut self) {
        if let Some(out) = self.out.as_mut()
            && out.write_all(&self.buf.0).is_err()
        {
            crate::log::note("gfx trace: write failed; trace ends here");
            self.out = None;
        }
    }
}

impl Backend for Tee {
    fn name(&self) -> &'static str {
        self.inner.name()
    }
    fn xr_present(&mut self, frame: &crate::xr::Frame) {
        self.inner.xr_present(frame);
    }
    fn create_device(&mut self, desc: &SwapChainDesc, flags: u32) -> u32 {
        self.emit(|e| {
            e.u8(DEVICE).words(&desc.0).u32(flags);
        });
        self.inner.create_device(desc, flags)
    }
    fn back_buffer(&mut self, id: u32) -> u32 {
        self.emit(|e| {
            e.u8(BACK_BUFFER).u32(id);
        });
        self.inner.back_buffer(id)
    }
    fn create(&mut self, id: u32, what: &Create<'_>) -> u32 {
        self.emit(|e| encode_create(e, id, what));
        self.inner.create(id, what)
    }
    fn release(&mut self, id: u32) {
        self.emit(|e| {
            e.u8(RELEASE).u32(id);
        });
        self.inner.release(id);
    }
    fn op(&mut self, op: &Op<'_>) {
        self.buf.0.clear();
        encode_op(&mut self.buf, op, Unmapped::Diff(&mut self.maps));
        self.write_buf();
        self.inner.op(op);
    }
    fn read(&mut self, id: u32, sub: u32, row: u32, out: &mut [u8]) -> bool {
        self.emit(|e| {
            e.u8(READ).u32(id).u32(sub).u32(row).u32(out.len() as u32);
        });
        self.inner.read(id, sub, row, out)
    }
    fn query_data(&mut self, id: u32, out: &mut [u8]) -> u32 {
        self.emit(|e| {
            e.u8(QUERY).u32(id).u32(out.len() as u32);
        });
        self.inner.query_data(id, out)
    }
    fn present(&mut self, sync: u32, flags: u32) -> u32 {
        self.emit(|e| {
            e.u8(PRESENT).u32(sync).u32(flags);
        });
        if let Some(out) = self.out.as_mut() {
            let _ = out.flush();
        }
        self.inner.present(sync, flags)
    }
    fn back_buffer_size(&self) -> Option<(u32, u32)> {
        self.inner.back_buffer_size()
    }
    fn preserves_present_aspect(&self) -> bool {
        self.inner.preserves_present_aspect()
    }
    fn back_buffer_image(&mut self) -> Option<(u32, u32, Vec<u8>)> {
        self.inner.back_buffer_image()
    }
    fn read_texture(&mut self, id: u32, desc: &[u32; 11]) -> Option<Vec<Subresource>> {
        self.emit(|e| {
            e.u8(READ_TEXTURE).u32(id).words(desc);
        });
        self.inner.read_texture(id, desc)
    }
    fn object(&self, id: u32) -> Option<usize> {
        self.inner.object(id)
    }
}

/// What [`replay`] did.
#[derive(Debug, Default)]
pub struct Replayed {
    /// Calls played.
    pub calls: u64,
    /// `Present`s played.
    pub presents: u32,
    /// The pictures written.
    pub shots: Vec<PathBuf>,
    /// The device's `HRESULT`.
    pub device: u32,
    /// Objects the back end refused to make: (`HRESULT`, what), the first
    /// few, and how many in all.
    pub refused: Vec<(u32, String)>,
    /// How many objects were refused.
    pub refused_count: u64,
}

/// Plays the trace `bytes` into `backend`. `shot(n)` says whether to save
/// the back buffer before `Present` number `n` (from 1) into `dir`;
/// `stop` ends the replay after that many `Present`s.
///
/// # Errors
/// A trace that doesn't parse, or a picture that can't be written.
pub fn replay(
    bytes: &[u8],
    backend: &mut dyn Backend,
    dir: &Path,
    shot: &dyn Fn(u32) -> bool,
    stop: Option<u32>,
) -> Result<Replayed, String> {
    if bytes.get(..8) != Some(&MAGIC[..]) {
        return Err("not a gfx trace".into());
    }
    let mut d = Dec { b: bytes, at: 8 };
    let mut r = Replayed::default();
    let mut state = OpState::default();
    while d.at < bytes.len() {
        let at = d.at;
        play(&mut d, backend, dir, shot, &mut r, &mut state)
            .ok_or_else(|| format!("trace: bad record at byte {at}"))??;
        r.calls += 1;
        if stop.is_some_and(|s| r.presents >= s) {
            break;
        }
    }
    Ok(r)
}

fn play(
    d: &mut Dec<'_>,
    b: &mut dyn Backend,
    dir: &Path,
    shot: &dyn Fn(u32) -> bool,
    r: &mut Replayed,
    state: &mut OpState,
) -> Option<Result<(), String>> {
    match d.u8()? {
        DEVICE => {
            let mut desc: [u32; 15] = d.words()?.try_into().ok()?;
            // a replay draws offscreen: the recorded run's window is gone
            desc[11] = 0;
            let flags = d.u32()?;
            r.device = b.create_device(&SwapChainDesc(desc), flags);
        }
        BACK_BUFFER => {
            b.back_buffer(d.u32()?);
        }
        CREATE => {
            let id = d.u32()?;
            let (hr, what) = play_create(d, b, id)?;
            if hr >> 31 != 0 {
                r.refused_count += 1;
                if r.refused.len() < 16 {
                    r.refused.push((hr, what));
                }
            }
        }
        RELEASE => b.release(d.u32()?),
        OP => play_op(d, b, state)?,
        READ => {
            let (id, sub, row, len) = (d.u32()?, d.u32()?, d.u32()?, d.u32()?);
            let mut out = vec![0u8; len as usize];
            b.read(id, sub, row, &mut out);
        }
        QUERY => {
            let (id, len) = (d.u32()?, d.u32()?);
            let mut out = vec![0u8; len as usize];
            b.query_data(id, &mut out);
        }
        PRESENT => {
            let (sync, flags) = (d.u32()?, d.u32()?);
            let n = r.presents + 1;
            if shot(n)
                && let Some((w, h, bgra)) = b.back_buffer_image()
            {
                let path = dir.join(format!("present-{n:05}.png"));
                if let Err(e) = write_png(&path, w, h, &bgra) {
                    return Some(Err(format!("{}: {e}", path.display())));
                }
                r.shots.push(path);
            }
            b.present(sync, flags);
            r.presents = n;
        }
        READ_TEXTURE => {
            let id = d.u32()?;
            let w = d.words()?;
            let desc: [u32; 11] = w.try_into().ok()?;
            b.read_texture(id, &desc);
        }
        _ => return None,
    }
    Some(Ok(()))
}

fn play_create(d: &mut Dec<'_>, b: &mut dyn Backend, id: u32) -> Option<(u32, String)> {
    decode_create(d, |what| {
        let hr = b.create(id, what);
        let text = format!("{what:?}");
        (hr, text.chars().take(200).collect::<String>())
    })
}

/// Reads a whole trace file.
///
/// # Errors
/// When it can't be read.
pub fn read_file(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut v = Vec::new();
    std::fs::File::open(path)?.read_to_end(&mut v)?;
    Ok(v)
}

/// The `FFX_HOST_GFX_SHOTS` settings: the folder and every how many
/// `Present`s.
#[must_use]
pub fn shots_from_env() -> Option<(PathBuf, u32)> {
    let dir = std::env::var_os("FFX_HOST_GFX_SHOTS").filter(|v| !v.is_empty())?;
    let every = std::env::var("FFX_HOST_GFX_SHOT_EVERY")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n: &u32| n > 0)
        .unwrap_or(100);
    Some((PathBuf::from(dir), every))
}

/// `FFX_HOST_GFX_FRAMEHASH`: one line per `Present` with the picture's hash
/// and how many pixels changed since the one before.
#[derive(Debug)]
pub struct FrameHash {
    out: BufWriter<std::fs::File>,
    start: std::time::Instant,
    n: u64,
    prev: Vec<u8>,
}

impl FrameHash {
    /// The file named by `FFX_HOST_GFX_FRAMEHASH`, if set and creatable.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let path = std::env::var_os("FFX_HOST_GFX_FRAMEHASH").filter(|v| !v.is_empty())?;
        Self::create(Path::new(&path))
    }

    /// A hash file at `path`.
    #[must_use]
    pub fn create(path: &Path) -> Option<Self> {
        let mut out = BufWriter::new(std::fs::File::create(path).ok()?);
        writeln!(out, "present	ms	hash	diff_pixels").ok()?;
        Some(Self {
            out,
            start: std::time::Instant::now(),
            n: 0,
            prev: Vec::new(),
        })
    }

    /// Records one back buffer.
    pub fn record(&mut self, bgra: &[u8]) {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for c in bgra.chunks(8) {
            let mut w = [0u8; 8];
            w[..c.len()].copy_from_slice(c);
            hash = (hash ^ u64::from_le_bytes(w)).wrapping_mul(0x0100_0000_01b3_u64);
            hash ^= hash >> 29;
        }
        let diff = if self.prev.len() == bgra.len() {
            let (old, _) = self.prev.as_chunks::<4>();
            let (new, _) = bgra.as_chunks::<4>();
            old.iter().zip(new).filter(|(a, b)| a != b).count()
        } else {
            bgra.len() / 4
        };
        self.prev.clear();
        self.prev.extend_from_slice(bgra);
        self.n += 1;
        let ms = self.start.elapsed().as_secs_f64() * 1000.0;
        let _ = writeln!(self.out, "{}	{ms:.3}	{hash:016x}	{diff}", self.n);
        let _ = self.out.flush();
    }
}

/// Writes `w` x `h` BGRA rows as an RGB PNG (stored, uncompressed blocks
/// through `miniz_oxide`).
///
/// # Errors
/// When the file can't be written.
pub fn write_png(path: &Path, w: u32, h: u32, bgra: &[u8]) -> std::io::Result<()> {
    let mut raw = Vec::with_capacity((w as usize * 3 + 1) * h as usize);
    for row in bgra.chunks_exact(w as usize * 4).take(h as usize) {
        raw.push(0);
        for px in row.as_chunks::<4>().0 {
            raw.extend_from_slice(&[px[2], px[1], px[0]]);
        }
    }
    let z = miniz_oxide::deflate::compress_to_vec_zlib(&raw, 3);
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |tag: &[u8; 4], body: &[u8]| {
        png.extend_from_slice(&u32::try_from(body.len()).unwrap_or(0).to_be_bytes());
        let mut c = tag.to_vec();
        c.extend_from_slice(body);
        png.extend_from_slice(&c);
        png.extend_from_slice(&crc32(&c).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    std::fs::write(path, png)
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
    }
    !c
}

#[cfg(test)]
mod tests {
    use ffx_gfx::{DrawKind, Element, StateKind};

    use super::*;

    /// Records what it is given, to compare a replay with the original
    /// calls.
    #[derive(Default)]
    struct Log(Vec<String>);

    impl Backend for Log {
        fn name(&self) -> &'static str {
            "log"
        }
        fn create_device(&mut self, d: &SwapChainDesc, f: u32) -> u32 {
            self.0.push(format!("device {d:?} {f}"));
            0
        }
        fn back_buffer(&mut self, id: u32) -> u32 {
            self.0.push(format!("bb {id}"));
            0
        }
        fn create(&mut self, id: u32, what: &Create<'_>) -> u32 {
            self.0.push(format!("create {id} {what:?}"));
            0
        }
        fn release(&mut self, id: u32) {
            self.0.push(format!("release {id}"));
        }
        fn op(&mut self, op: &Op<'_>) {
            self.0.push(format!("op {op:?}"));
        }
        fn read(&mut self, id: u32, sub: u32, row: u32, out: &mut [u8]) -> bool {
            self.0.push(format!("read {id} {sub} {row} {}", out.len()));
            false
        }
        fn query_data(&mut self, id: u32, out: &mut [u8]) -> u32 {
            self.0.push(format!("query {id} {}", out.len()));
            0
        }
        fn present(&mut self, s: u32, f: u32) -> u32 {
            self.0.push(format!("present {s} {f}"));
            0
        }
        fn back_buffer_size(&self) -> Option<(u32, u32)> {
            Some((640, 360))
        }
        fn preserves_present_aspect(&self) -> bool {
            true
        }
    }

    #[test]
    fn a_trace_forwards_present_geometry() {
        let tee = Tee {
            inner: Box::new(Log::default()),
            out: None,
            buf: Enc::default(),
            maps: Maps::new(),
        };
        assert_eq!(tee.back_buffer_size(), Some((640, 360)));
        assert!(tee.preserves_present_aspect());
    }

    #[test]
    fn a_trace_replays_the_calls_it_recorded() {
        let dir = std::env::temp_dir().join(format!("ffx-trace-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.trace");
        let calls = |b: &mut dyn Backend| {
            b.create_device(
                &SwapChainDesc([7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 0, 7, 7, 7]),
                2,
            );
            b.back_buffer(9);
            b.create(
                10,
                &Create::Buffer {
                    desc: [64, 2, 1, 1, 0, 0],
                    init: Some(&[1, 2, 3]),
                },
            );
            b.create(
                11,
                &Create::Texture {
                    dims: 2,
                    desc: &[4, 4, 1, 1, 28, 1, 0, 0, 8, 0, 0],
                    init: &[(16, 0, vec![5; 64])],
                },
            );
            b.create(
                12,
                &Create::Layout {
                    elements: &[Element {
                        semantic: "POSITION".into(),
                        index: 0,
                        format: 6,
                        slot: 0,
                        offset: 0,
                        per_instance: false,
                        step: 0,
                    }],
                    bytecode: b"DXBC",
                },
            );
            b.create(
                13,
                &Create::State {
                    kind: StateKind::Raster,
                    desc: &[3, 0, 0, 0],
                },
            );
            b.op(&Op::VertexBuffers(0, &[10], &[12], &[0]));
            b.op(&Op::ConstantBuffers(b'p', 1, &[10], Some((&[0], &[16]))));
            b.op(&Op::Viewports(&[[0.0, 0.0, 640.0, 480.0, 0.0, 1.0]]));
            b.op(&Op::Scissors(&[[-1, 2, 3, 4]]));
            b.op(&Op::Draw(DrawKind::IndexedInstanced, [1, 2, 3, 4, 5]));
            // a discarding map: only the runs are defined (the rest of
            // the trace's copy stays zero)
            let mut discard = [0u8; 64];
            discard[4..12].fill(9);
            b.op(&Op::Unmapped(10, 0, 64, 64, &discard, Some(&[(4, 8)])));
            b.op(&Op::Unmapped(10, 0, 0, 0, &[7; 600], None));
            let mut changed = [7u8; 600];
            changed[300] = 1;
            b.op(&Op::Unmapped(10, 0, 0, 0, &changed, None));
            b.op(&Op::Update(
                11,
                0,
                Some([0, 0, 0, 4, 4, 1]),
                &[1; 64],
                16,
                0,
            ));
            b.op(&Op::CopyRegion([1, 2, 3, 4, 5, 6, 7], None));
            b.op(&Op::ClearDepth(5, 3, 0.5, 7));
            b.op(&Op::ClearState);
            let mut buf = [0u8; 8];
            b.query_data(14, &mut buf);
            b.present(1, 0);
            b.release(10);
        };
        let mut tee = Tee::wrap(Box::new(Log::default()), Tee::create(&path).unwrap());
        calls(&mut tee);
        drop(tee);
        let mut direct = Log::default();
        calls(&mut direct);
        let mut replayed = Log::default();
        let r = replay(
            &read_file(&path).unwrap(),
            &mut replayed,
            &dir,
            &|_| false,
            None,
        )
        .unwrap();
        assert_eq!(replayed.0, direct.0);
        assert_eq!(r.presents, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn frame_hash_counts_the_pixels_that_changed() {
        let dir = std::env::temp_dir().join(format!("ffx-framehash-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("frames.tsv");
        let mut h = FrameHash::create(&path).unwrap();
        let mut a = vec![0u8; 4 * 100];
        h.record(&a);
        h.record(&a);
        a[4 * 7] = 9;
        a[4 * 8 + 3] = 1;
        h.record(&a);
        // a picture of another size counts every pixel
        h.record(&a[..4 * 50]);
        drop(h);
        let text = std::fs::read_to_string(&path).unwrap();
        let rows: Vec<Vec<&str>> = text
            .lines()
            .skip(1)
            .map(|l| l.split('\t').collect())
            .collect();
        assert_eq!(rows.len(), 4);
        let diff: Vec<&str> = rows.iter().map(|r| r[3]).collect();
        assert_eq!(diff, ["100", "0", "2", "50"]);
        // the same picture hashes the same, a changed one does not
        assert_eq!(rows[0][2], rows[1][2]);
        assert_ne!(rows[1][2], rows[2][2]);
        assert_eq!(rows[3][0], "4");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crc_matches_the_png_reference() {
        // the CRC of "IEND" every PNG ends with
        assert_eq!(crc32(b"IEND"), 0xae42_6082);
    }
}
