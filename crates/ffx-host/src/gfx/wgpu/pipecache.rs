//! What the wgpu back end keeps on disk so a pipeline is not made for the
//! first time while the game is drawing (docs/host.md, "Pipeline cache and
//! warm-up"):
//!
//! - the driver's pipeline cache (wgpu's `PipelineCache`, Vulkan only; the
//!   D3D12 driver keeps its own), wrapped with a header that names the
//!   adapter, driver and executable it was made on and a checksum, so a
//!   cache from another driver, another build or a damaged file is ignored;
//! - the warm-up list: the pipelines a session made, as their inputs (the
//!   shader bytecode, the vertex layout, the blend, depth and raster
//!   descriptions, the attachment formats), so the next session can make
//!   them on a worker thread at start-up instead of in a frame.
//!
//! A file that does not read back exactly is ignored, never trusted: the
//! worst a bad file does is cost the first-use hitch it was meant to save.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ::wgpu as w;
use ffx_gfx::Element;

/// The header of a file: magic, kind, key, payload length, payload checksum.
const MAGIC: [u8; 8] = *b"FFXPIPE1";
const HEADER: usize = 8 + 4 + 8 + 8 + 8;
/// The most pipelines the warm-up list keeps.
pub(super) const MAX_RECIPES: usize = 3000;
/// The largest file read back.
const MAX_FILE: u64 = 192 << 20;

/// The bytes before a file's payload.
#[cfg(test)]
pub(super) fn header_len() -> usize {
    HEADER
}

/// The kinds of file ([`wrap`]).
pub(super) const KIND_DRIVER: [u8; 4] = *b"DRV1";
pub(super) const KIND_WARMUP: [u8; 4] = *b"WRM1";

/// Whether the disk caches are on (`FFX_HOST_PIPELINE_CACHE=0` turns them
/// off).
pub(super) fn enabled(folder_given: bool) -> bool {
    enabled_with(
        std::env::var("FFX_HOST_PIPELINE_CACHE").ok().as_deref(),
        folder_given,
    )
}

/// [`enabled`] for a given value of the variable.
fn enabled_with(value: Option<&str>, folder_given: bool) -> bool {
    // the tests leave the user's folder alone unless they name one
    if cfg!(test) && !folder_given {
        return false;
    }
    value.is_none_or(|v| v != "0")
}

/// Whether the warm-up worker runs (`FFX_HOST_WARMUP=1` turns it on; it is
/// off unless asked for, as no timing yet shows it helps).
pub(super) fn warmup_enabled() -> bool {
    warmup_with(std::env::var("FFX_HOST_WARMUP").ok().as_deref())
}

fn warmup_with(value: Option<&str>) -> bool {
    value == Some("1")
}

/// The folder of the caches: `FFX_HOST_PIPELINE_CACHE_DIR`, else the
/// user's cache folder.
pub(super) fn dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("FFX_HOST_PIPELINE_CACHE_DIR")
        && !d.is_empty()
    {
        return Some(PathBuf::from(d));
    }
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library").join("Caches"))
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
    }?;
    Some(base.join("ffx-rust").join("pipeline-cache"))
}

