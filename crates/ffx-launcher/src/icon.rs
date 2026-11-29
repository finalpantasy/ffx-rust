//! The windows' icons (docs/formats/launcher.md, "Icons"): read at run time
//! from the player's `FFX&X-2_LAUNCHER.exe`, as the original's forms set
//! them (`MainForm.InitializeComponent` and
//! `ConfigWindow.InitializeComponent`: `Icon =
//! componentResourceManager.GetObject("$this.Icon")`, each form's own
//! .NET resource), else the program's icon (the Win32 icon group), else
//! ffx-rust's own (`crates/ffx-host/res/ffx-rust.ico`).
//!
//! What is read: the PE's sections and data directories, its resource
//! tree (`RT_GROUP_ICON` 14 and `RT_ICON` 3), its CLI header and metadata
//! (the `ManifestResource` table, ECMA-335 II.22.24, to find a form's
//! `.resources` by name), the `.resources` format of
//! `System.Resources.ResourceReader` (to find `$this.Icon`), and in the
//! serialized `System.Drawing.Icon` the byte array holding the icon file.
//! Icon images are PNGs or 32-bit DIBs (`BITMAPINFOHEADER`, height
//! doubled, bottom-up BGRA, then the 1-bit mask).

use crate::menu::{Picture, decode_png};

/// ffx-rust's own icon: the fallback when the player's launcher can't be read.
const OWN_ICON: &[u8] = include_bytes!("../../ffx-host/res/ffx-rust.ico");

/// The `.resources` of the menu window and of the SETTING window.
const MAIN_FORM: &str = "GameLauncher.MainForm.resources";
const CONFIG_WINDOW: &str = "GameLauncher.ConfigWindow.resources";

/// The two windows' icons, at the size the system's window icons want.
#[derive(Debug, Clone)]
pub struct Icons {
    pub menu: Picture,
    pub setting: Picture,
}

impl Icons {
    /// From `FFX&X-2_LAUNCHER.exe` in `game` (found without case), falling
    /// back as the module says.
    #[must_use]
    pub fn load(game: Option<&std::path::Path>) -> Self {
        let exe = game
            .and_then(|g| crate::menu::child_ci(g, "FFX&X-2_LAUNCHER.exe"))
            .and_then(|p| std::fs::read(p).ok());
        let size = if cfg!(windows) { 32 } else { 128 };
        let own = || best(&ico_entries(OWN_ICON), size);
        let from_exe = |form: &str| {
            let exe = exe.as_deref()?;
            form_icon(exe, form)
                .and_then(|ico| best(&ico_entries(&ico), size))
                .or_else(|| best(&app_icon(exe)?, size))
        };
        let menu = from_exe(MAIN_FORM)
            .or_else(own)
            .unwrap_or_else(|| blank(size));
        let setting = from_exe(CONFIG_WINDOW).unwrap_or_else(|| menu.clone());
        Self { menu, setting }
    }
}

