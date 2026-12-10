//! Shared PE loading, function index and instruction sweep for the re32 tools.
use iced_x86::{Decoder, DecoderOptions, Instruction};
use object::{Object, ObjectSection, SectionKind};
use std::path::{Path, PathBuf};

pub struct Section {
    pub name: String,
    pub va: u32,
    pub size: u32,
    pub data: Vec<u8>,
    pub exec: bool,
}

pub struct Image {
    pub base: u32,
    pub sections: Vec<Section>,
}

#[derive(Clone)]
pub struct Func {
    pub addr: u32,
    pub name: String,
    pub size: u32,
}

#[derive(Default)]
pub struct Index {
    pub funcs: Vec<Func>, // sorted by addr
}

pub fn parse_hex(s: &str) -> Result<u32, String> {
    let t = s.trim().trim_start_matches("0x").trim_start_matches("0X");
    u32::from_str_radix(t, 16).map_err(|e| format!("bad hex {s:?}: {e}"))
}

impl Image {
    pub fn load(path: &Path) -> Result<Image, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let obj = object::File::parse(&*bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        let base = obj.relative_address_base() as u32;
        let mut sections = Vec::new();
        for s in obj.sections() {
            let data = s.data().map_err(|e| e.to_string())?.to_vec();
            let exec = matches!(s.kind(), SectionKind::Text);
            sections.push(Section {
                name: s.name().unwrap_or("").to_string(),
                va: s.address() as u32,
                size: s.size() as u32,
                data,
                exec,
            });
        }
        Ok(Image { base, sections })
    }
    pub fn section_at(&self, va: u32) -> Option<&Section> {
        self.sections.iter().find(|s| va >= s.va && va < s.va + s.size.max(s.data.len() as u32))
    }
    pub fn bytes_at(&self, va: u32, len: usize) -> Option<&[u8]> {
        let s = self.section_at(va)?;
        let off = (va - s.va) as usize;
        if off >= s.data.len() {
            return None;
        }
        Some(&s.data[off..(off + len).min(s.data.len())])
    }
    pub fn u32_at(&self, va: u32) -> Option<u32> {
        let b = self.bytes_at(va, 4)?;
        (b.len() == 4).then(|| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    pub fn is_exec(&self, va: u32) -> bool {
        self.section_at(va).is_some_and(|s| s.exec)
    }
    pub fn in_image(&self, va: u32) -> bool {
        self.section_at(va).is_some()
    }
}

impl Index {
    pub fn load(path: &Path) -> Result<Index, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut funcs = Vec::new();
        for l in text.lines().skip(1) {
            let mut f = l.split('\t');
            let (Some(a), Some(n), Some(s)) = (f.next(), f.next(), f.next()) else { continue };
            let Ok(addr) = u32::from_str_radix(a, 16) else { continue };
            funcs.push(Func { addr, name: n.to_string(), size: s.parse().unwrap_or(1) });
        }
        funcs.sort_by_key(|f| f.addr);
        Ok(Index { funcs })
    }
    /// Function containing `va`: last entry at or below it whose bounds cover it.
    pub fn containing(&self, va: u32) -> Option<&Func> {
        let i = self.funcs.partition_point(|f| f.addr <= va);
        let f = self.funcs.get(i.checked_sub(1)?)?;
        (va < f.addr + f.size.max(1)).then_some(f)
    }
    pub fn name(&self, va: u32) -> Option<&str> {
        let i = self.funcs.binary_search_by_key(&va, |f| f.addr).ok()?;
        Some(&self.funcs[i].name)
    }
    /// "name+0xoff" for the containing function, or "?".
    pub fn describe(&self, va: u32) -> String {
        match self.containing(va) {
            Some(f) if f.addr == va => format!("{} ({:08x})", f.name, f.addr),
            Some(f) => format!("{}+{:#x} ({:08x})", f.name, va - f.addr, f.addr),
            None => "?".into(),
        }
    }
}

/// Splits argv into (positional args, optional --index path).
pub fn parse_args() -> (Vec<String>, Option<PathBuf>) {
    let mut pos = Vec::new();
    let mut idx = None;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        if a == "--index" {
            idx = it.next().map(PathBuf::from);
        } else {
            pos.push(a);
        }
    }
    (pos, idx)
}

/// Loads the image and the index (explicit, RE32_INDEX, or ../corpus/<stem>/index.tsv next to the tool).
pub fn open(exe: &str, index: Option<PathBuf>) -> Result<(Image, Index), String> {
    let img = Image::load(Path::new(exe))?;
    let mut cand: Vec<PathBuf> = Vec::new();
    cand.extend(index);
    if let Ok(p) = std::env::var("RE32_INDEX") {
        cand.push(p.into());
    }
    if let (Ok(me), Some(stem)) = (std::env::current_exe(), Path::new(exe).file_stem()) {
        if let Some(dir) = me.parent().and_then(|d| d.parent()) {
            cand.push(dir.join("corpus").join(stem.to_string_lossy().to_lowercase()).join("index.tsv"));
        }
    }
    let idx = match cand.iter().find(|p| p.is_file()) {
        Some(p) => Index::load(p)?,
        None => {
            eprintln!("note: no index found; linear sweep, no names");
            Index::default()
        }
    };
    Ok((img, idx))
}

/// Calls `f` for every decoded instruction in the code: per function range when an index is
/// present (avoids desync on data in .text), else a linear sweep of each executable section.
pub fn for_each_insn(img: &Image, idx: &Index, mut f: impl FnMut(&Instruction)) {
    let mut run = |va: u32, len: usize| {
        if let Some(b) = img.bytes_at(va, len) {
            let mut d = Decoder::with_ip(32, b, va as u64, DecoderOptions::NONE);
            let mut ins = Instruction::default();
            while d.can_decode() {
                d.decode_out(&mut ins);
                if !ins.is_invalid() {
                    f(&ins);
                }
            }
        }
    };
    if idx.funcs.is_empty() {
        for s in img.sections.iter().filter(|s| s.exec) {
            run(s.va, s.data.len());
        }
    } else {
        for fu in idx.funcs.iter().filter(|x| img.is_exec(x.addr)) {
            run(fu.addr, fu.size.max(1) as usize);
        }
    }
}