fn fnv(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for &b in *p {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        // the parts stay apart
        h ^= 0xff;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// What the warm-up list is for: the API and the GPU (not the driver or
/// the build: the list holds inputs, which stay good across both).
pub(super) fn warm_identity(info: &w::AdapterInfo) -> u64 {
    fnv(&[
        format!(
            "{:?}|{}|{}|{}",
            info.backend, info.name, info.vendor, info.device
        )
        .as_bytes(),
        &[1],
    ])
}

/// What the driver's cache is for: the API, the GPU, the driver, this
/// crate's version and the running executable (its size and time, which a
/// rebuild against another wgpu changes too).
pub(super) fn driver_identity(info: &w::AdapterInfo) -> u64 {
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| {
            let secs = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            format!("{}:{secs}", m.len())
        })
        .unwrap_or_default();
    fnv(&[
        format!(
            "{:?}|{}|{}|{}|{}|{}",
            info.backend, info.name, info.vendor, info.device, info.driver, info.driver_info
        )
        .as_bytes(),
        exe.as_bytes(),
        env!("CARGO_PKG_VERSION").as_bytes(),
    ])
}

/// `payload` behind a header that names its kind and key and checksums it.
pub(super) fn wrap(kind: [u8; 4], key: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + payload.len());
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&kind);
    out.extend_from_slice(&key.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(&fnv(&[payload]).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// The payload of a file made by [`wrap`] with this kind and key; `None`
/// for anything else (another kind, key or version, a cut or damaged
/// file).
pub(super) fn unwrap(kind: [u8; 4], key: u64, bytes: &[u8]) -> Option<&[u8]> {
    let head = bytes.get(..HEADER)?;
    if head[..8] != MAGIC || head[8..12] != kind {
        return None;
    }
    let got_key = u64::from_le_bytes(head[12..20].try_into().ok()?);
    let len = u64::from_le_bytes(head[20..28].try_into().ok()?);
    let sum = u64::from_le_bytes(head[28..36].try_into().ok()?);
    let payload = bytes.get(HEADER..)?;
    (got_key == key && len == payload.len() as u64 && sum == fnv(&[payload])).then_some(payload)
}

/// The file's bytes, if it is there and not absurdly big.
pub(super) fn read_file(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE {
        return None;
    }
    std::fs::read(path).ok()
}

/// The ticket of the next ordered write.
static TICKETS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// The newest ticket written to each file.
static WRITTEN: std::sync::Mutex<Vec<(PathBuf, u64)>> = std::sync::Mutex::new(Vec::new());

/// A ticket for [`write_ordered`], taken when the data is chosen.
pub(super) fn ticket() -> u64 {
    TICKETS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// [`write_file`] one at a time, and not at all when a write with a newer
/// ticket has already reached `path`: writes started on threads may end in
/// any order, and the older data must not replace the newer. Whether it
/// wrote.
pub(super) fn write_ordered(path: &Path, ticket: u64, bytes: &[u8]) -> std::io::Result<bool> {
    let mut written = WRITTEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let slot = written.iter().position(|(p, _)| p == path);
    if slot.is_some_and(|i| written[i].1 > ticket) {
        return Ok(false);
    }
    write_file(path, bytes)?;
    match slot {
        Some(i) => written[i].1 = ticket,
        None => written.push((path.to_path_buf(), ticket)),
    }
    Ok(true)
}

/// The most the driver caches of all adapters may take in the folder.
const MAX_DRIVER_BYTES: u64 = 512 << 20;

/// Removes the driver caches of other keys for this API (`keep` is the
/// current file's name), then the oldest of the rest while the folder's
/// driver caches take more than [`MAX_DRIVER_BYTES`]: a rebuilt executable
/// or a new driver makes a new key and the old file is never read again.
pub(super) fn prune_driver_files(dir: &Path, tag: &str, keep: &str) {
    let own = format!("driver-{tag}-");
    let mut left: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.filter_map(Result::ok) {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.starts_with("driver-") || !name.ends_with(".bin") || name == keep {
            continue;
        }
        if name.starts_with(&own) {
            let _ = std::fs::remove_file(e.path());
        } else if let Ok(m) = e.metadata() {
            left.push((
                m.modified().unwrap_or(std::time::UNIX_EPOCH),
                m.len(),
                e.path(),
            ));
        }
    }
    let kept = std::fs::metadata(dir.join(keep)).map_or(0, |m| m.len());
    let mut total = kept + left.iter().map(|l| l.1).sum::<u64>();
    left.sort();
    for (_, len, path) in left {
        if total <= MAX_DRIVER_BYTES {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total -= len;
        }
    }
}

/// Writes so far: each write has a temporary name of its own, as two threads
/// may write the same file.
static WRITES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Writes `bytes` to `path` whole or not at all (a temporary file beside
/// it, then a rename), making the folder if needed.
pub(super) fn write_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let n = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp{}-{n}", std::process::id()));
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// The texture formats a recorded pipeline can name (the ones games draw
/// to); a pipeline with another is not recorded.
const FORMATS: [w::TextureFormat; 36] = {
    use w::TextureFormat as F;
    [
        F::Rgba32Float,
        F::Rgba32Uint,
        F::Rgba32Sint,
        F::Rgba16Float,
        F::Rgba16Unorm,
        F::Rgba16Uint,
        F::Rgba16Snorm,
        F::Rgba16Sint,
        F::Rg32Float,
        F::Rg32Uint,
        F::Rg32Sint,
        F::Depth32FloatStencil8,
        F::Depth24PlusStencil8,
        F::Rgb10a2Unorm,
        F::Rgb10a2Uint,
        F::Rg11b10Ufloat,
        F::Rgba8Unorm,
        F::Rgba8UnormSrgb,
        F::Rgba8Uint,
        F::Rgba8Snorm,
        F::Rgba8Sint,
        F::Rg16Float,
        F::Rg16Unorm,
        F::Rg16Uint,
        F::Rg16Snorm,
        F::Rg16Sint,
        F::Depth32Float,
        F::R32Float,
        F::R32Uint,
        F::R32Sint,
        F::Rg8Unorm,
        F::Depth16Unorm,
        F::R16Float,
        F::R8Unorm,
        F::Bgra8Unorm,
        F::Bgra8UnormSrgb,
    ]
};

fn format_code(f: Option<w::TextureFormat>) -> Option<u8> {
    match f {
        None => Some(u8::MAX),
        Some(f) => FORMATS.iter().position(|x| *x == f).map(|i| i as u8),
    }
}

#[allow(clippy::option_option)] // None: no such code; Some(None): no format
fn format_of(code: u8) -> Option<Option<w::TextureFormat>> {
    if code == u8::MAX {
        return Some(None);
    }
    FORMATS.get(code as usize).map(|f| Some(*f))
}

/// One pipeline, as its inputs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Recipe {
    pub vs: Arc<[u8]>,
    pub ps: Option<Arc<[u8]>>,
    pub elements: Vec<Element>,
    pub blend: Option<Vec<u8>>,
    pub depth: Option<Vec<u8>>,
    pub raster: Option<Vec<u8>>,
    pub topology: u32,
    pub index_code: u32,
    pub sample_mask: u32,
    pub strides: Vec<u32>,
    pub colors: Vec<Option<w::TextureFormat>>,
    pub depth_format: Option<w::TextureFormat>,
    pub samples: u32,
    pub indexed: bool,
}

impl Recipe {
    /// Whether the pipeline can be written down (its formats are known).
    pub(super) fn recordable(&self) -> bool {
        format_code(self.depth_format).is_some()
            && self.colors.iter().all(|c| format_code(*c).is_some())
    }

    /// A number for the recipe: the same inputs, the same number.
    pub(super) fn id(&self) -> u64 {
        let mut b = Vec::new();
        let mut blobs = Blobs::default();
        self.encode(&mut b, &mut blobs);
        fnv(&[
            &b,
            &fnv(&[&self.vs]).to_le_bytes(),
            &{ self.ps.as_ref().map_or(0, |p| fnv(&[p])) }.to_le_bytes(),
        ])
    }

    fn encode(&self, out: &mut Vec<u8>, blobs: &mut Blobs) {
        put_u32(out, blobs.add(&self.vs));
        put_u32(out, self.ps.as_ref().map_or(u32::MAX, |p| blobs.add(p)));
        put_u32(out, self.elements.len() as u32);
        for e in &self.elements {
            put_bytes(out, e.semantic.as_bytes());
            for v in [e.index, e.format, e.slot, e.offset] {
                put_u32(out, v);
            }
            out.push(u8::from(e.per_instance));
            put_u32(out, e.step);
        }
        for d in [&self.blend, &self.depth, &self.raster] {
            match d {
                Some(d) => {
                    out.push(1);
                    put_bytes(out, d);
                }
                None => out.push(0),
            }
        }
        for v in [self.topology, self.index_code, self.sample_mask] {
            put_u32(out, v);
        }
        put_u32(out, self.strides.len() as u32);
        for s in &self.strides {
            put_u32(out, *s);
        }
        put_u32(out, self.colors.len() as u32);
        for c in &self.colors {
            out.push(format_code(*c).unwrap_or(u8::MAX));
        }
        out.push(format_code(self.depth_format).unwrap_or(u8::MAX));
        put_u32(out, self.samples);
        out.push(u8::from(self.indexed));
    }

    fn decode(r: &mut Reader, blobs: &[Arc<[u8]>]) -> Option<Self> {
        let vs = blobs.get(r.u32()? as usize)?.clone();
        let ps = match r.u32()? {
            u32::MAX => None,
            i => Some(blobs.get(i as usize)?.clone()),
        };
        let n = r.u32()? as usize;
        if n > 64 {
            return None;
        }
        let mut elements = Vec::with_capacity(n);
        for _ in 0..n {
            let semantic = String::from_utf8(r.bytes()?.to_vec()).ok()?;
            let (index, format, slot, offset) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
            let per_instance = r.u8()? != 0;
            let step = r.u32()?;
            elements.push(Element {
                semantic,
                index,
                format,
                slot,
                offset,
                per_instance,
                step,
            });
        }
        let mut descs = [None, None, None];
        for d in &mut descs {
            *d = match r.u8()? {
                0 => None,
                1 => Some(r.bytes()?.to_vec()),
                _ => return None,
            };
        }
        let [blend, depth, raster] = descs;
        let (topology, index_code, sample_mask) = (r.u32()?, r.u32()?, r.u32()?);
        let n = r.u32()? as usize;
        if n > 64 {
            return None;
        }
        let strides = (0..n).map(|_| r.u32()).collect::<Option<Vec<_>>>()?;
        let n = r.u32()? as usize;
        if n > 16 {
            return None;
        }
        let colors = (0..n)
            .map(|_| format_of(r.u8()?))
            .collect::<Option<Vec<_>>>()?;
        let depth_format = format_of(r.u8()?)?;
        let samples = r.u32()?;
        let indexed = r.u8()? != 0;
        Some(Self {
            vs,
            ps,
            elements,
            blend,
            depth,
            raster,
            topology,
            index_code,
            sample_mask,
            strides,
            colors,
            depth_format,
            samples,
            indexed,
        })
    }
}

/// The shader bytecode of a list, once each.
#[derive(Default)]
struct Blobs {
    list: Vec<Arc<[u8]>>,
    index: std::collections::HashMap<u64, Vec<u32>>,
}

impl Blobs {
    fn add(&mut self, b: &Arc<[u8]>) -> u32 {
        let h = fnv(&[b]);
        let known = self.index.entry(h).or_default();
        if let Some(i) = known.iter().find(|i| *self.list[**i as usize] == **b) {
            return *i;
        }
        let i = self.list.len() as u32;
        self.list.push(b.clone());
        known.push(i);
        i
    }
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_u32(out, b.len() as u32);
    out.extend_from_slice(b);
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
}

/// The warm-up list: the pipelines of the sessions so far, the latest
/// session's first.
#[derive(Default)]
pub(super) struct List {
    pub recipes: Vec<Recipe>,
    ids: HashSet<u64>,
}

impl List {
    /// Writes the list as a payload for [`wrap`].
    pub(super) fn encode(&self) -> Vec<u8> {
        let mut body = Vec::new();
        let mut blobs = Blobs::default();
        put_u32(&mut body, self.recipes.len() as u32);
        for r in &self.recipes {
            r.encode(&mut body, &mut blobs);
        }
        let mut out = Vec::new();
        put_u32(&mut out, blobs.list.len() as u32);
        for b in &blobs.list {
            put_bytes(&mut out, b);
        }
        out.extend_from_slice(&body);
        out
    }

    /// Reads a payload; `None` when any of it is wrong.
    pub(super) fn decode(payload: &[u8]) -> Option<Self> {
        let mut r = Reader(payload);
        let n = r.u32()? as usize;
        if n > 4 * MAX_RECIPES {
            return None;
        }
        let mut blobs = Vec::with_capacity(n);
        for _ in 0..n {
            blobs.push(Arc::<[u8]>::from(r.bytes()?));
        }
        let count = r.u32()? as usize;
        if count > MAX_RECIPES {
            return None;
        }
        let mut list = Self::default();
        for _ in 0..count {
            let recipe = Recipe::decode(&mut r, &blobs)?;
            list.add(recipe);
        }
        r.0.is_empty().then_some(list)
    }

    /// Adds a recipe the list does not hold; whether it was new.
    pub(super) fn add(&mut self, recipe: Recipe) -> bool {
        if self.recipes.len() >= MAX_RECIPES || !recipe.recordable() {
            return false;
        }
        let id = recipe.id();
        if !self.ids.insert(id) {
            return false;
        }
        self.recipes.push(recipe);
        true
    }

    #[cfg(test)]
    pub(super) fn contains(&self, recipe: &Recipe) -> bool {
        self.ids.contains(&recipe.id())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipe(n: u8) -> Recipe {
        Recipe {
            vs: Arc::from(vec![n; 40]),
            ps: Some(Arc::from(vec![n.wrapping_add(1); 24])),
            elements: vec![Element {
                semantic: "POSITION".into(),
                index: 0,
                format: 6,
                slot: 0,
                offset: u32::MAX,
                per_instance: false,
                step: 0,
            }],
            blend: Some(vec![1, 2, 3]),
            depth: None,
            raster: Some(vec![9]),
            topology: 4,
            index_code: 57,
            sample_mask: u32::MAX,
            strides: vec![16, 0],
            colors: vec![Some(w::TextureFormat::Rgba8Unorm), None],
            depth_format: Some(w::TextureFormat::Depth32Float),
            samples: 1,
            indexed: true,
        }
    }

    #[test]
    fn a_list_reads_back_as_written() {
        let mut list = List::default();
        assert!(list.add(recipe(1)));
        assert!(list.add(recipe(2)));
        assert!(!list.add(recipe(1)), "the same pipeline twice");
        let back = List::decode(&list.encode()).unwrap();
        assert_eq!(back.recipes, list.recipes);
        assert!(back.contains(&recipe(2)));
    }

    #[test]
    fn shader_bytecode_is_kept_once() {
        let mut list = List::default();
        let mut a = recipe(1);
        let mut b = recipe(1);
        b.blend = Some(vec![7]);
        a.depth = Some(vec![4]);
        list.add(a);
        list.add(b);
        let bytes = list.encode();
        // two shaders of 40 and 24 bytes, held once for the two recipes
        let n = bytes
            .windows(40)
            .filter(|w| w.iter().all(|b| *b == 1))
            .count();
        assert_eq!(n, 1);
    }

    #[test]
    fn a_damaged_list_is_refused() {
        let mut list = List::default();
        list.add(recipe(3));
        let good = list.encode();
        for cut in 0..good.len() {
            assert!(List::decode(&good[..cut]).is_none(), "cut at {cut}");
        }
        let mut bad = good.clone();
        bad.extend_from_slice(&[0]);
        assert!(List::decode(&bad).is_none(), "bytes left over");
        // a count far past the cap
        let mut huge = vec![0u8; 8];
        huge[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(List::decode(&huge).is_none());
        assert!(List::decode(&[]).is_none());
    }

    #[test]
    fn a_file_of_another_key_or_kind_or_with_a_flipped_byte_is_ignored() {
        let payload = b"some driver data".to_vec();
        let file = wrap(KIND_DRIVER, 77, &payload);
        assert_eq!(unwrap(KIND_DRIVER, 77, &file), Some(&payload[..]));
        assert_eq!(unwrap(KIND_DRIVER, 78, &file), None, "another driver");
        assert_eq!(unwrap(KIND_WARMUP, 77, &file), None, "another kind");
        for i in 0..file.len() {
            let mut bad = file.clone();
            bad[i] ^= 0x10;
            assert_eq!(unwrap(KIND_DRIVER, 77, &bad), None, "byte {i}");
        }
        assert_eq!(unwrap(KIND_DRIVER, 77, &file[..file.len() - 1]), None);
        assert_eq!(unwrap(KIND_DRIVER, 77, &[]), None);
    }

    #[test]
    fn a_write_replaces_the_file_whole() {
        let dir = std::env::temp_dir().join(format!("ffx-pipecache-test-{}", std::process::id()));
        let path = dir.join("sub").join("x.bin");
        write_file(&path, b"one").unwrap();
        write_file(&path, b"two").unwrap();
        assert_eq!(read_file(&path).unwrap(), b"two");
        let left: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().collect();
        assert_eq!(left.len(), 1, "no temporary file left");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_switches_read_their_values() {
        assert!(enabled_with(None, true));
        assert!(enabled_with(Some("1"), true));
        assert!(!enabled_with(Some("0"), true));
        assert!(
            !enabled_with(None, false),
            "tests need a folder of their own"
        );
        assert!(!warmup_with(None), "the worker is off unless asked for");
        assert!(!warmup_with(Some("0")));
        assert!(warmup_with(Some("1")));
    }

    #[test]
    fn an_older_write_does_not_replace_a_newer_one() {
        let dir = std::env::temp_dir().join(format!("ffx-ordered-test-{}", std::process::id()));
        let path = dir.join("x.bin");
        let (a, b) = (ticket(), ticket());
        assert!(write_ordered(&path, b, b"newer").unwrap());
        assert!(!write_ordered(&path, a, b"older").unwrap());
        assert_eq!(read_file(&path).unwrap(), b"newer");
        let c = ticket();
        assert!(write_ordered(&path, c, b"newest").unwrap());
        assert_eq!(read_file(&path).unwrap(), b"newest");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_driver_caches_are_removed_and_the_current_one_kept() {
        let dir = std::env::temp_dir().join(format!("ffx-prune-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for n in [
            "driver-vulkan-0001.bin",
            "driver-vulkan-0002.bin",
            "driver-vulkan-0003.bin",
            "driver-dx12-0009.bin",
            "warmup-vulkan-0001.bin",
        ] {
            std::fs::write(dir.join(n), b"x").unwrap();
        }
        prune_driver_files(&dir, "vulkan", "driver-vulkan-0002.bin");
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "driver-dx12-0009.bin",
                "driver-vulkan-0002.bin",
                "warmup-vulkan-0001.bin"
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