/// A transparent square (only if even ffx-rust's own icon can't be read).
fn blank(size: u32) -> Picture {
    Picture {
        width: size,
        height: size,
        rgba: vec![0; (size * size * 4) as usize],
    }
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn usize_at(b: &[u8], at: usize) -> Option<usize> {
    u32_at(b, at).map(|v| v as usize)
}

/// The images of an icon file (`ICONDIR`: reserved 0, type 1, count, then
/// 16-byte entries with the size and offset of each image).
#[must_use]
pub fn ico_entries(ico: &[u8]) -> Vec<&[u8]> {
    if u16_at(ico, 0) != Some(0) || u16_at(ico, 2) != Some(1) {
        return Vec::new();
    }
    let count = u16_at(ico, 4).unwrap_or(0) as usize;
    (0..count)
        .filter_map(|i| {
            let e = 6 + 16 * i;
            let (size, off) = (usize_at(ico, e + 8)?, usize_at(ico, e + 12)?);
            ico.get(off..off.checked_add(size)?)
        })
        .collect()
}

/// One icon image: a PNG, or a 32-bit DIB (`None` for other depths).
#[must_use]
pub fn decode_image(data: &[u8]) -> Option<Picture> {
    if data.starts_with(b"\x89PNG") {
        return decode_png(data);
    }
    let header = usize_at(data, 0)?;
    let width = usize::try_from(i32::from_le_bytes(data.get(4..8)?.try_into().ok()?)).ok()?;
    let height2 = usize::try_from(i32::from_le_bytes(data.get(8..12)?.try_into().ok()?)).ok()?;
    if u16_at(data, 14)? != 32 || u32_at(data, 16)? != 0 || width == 0 || width > 1024 {
        return None;
    }
    let height = height2 / 2;
    let pixels = data.get(header..header + width * height * 4)?;
    let mut rgba = Vec::with_capacity(width * height * 4);
    for y in (0..height).rev() {
        for px in pixels[y * width * 4..(y + 1) * width * 4]
            .as_chunks::<4>()
            .0
        {
            rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
    }
    // an icon whose alpha is all 0 takes its transparency from the mask
    if rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
        let stride = width.div_ceil(32) * 4;
        let mask = data.get(header + width * height * 4..)?;
        for y in 0..height {
            let row = mask.get((height - 1 - y) * stride..(height - y) * stride)?;
            for x in 0..width {
                let opaque = row[x / 8] & (0x80 >> (x % 8)) == 0;
                rgba[(y * width + x) * 4 + 3] = if opaque { 255 } else { 0 };
            }
        }
    }
    Some(Picture {
        width: u32::try_from(width).ok()?,
        height: u32::try_from(height).ok()?,
        rgba,
    })
}

/// The image for `size` pixels: the smallest square one at least that
/// big (else the biggest), scaled down to it.
#[must_use]
pub fn best(images: &[&[u8]], size: u32) -> Option<Picture> {
    let mut all: Vec<Picture> = images
        .iter()
        .filter_map(|d| decode_image(d))
        .filter(|p| p.width == p.height && p.width > 0)
        .collect();
    all.sort_by_key(|p| p.width);
    let pick = all
        .iter()
        .find(|p| p.width >= size)
        .or_else(|| all.last())?;
    Some(if pick.width > size {
        scale_down(pick, size)
    } else {
        pick.clone()
    })
}

/// Box filter on premultiplied alpha, `size` × `size` from a bigger square.
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // averages of bytes
pub fn scale_down(p: &Picture, size: u32) -> Picture {
    let (src, dst) = (p.width as usize, size as usize);
    let mut rgba = vec![0u8; dst * dst * 4];
    for y in 0..dst {
        let (y0, y1) = (y * src / dst, ((y + 1) * src / dst).max(y * src / dst + 1));
        for x in 0..dst {
            let (x0, x1) = (x * src / dst, ((x + 1) * src / dst).max(x * src / dst + 1));
            let mut sum = [0u64; 4];
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let i = (sy * src + sx) * 4;
                    let a = u64::from(p.rgba[i + 3]);
                    for c in 0..3 {
                        sum[c] += u64::from(p.rgba[i + c]) * a;
                    }
                    sum[3] += a;
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u64;
            let o = (y * dst + x) * 4;
            for c in 0..3 {
                rgba[o + c] = sum[c].checked_div(sum[3]).unwrap_or(0) as u8;
            }
            rgba[o + 3] = (sum[3] / n) as u8;
        }
    }
    Picture {
        width: size,
        height: size,
        rgba,
    }
}

/// A PE image's sections and data directories.
struct Pe<'a> {
    data: &'a [u8],
    /// virtual address, virtual size, raw offset, raw size
    sections: Vec<[usize; 4]>,
    /// (RVA, size) by data directory index
    dirs: Vec<(usize, usize)>,
}

impl<'a> Pe<'a> {
    fn parse(data: &'a [u8]) -> Option<Self> {
        if data.get(..2)? != b"MZ" {
            return None;
        }
        let pe = usize_at(data, 0x3c)?;
        if data.get(pe..pe + 4)? != b"PE\0\0" {
            return None;
        }
        let coff = pe + 4;
        let nsections = u16_at(data, coff + 2)? as usize;
        let optional = coff + 20;
        let optional_size = u16_at(data, coff + 16)? as usize;
        // PE32 or PE32+: where NumberOfRvaAndSizes and the directories are
        let dir_at = match u16_at(data, optional)? {
            0x10b => optional + 92,
            0x20b => optional + 108,
            _ => return None,
        };
        let ndirs = usize_at(data, dir_at)?.min(16);
        let dirs = (0..ndirs)
            .map(|i| {
                Some((
                    usize_at(data, dir_at + 4 + 8 * i)?,
                    usize_at(data, dir_at + 8 + 8 * i)?,
                ))
            })
            .collect::<Option<Vec<_>>>()?;
        let table = optional + optional_size;
        let sections = (0..nsections)
            .map(|i| {
                let s = table + 40 * i;
                Some([
                    usize_at(data, s + 12)?,
                    usize_at(data, s + 8)?,
                    usize_at(data, s + 20)?,
                    usize_at(data, s + 16)?,
                ])
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            data,
            sections,
            dirs,
        })
    }

    /// `len` bytes at `rva`, within one section's raw data.
    fn at(&self, rva: usize, len: usize) -> Option<&'a [u8]> {
        let [va, _, raw, raw_size] = *self
            .sections
            .iter()
            .find(|[va, vsize, _, raw_size]| rva >= *va && rva < va + (*vsize).max(*raw_size))?;
        let off = rva - va;
        if off.checked_add(len)? > raw_size {
            return None;
        }
        self.data.get(raw + off..raw + off + len)
    }

    /// From `rva` to the end of its section's raw data.
    fn from(&self, rva: usize) -> Option<&'a [u8]> {
        let [va, _, raw, raw_size] = *self
            .sections
            .iter()
            .find(|[va, _, _, raw_size]| rva >= *va && rva < va + raw_size)?;
        self.data.get(raw + rva - va..raw + raw_size)
    }

    fn dir(&self, index: usize) -> Option<&'a [u8]> {
        let &(rva, size) = self.dirs.get(index)?;
        (rva != 0 && size != 0)
            .then(|| self.at(rva, size))
            .flatten()
    }
}

/// The resource tree's entry `id` (or the first one, for `None`) in the
/// directory at `dir`: its offset and whether it is a subdirectory.
fn res_entry(tree: &[u8], dir: usize, id: Option<u32>) -> Option<(usize, bool)> {
    let count = u16_at(tree, dir + 12)? as usize + u16_at(tree, dir + 14)? as usize;
    (0..count).find_map(|i| {
        let e = dir + 16 + 8 * i;
        let name = u32_at(tree, e)?;
        let off = u32_at(tree, e + 4)?;
        (id.is_none() || id == Some(name))
            .then_some(((off & 0x7fff_ffff) as usize, off & 0x8000_0000 != 0))
    })
}

/// The data of resource `type`/`name` (the first name for `None`), its
/// first language.
fn resource<'a>(pe: &Pe<'a>, kind: u32, name: Option<u32>) -> Option<&'a [u8]> {
    let tree = pe.dir(2)?;
    let (names, sub) = res_entry(tree, 0, Some(kind))?;
    let (langs, sub2) = res_entry(tree, names, name).filter(|_| sub)?;
    let (leaf, sub3) = res_entry(tree, langs, None).filter(|_| sub2)?;
    if sub3 {
        return None;
    }
    pe.at(usize_at(tree, leaf)?, usize_at(tree, leaf + 4)?)
}

/// The program's icon: the first `RT_GROUP_ICON`'s images (`GRPICONDIR`:
/// 14-byte entries ending in the `RT_ICON` id).
#[must_use]
pub fn app_icon(exe: &[u8]) -> Option<Vec<&[u8]>> {
    let pe = Pe::parse(exe)?;
    let group = resource(&pe, 14, None)?;
    let count = u16_at(group, 4)? as usize;
    let images: Vec<&[u8]> = (0..count)
        .filter_map(|i| resource(&pe, 3, Some(u32::from(u16_at(group, 6 + 14 * i + 12)?))))
        .collect();
    (!images.is_empty()).then_some(images)
}

/// A 7-bit encoded length (`BinaryReader.Read7BitEncodedInt`) at `*at`.
fn read_7bit(b: &[u8], at: &mut usize) -> Option<usize> {
    let mut v = 0usize;
    for shift in (0..35).step_by(7) {
        let byte = *b.get(*at)?;
        *at += 1;
        v |= usize::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

/// The metadata tables' row counts and index sizes (ECMA-335 II.24.2.6).
struct Tables {
    rows: [usize; 64],
    wide_string: bool,
    wide_guid: bool,
    wide_blob: bool,
}

impl Tables {
    fn index(&self, table: usize) -> usize {
        if self.rows[table] < 1 << 16 { 2 } else { 4 }
    }

    /// A coded index over `tables` (`tag_bits` for the tag).
    fn coded(&self, tables: &[usize], tag_bits: u32) -> usize {
        let max = tables.iter().map(|&t| self.rows[t]).max().unwrap_or(0);
        if max < 1 << (16 - tag_bits) { 2 } else { 4 }
    }

    /// The row size of table `t` (0x00..=0x28: those before
    /// `ManifestResource` and itself).
    #[allow(clippy::match_same_arms)] // one table per arm, as II.22 lists them
    fn row_size(&self, t: usize) -> usize {
        let s = if self.wide_string { 4 } else { 2 };
        let g = if self.wide_guid { 4 } else { 2 };
        let b = if self.wide_blob { 4 } else { 2 };
        let type_def_or_ref = self.coded(&[0x02, 0x01, 0x1b], 2);
        let has_constant = self.coded(&[0x04, 0x08, 0x17], 2);
        let has_custom_attribute = self.coded(
            &[
                0x06, 0x04, 0x01, 0x02, 0x08, 0x09, 0x0a, 0x00, 0x0e, 0x17, 0x14, 0x11, 0x1a, 0x1b,
                0x20, 0x23, 0x26, 0x27, 0x28, 0x2a, 0x2c, 0x2b,
            ],
            5,
        );
        let implementation = self.coded(&[0x26, 0x23, 0x27], 2);
        match t {
            0x00 => 2 + s + 3 * g,
            0x01 => self.coded(&[0x00, 0x1a, 0x23, 0x01], 2) + 2 * s,
            0x02 => 4 + 2 * s + type_def_or_ref + self.index(0x04) + self.index(0x06),
            0x03 => self.index(0x04),
            0x04 => 2 + s + b,
            0x05 => self.index(0x06),
            0x06 => 4 + 2 + 2 + s + b + self.index(0x08),
            0x07 => self.index(0x08),
            0x08 => 2 + 2 + s,
            0x09 => self.index(0x02) + type_def_or_ref,
            0x0a => self.coded(&[0x02, 0x01, 0x1a, 0x06, 0x1b], 3) + s + b,
            0x0b => 2 + has_constant + b,
            0x0c => has_custom_attribute + self.coded(&[0x06, 0x0a], 3) + b,
            0x0d => self.coded(&[0x04, 0x08], 1) + b,
            0x0e => 2 + self.coded(&[0x02, 0x06, 0x20], 2) + b,
            0x0f => 2 + 4 + self.index(0x02),
            0x10 => 4 + self.index(0x04),
            0x11 | 0x1b => b,
            0x12 => self.index(0x02) + self.index(0x14),
            0x13 => self.index(0x14),
            0x14 => 2 + s + type_def_or_ref,
            0x15 => self.index(0x02) + self.index(0x17),
            0x16 => self.index(0x17),
            0x17 => 2 + s + b,
            0x18 => 2 + self.index(0x06) + self.coded(&[0x14, 0x17], 1),
            0x19 => self.index(0x02) + 2 * self.coded(&[0x06, 0x0a], 1),
            0x1a => s,
            0x1c => 2 + self.coded(&[0x04, 0x06], 1) + s + self.index(0x1a),
            0x1d => 4 + self.index(0x04),
            0x1e => 8,
            0x1f | 0x21 => 4,
            0x20 => 4 + 8 + 4 + b + 2 * s,
            0x22 => 12,
            0x23 => 8 + 4 + b + 2 * s + b,
            0x24 => 4 + self.index(0x23),
            0x25 => 12 + self.index(0x23),
            0x26 => 4 + s + b,
            0x27 => 8 + 2 * s + implementation,
            0x28 => 8 + s + implementation,
            _ => 0,
        }
    }
}

/// The managed resource `name` (`ManifestResource` rows with the data in
/// this file, then the CLI header's resources: a 4-byte length and the
/// bytes at each row's offset).
fn managed_resource<'a>(pe: &Pe<'a>, name: &str) -> Option<&'a [u8]> {
    let cli = pe.dir(14)?;
    let meta = pe.at(usize_at(cli, 8)?, usize_at(cli, 12)?)?;
    let resources_rva = usize_at(cli, 24)?;
    if u32_at(meta, 0)? != 0x424a_5342 {
        return None;
    }
    let version_len = usize_at(meta, 12)?;
    let mut at = 16 + version_len + 2;
    let nstreams = u16_at(meta, at)? as usize;
    at += 2;
    let (mut tables, mut strings) = (None, None);
    for _ in 0..nstreams {
        let (off, size) = (usize_at(meta, at)?, usize_at(meta, at + 4)?);
        let name_start = at + 8;
        let end = name_start + meta.get(name_start..)?.iter().position(|&c| c == 0)?;
        let stream = meta.get(off..off.checked_add(size)?)?;
        match meta.get(name_start..end)? {
            b"#~" | b"#-" => tables = Some(stream),
            b"#Strings" => strings = Some(stream),
            _ => {}
        }
        at = (end + 4) & !3;
    }
    let (tables, strings) = (tables?, strings?);
    let heaps = *tables.get(6)?;
    let valid = u64::from_le_bytes(tables.get(8..16)?.try_into().ok()?);
    let mut t = Tables {
        rows: [0; 64],
        wide_string: heaps & 1 != 0,
        wide_guid: heaps & 2 != 0,
        wide_blob: heaps & 4 != 0,
    };
    let mut at = 24;
    for (i, rows) in t.rows.iter_mut().enumerate() {
        if valid & (1 << i) != 0 {
            *rows = usize_at(tables, at)?;
            at += 4;
        }
    }
    // tables beyond ManifestResource are not needed; any unknown one
    // before it would make the offsets wrong
    if (0..0x28).any(|i| valid & (1 << i) != 0 && t.row_size(i) == 0) {
        return None;
    }
    let start = at + (0..0x28).map(|i| t.rows[i] * t.row_size(i)).sum::<usize>();
    let (s, row) = (if t.wide_string { 4 } else { 2 }, t.row_size(0x28));
    let implementation_at = 8 + s;
    for r in 0..t.rows[0x28] {
        let row_at = start + r * row;
        let offset = usize_at(tables, row_at)?;
        let name_index = if s == 4 {
            usize_at(tables, row_at + 8)?
        } else {
            u16_at(tables, row_at + 8)? as usize
        };
        let implementation = if row - implementation_at == 4 {
            usize_at(tables, row_at + implementation_at)?
        } else {
            u16_at(tables, row_at + implementation_at)? as usize
        };
        let text = strings.get(name_index..)?;
        let text = &text[..text.iter().position(|&c| c == 0)?];
        if implementation == 0 && text == name.as_bytes() {
            let len = usize_at(pe.from(resources_rva + offset)?, 0)?;
            return pe.at(resources_rva + offset + 4, len);
        }
    }
    None
}

/// The data of entry `name` in a `.resources` file
/// (`System.Resources.ResourceReader`, version 2).
fn resources_entry<'a>(res: &'a [u8], name: &str) -> Option<&'a [u8]> {
    if u32_at(res, 0)? != 0xbeef_cace {
        return None;
    }
    let mut at = 12 + usize_at(res, 8)?;
    let count = usize_at(res, at + 4)?;
    let types = usize_at(res, at + 8)?;
    at += 12;
    for _ in 0..types {
        at += read_7bit(res, &mut at)?;
    }
    at = (at + 7) & !7;
    let positions = at + 4 * count;
    let data_section = usize_at(res, positions + 4 * count)?;
    let names = positions + 4 * count + 4;
    let want: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    (0..count).find_map(|i| {
        let mut p = names + usize_at(res, positions + 4 * i)?;
        let len = read_7bit(res, &mut p)?;
        if res.get(p..p + len)? != want.as_slice() {
            return None;
        }
        res.get(data_section + usize_at(res, p + len)?..)
    })
}

/// A form's icon: `$this.Icon` in its `.resources`, a serialized
/// `System.Drawing.Icon` whose `IconData` is a byte array record
/// (`ArraySinglePrimitive` 0x0F, object id, length, `Byte` 0x02) holding
/// the icon file.
#[must_use]
pub fn form_icon(exe: &[u8], form: &str) -> Option<Vec<u8>> {
    let pe = Pe::parse(exe)?;
    let data = resources_entry(managed_resource(&pe, form)?, "$this.Icon")?;
    (0..data.len().saturating_sub(10)).find_map(|i| {
        if data[i] != 0x0f || data[i + 9] != 0x02 {
            return None;
        }
        let len = usize_at(data, i + 5)?;
        let ico = data.get(i + 10..i + 10 + len)?;
        (!ico_entries(ico).is_empty()).then(|| ico.to_vec())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_own_icon_decodes_at_every_size() {
        let images = ico_entries(OWN_ICON);
        assert_eq!(images.len(), 9);
        for size in [16, 32, 128, 256] {
            let p = best(&images, size).expect("an image");
            assert_eq!((p.width, p.height), (size, size));
            assert!(p.rgba.as_chunks::<4>().0.iter().any(|px| px[3] == 255));
        }
    }

    /// A 2×2 32-bit DIB: bottom-up BGRA, then the mask.
    #[test]
    fn a_32_bit_dib_turns_upright_and_rgba() {
        let mut d = Vec::new();
        d.extend_from_slice(&40u32.to_le_bytes());
        d.extend_from_slice(&2i32.to_le_bytes());
        d.extend_from_slice(&4i32.to_le_bytes());
        d.extend_from_slice(&1u16.to_le_bytes());
        d.extend_from_slice(&32u16.to_le_bytes());
        d.extend_from_slice(&[0; 24]);
        // bottom row, then top row (B, G, R, A)
        d.extend_from_slice(&[1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 128, 10, 11, 12, 0]);
        d.extend_from_slice(&[0; 8]);
        let p = decode_image(&d).expect("decoded");
        assert_eq!((p.width, p.height), (2, 2));
        assert_eq!(
            p.rgba,
            [9, 8, 7, 128, 12, 11, 10, 0, 3, 2, 1, 255, 6, 5, 4, 255]
        );
    }

    #[test]
    fn scaling_down_keeps_colour_under_transparency() {
        let p = Picture {
            width: 2,
            height: 2,
            rgba: vec![200, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        };
        assert_eq!(scale_down(&p, 1).rgba, [200, 0, 0, 63]);
    }

    /// Against the player's copy (`FFX_GAME_DIR`): the forms' icons as the
    /// original sets them (docs/formats/launcher.md, "Icons").
    #[test]
    fn the_original_launchers_icons() {
        let Some(game) = std::env::var_os("FFX_GAME_DIR") else {
            return;
        };
        let Some(exe) = crate::menu::child_ci(std::path::Path::new(&game), "FFX&X-2_LAUNCHER.exe")
            .and_then(|p| std::fs::read(p).ok())
        else {
            return;
        };
        let app = app_icon(&exe).expect("the program's icon");
        assert_eq!(app.len(), 7);
        let main = form_icon(&exe, MAIN_FORM).expect("MainForm's icon");
        let main = ico_entries(&main);
        assert_eq!(main, app, "MainForm's icon is the program's");
        let config = form_icon(&exe, CONFIG_WINDOW).expect("ConfigWindow's icon");
        let config = ico_entries(&config);
        assert_eq!(config.len(), 1);
        let p = decode_image(config[0]).expect("a 32-bit image");
        assert_eq!((p.width, p.height), (256, 256));
        assert_ne!(config[0], app[6], "ConfigWindow has its own 256 px icon");
    }
}
